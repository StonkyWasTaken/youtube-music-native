//! Fallback stream lookup through yt-dlp, which the app downloads on first
//! use from yt-dlp's GitHub releases and verifies against the published
//! SHA-256 sums.

use crate::{AudioFormat, Error, Result, StreamInfo};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, SystemTime};

const YTDLP_RELEASE: &str = "https://github.com/yt-dlp/yt-dlp/releases/latest/download/";
const DENO_RELEASE: &str = "https://github.com/denoland/deno/releases/latest/download/";
/// yt-dlp has to keep up with YouTube; refresh it after this long.
const MAX_AGE: Duration = Duration::from_secs(7 * 24 * 3600);

#[cfg(windows)]
const YTDLP_ASSET: &str = "yt-dlp_win.zip";
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
const YTDLP_ASSET: &str = "yt-dlp_linux";
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
const YTDLP_ASSET: &str = "yt-dlp_linux_aarch64";
#[cfg(target_os = "macos")]
const YTDLP_ASSET: &str = "yt-dlp_macos";

#[cfg(windows)]
const DENO_ASSET: &str = "deno-x86_64-pc-windows-msvc.zip";
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
const DENO_ASSET: &str = "deno-x86_64-unknown-linux-gnu.zip";
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
const DENO_ASSET: &str = "deno-aarch64-unknown-linux-gnu.zip";
#[cfg(target_os = "macos")]
const DENO_ASSET: &str = "deno-aarch64-apple-darwin.zip";

const EXE: &str = if cfg!(windows) { ".exe" } else { "" };

/// Downloads and runs yt-dlp (and Deno, which yt-dlp uses for YouTube's
/// JavaScript challenges) from a private tools folder.
pub struct Tools {
    dir: PathBuf,
    http: reqwest::Client,
    lock: tokio::sync::Mutex<()>,
}

/// Finds the SHA-256 for `asset` in a checksum file, in either the
/// `<hash>  <name>` format or PowerShell's `Hash : <hash>` format.
pub fn find_checksum(sums: &str, asset: &str) -> Option<String> {
    let is_hash = |w: &str| w.len() == 64 && w.chars().all(|c| c.is_ascii_hexdigit());
    for line in sums.lines() {
        let words: Vec<&str> = line.split_whitespace().collect();
        if let [hash, name] = words.as_slice() {
            if is_hash(hash) && name.trim_start_matches('*') == asset {
                return Some(hash.to_ascii_lowercase());
            }
        }
    }
    // Single-asset checksum files carry only one hash.
    let hashes: Vec<&str> = sums.split(|c: char| !c.is_ascii_hexdigit()).filter(|w| is_hash(w)).collect();
    match hashes.as_slice() {
        [only] => Some(only.to_ascii_lowercase()),
        _ => None,
    }
}

fn is_fresh(path: &Path) -> bool {
    path.metadata().and_then(|m| m.modified()).ok().and_then(|t| SystemTime::now().duration_since(t).ok()).is_some_and(|age| age < MAX_AGE)
}

#[cfg(windows)]
fn hide_window(command: &mut tokio::process::Command) {
    // CREATE_NO_WINDOW: no console flashes up from a windowed app.
    command.creation_flags(0x0800_0000);
}
#[cfg(not(windows))]
fn hide_window(_: &mut tokio::process::Command) {}

impl Tools {
    pub fn new(dir: impl Into<PathBuf>, http: reqwest::Client) -> Self {
        Self { dir: dir.into(), http, lock: tokio::sync::Mutex::new(()) }
    }

    fn ytdlp_path(&self) -> PathBuf {
        if YTDLP_ASSET.ends_with(".zip") {
            self.dir.join("yt-dlp").join(format!("yt-dlp{EXE}"))
        } else {
            self.dir.join(format!("yt-dlp{EXE}"))
        }
    }

    fn deno_path(&self) -> PathBuf {
        self.dir.join("deno").join(format!("deno{EXE}"))
    }

    async fn fetch_verified(&self, base: &str, asset: &str, sums_name: &str) -> Result<Vec<u8>> {
        let sums = self.http.get(format!("{base}{sums_name}")).send().await?.error_for_status()?.text().await?;
        let expected = find_checksum(&sums, asset).ok_or_else(|| Error::Tool(format!("no checksum published for {asset}")))?;
        let bytes = self.http.get(format!("{base}{asset}")).send().await?.error_for_status()?.bytes().await?;
        let actual = format!("{:x}", Sha256::digest(&bytes));
        if actual != expected {
            return Err(Error::Tool(format!("{asset} failed its checksum")));
        }
        Ok(bytes.to_vec())
    }

