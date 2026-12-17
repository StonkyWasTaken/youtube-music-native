//! Updates from the project's GitHub releases.
//!
//! Every push to the main branch makes CI publish a release tagged `build-N`
//! with the Windows executable and its SHA-256. A copy built by CI knows its
//! own N (from `YTM_BUILD` at compile time), so it can tell when a newer
//! build is out, download it next to itself, check the hash and swap the
//! files. Windows lets a running program's file be renamed, so the new build
//! takes the old one's place at once and runs from the next start. Copies
//! built anywhere else have no build number and never update themselves.

use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::OnceLock;
use std::time::Duration;

const FEED: &str = "https://api.github.com/repos/StonkyWasTaken/youtube-music-native/releases/latest";
const ASSET: &str = "youtube-music.exe";
const TAG_PREFIX: &str = "build-";

/// Passed to the new copy started by "Restart", which then waits for this
/// one to let go of the single-instance port.
pub const AFTER_UPDATE: &str = "--after-update";

static EXE: OnceLock<Option<PathBuf>> = OnceLock::new();
/// The newest build already put in place (0 for none).
static INSTALLED: AtomicU64 = AtomicU64::new(0);
static BUSY: AtomicBool = AtomicBool::new(false);
static RESTART: AtomicBool = AtomicBool::new(false);

/// This copy's build number, when it can update itself.
pub fn build() -> Option<u64> {
    let build = option_env!("YTM_BUILD").and_then(|b| b.trim().parse().ok()).filter(|n| *n > 0)?;
    (cfg!(windows) && exe().is_some()).then_some(build)
}

/// The executable this copy was started from. Read once at start-up,
/// before an update renames the file.
fn exe() -> Option<&'static Path> {
    EXE.get_or_init(|| std::env::current_exe().ok()).as_deref()
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    PathBuf::from(name)
}

/// Remembers where the app runs from and removes what the last update left.
pub fn init() {
    let Some(exe) = exe() else { return };
    let _ = std::fs::remove_file(with_suffix(exe, ".new"));
    let old = with_suffix(exe, ".old");
    if !old.exists() {
        return;
    }
    // Right after an update the previous copy may still be closing, and
    // Windows will not delete a file that a running program was started from.
    std::thread::spawn(move || {
        for _ in 0..30 {
            if std::fs::remove_file(&old).is_ok() || !old.exists() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(500));
        }
    });
}

#[derive(Debug, PartialEq)]
pub enum Outcome {
    UpToDate(u64),
    /// This build was downloaded and put in place; it runs after a restart.
    Installed(u64),
}

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    #[serde(default)]
    assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct Asset {
    name: String,
    browser_download_url: String,
}

fn build_of(tag: &str) -> Option<u64> {
    tag.strip_prefix(TAG_PREFIX)?.parse().ok()
}

/// The hash from a `.sha256` file: the first word, as lowercase hex.
fn parse_hash(text: &str) -> Option<String> {
    let word = text.split_whitespace().next()?.to_ascii_lowercase();
    (word.len() == 64 && word.bytes().all(|b| b.is_ascii_hexdigit())).then_some(word)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Puts `bytes` in place of `exe`, keeping the old file as `.old` until the
/// next start. On failure the old file stays where it was.
fn install(exe: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let new = with_suffix(exe, ".new");
    let old = with_suffix(exe, ".old");
    std::fs::write(&new, bytes)?;
    if let Ok(meta) = std::fs::metadata(exe) {
        // Keeps the executable bit on Unix.
        let _ = std::fs::set_permissions(&new, meta.permissions());
    }
    let _ = std::fs::remove_file(&old);
    if let Err(e) = std::fs::rename(exe, &old) {
        let _ = std::fs::remove_file(&new);
        return Err(e);
    }
    if let Err(e) = std::fs::rename(&new, exe) {
        let _ = std::fs::rename(&old, exe);
        let _ = std::fs::remove_file(&new);
        return Err(e);
    }
    Ok(())
}

fn error(context: &str, e: impl std::fmt::Display) -> String {
    format!("{context}: {e}")
}

/// Looks for a newer build and installs it. Returns `None` when another
/// check is already running.
pub async fn check(http: &reqwest::Client) -> Option<Result<Outcome, String>> {
    if BUSY.swap(true, Ordering::SeqCst) {
        return None;
    }
    let result = check_now(http).await;
    BUSY.store(false, Ordering::SeqCst);
    Some(result)
}

async fn check_now(http: &reqwest::Client) -> Result<Outcome, String> {
    let (Some(current), Some(exe)) = (build(), exe()) else {
        return Err("this copy was not built for updates".into());
    };
    let have = current.max(INSTALLED.load(Ordering::SeqCst));
    let release: Release = http
        .get(FEED)
        .header("Accept", "application/vnd.github+json")
        .header("User-Agent", "youtube-music-native")
        .send()
        .await
        .and_then(|r| r.error_for_status())
        .map_err(|e| error("cannot reach GitHub", e))?
        .json()
        .await
        .map_err(|e| error("unexpected answer from GitHub", e))?;
    let Some(latest) = build_of(&release.tag_name) else {
        return Ok(Outcome::UpToDate(have));
    };
    if latest <= have {
        return Ok(Outcome::UpToDate(have));
    }
    let url = |name: &str| release.assets.iter().find(|a| a.name == name).map(|a| a.browser_download_url.clone());
    let (Some(exe_url), Some(hash_url)) = (url(ASSET), url(&format!("{ASSET}.sha256"))) else {
        return Err(format!("build {latest} has no Windows download"));
    };
    let download = |url: String, secs: u64| async move {
        http.get(url)
            .header("User-Agent", "youtube-music-native")
            .timeout(Duration::from_secs(secs))
            .send()
            .await
            .and_then(|r| r.error_for_status())?
            .bytes()
            .await
    };
    let hash = download(hash_url, 30).await.map_err(|e| error("download failed", e))?;
    let expected = parse_hash(&String::from_utf8_lossy(&hash)).ok_or("the release has a bad checksum file")?;
    let bytes = download(exe_url, 600).await.map_err(|e| error("download failed", e))?;
    let actual = hex(&Sha256::digest(&bytes));
    if actual != expected {
        return Err(format!("the download of build {latest} is damaged (checksum mismatch)"));
    }
    let exe = exe.to_path_buf();
    tokio::task::spawn_blocking(move || install(&exe, &bytes))
        .await
        .map_err(|e| error("install failed", e))?
        .map_err(|e| error("cannot replace the app file", e))?;
    INSTALLED.store(latest, Ordering::SeqCst);
    Ok(Outcome::Installed(latest))
}

/// Asks `main` to start the new build once this one has shut down.
pub fn request_restart() {
    RESTART.store(true, Ordering::SeqCst);
}

/// Starts the updated app when a restart was asked for. Call last, once
/// settings and the session are saved.
pub fn relaunch_if_requested() {
    if !RESTART.load(Ordering::SeqCst) {
        return;
    }
    if let Some(exe) = exe() {
        if let Err(e) = std::process::Command::new(exe).arg(AFTER_UPDATE).spawn() {
            crate::log!("cannot start the updated app: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_build_tags_and_hashes() {
        assert_eq!(build_of("build-42"), Some(42));
        assert_eq!(build_of("v0.1.0"), None);
        assert_eq!(build_of("build-x"), None);
        let hash = "AB".repeat(32);
        assert_eq!(parse_hash(&format!("{hash}  youtube-music.exe\n")), Some("ab".repeat(32)));
        assert_eq!(parse_hash("abc"), None);
        assert_eq!(hex(&[0, 15, 255]), "000fff");
    }

    #[test]
    fn swaps_the_files() {
        let dir = std::env::temp_dir().join(format!("ytm-update-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("youtube-music.exe");
        std::fs::write(&exe, b"old build").unwrap();
        install(&exe, b"new build").unwrap();
        assert_eq!(std::fs::read(&exe).unwrap(), b"new build");
        assert_eq!(std::fs::read(with_suffix(&exe, ".old")).unwrap(), b"old build");
        assert!(!with_suffix(&exe, ".new").exists());
        // A second update before a restart replaces the leftover `.old`.
        install(&exe, b"newer build").unwrap();
        assert_eq!(std::fs::read(&exe).unwrap(), b"newer build");
        assert_eq!(std::fs::read(with_suffix(&exe, ".old")).unwrap(), b"new build");
        // Nothing is left in a folder the app cannot write to.
        let missing = dir.join("missing").join("youtube-music.exe");
        assert!(install(&missing, b"x").is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