    async fn install(&self, bytes: Vec<u8>, zip: bool, target: &Path) -> Result<()> {
        let dir = target.parent().expect("tool path has a parent").to_path_buf();
        let target = target.to_path_buf();
        tokio::task::spawn_blocking(move || -> Result<()> {
            if zip {
                let _ = std::fs::remove_dir_all(&dir);
                std::fs::create_dir_all(&dir)?;
                let mut archive =
                    zip::ZipArchive::new(std::io::Cursor::new(bytes)).map_err(|e| Error::Tool(format!("bad archive: {e}")))?;
                archive.extract(&dir).map_err(|e| Error::Tool(format!("cannot unpack: {e}")))?;
            } else {
                std::fs::create_dir_all(&dir)?;
                let partial = target.with_extension("download");
                std::fs::write(&partial, bytes)?;
                std::fs::rename(&partial, &target)?;
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o755))?;
            }
            // Marks the install time for the freshness check.
            std::fs::File::options().append(true).open(&target)?.set_modified(SystemTime::now())?;
            Ok(())
        })
        .await
        .map_err(|e| Error::Tool(e.to_string()))?
    }

    /// Path to a working yt-dlp, downloading or refreshing it when needed.
    pub async fn ytdlp(&self) -> Result<PathBuf> {
        let _guard = self.lock.lock().await;
        let path = self.ytdlp_path();
        if path.exists() && is_fresh(&path) {
            return Ok(path);
        }
        match self.fetch_verified(YTDLP_RELEASE, YTDLP_ASSET, "SHA2-256SUMS").await {
            Ok(bytes) => self.install(bytes, YTDLP_ASSET.ends_with(".zip"), &path).await?,
            // Offline or GitHub unreachable: an older copy is better than none.
            Err(e) if path.exists() => {
                let _ = e;
            }
            Err(e) => return Err(e),
        }
        Ok(path)
    }

    /// Path to Deno, downloading it when needed.
    pub async fn deno(&self) -> Result<PathBuf> {
        let _guard = self.lock.lock().await;
        let path = self.deno_path();
        if path.exists() {
            return Ok(path);
        }
        let bytes = self.fetch_verified(DENO_RELEASE, DENO_ASSET, &format!("{DENO_ASSET}.sha256sum")).await?;
        self.install(bytes, true, &path).await?;
        Ok(path)
    }

    /// Asks yt-dlp for the best AAC audio of a song.
    pub async fn resolve(&self, video_id: &str, cookies_file: Option<&Path>) -> Result<StreamInfo> {
        let ytdlp = self.ytdlp().await?;
        // Once Deno is here, use it from the start: without it yt-dlp
        // usually fails YouTube's challenge and has to run a second time.
        let deno = self.deno_path();
        if deno.exists() {
            return self.run(&ytdlp, video_id, cookies_file, Some(&deno)).await;
        }
        match self.run(&ytdlp, video_id, cookies_file, None).await {
            Ok(info) => Ok(info),
            Err(first) => {
                // Newer YouTube player challenges need a JavaScript runtime.
                let Ok(deno) = self.deno().await else { return Err(first) };
                self.run(&ytdlp, video_id, cookies_file, Some(&deno)).await
            }
        }
    }

    async fn run(&self, ytdlp: &Path, video_id: &str, cookies_file: Option<&Path>, deno: Option<&Path>) -> Result<StreamInfo> {
        let mut command = tokio::process::Command::new(ytdlp);
        command
            .args(["--dump-json", "--no-playlist", "--no-warnings", "--no-progress", "--no-update"])
            .args(["-f", "140/bestaudio[ext=m4a]/bestaudio[acodec^=mp4a]"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        if let Some(deno) = deno {
            command.arg("--js-runtimes").arg(format!("deno:{}", deno.display()));
        }
        if let Some(cookies) = cookies_file {
            command.arg("--cookies").arg(cookies);
        }
        command.arg(format!("https://music.youtube.com/watch?v={video_id}"));
        hide_window(&mut command);
        let output =
            tokio::time::timeout(Duration::from_secs(60), command.output()).await.map_err(|_| Error::Tool("yt-dlp timed out".into()))??;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let line = stderr.lines().rfind(|l| l.contains("ERROR")).unwrap_or("yt-dlp failed").trim();
            return Err(Error::Unavailable(line.trim_start_matches("ERROR: ").to_owned()));
        }
        parse(&serde_json::from_slice(&output.stdout)?)
    }
}

/// Reads yt-dlp's `--dump-json` output for one format.
pub fn parse(info: &Value) -> Result<StreamInfo> {
    let url = info.get("url").and_then(Value::as_str).ok_or_else(|| Error::Unavailable("yt-dlp gave no URL".into()))?;
    let user_agent = info
        .pointer("/http_headers/User-Agent")
        .and_then(Value::as_str)
        .unwrap_or("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/143.0.0.0 Safari/537.36");
    let format = AudioFormat {
        itag: info.get("format_id").and_then(Value::as_str).and_then(|s| s.split('-').next()?.parse().ok()).unwrap_or(0),
        mime: format!("audio/{}", info.get("ext").and_then(Value::as_str).unwrap_or("m4a")),
        url: url.to_owned(),
        bitrate: info.get("abr").and_then(Value::as_f64).map(|k| (k * 1000.0) as u32).unwrap_or(0),
        content_length: info.get("filesize").and_then(Value::as_u64),
        loudness_db: None,
        is_default_track: true,
    };
    Ok(StreamInfo {
        formats: vec![format],
        loudness_db: None,
        duration: info.get("duration").and_then(Value::as_f64),
        user_agent: user_agent.to_owned(),
        expires: SystemTime::now() + Duration::from_secs(3 * 3600),
        source: "yt-dlp",
    })
}
