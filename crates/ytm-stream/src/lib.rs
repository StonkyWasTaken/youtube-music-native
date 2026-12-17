//! Finds a song's audio stream and downloads it into a local cache.
//!
//! [`Streams::fetch`] tries YouTube's player API first (fast, no extra
//! programs) and falls back to yt-dlp. Audio is AAC in MP4 (itag 140, about
//! 128 kbps), which the audio engine decodes natively.

mod innertube;
pub mod ytdlp;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};
use tokio::io::AsyncWriteExt;

pub use innertube::parse as parse_player;
pub use ytdlp::Tools;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("network error: {0}")]
    Http(#[from] reqwest::Error),
    #[error("{0}")]
    Io(#[from] std::io::Error),
    #[error("unexpected response: {0}")]
    Json(#[from] serde_json::Error),
    #[error("song unavailable: {0}")]
    Unavailable(String),
    #[error("yt-dlp: {0}")]
    Tool(String),
    #[error("download failed: {0}")]
    Download(String),
}

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Clone, Debug)]
pub struct AudioFormat {
    pub itag: u32,
    pub mime: String,
    pub url: String,
    pub bitrate: u32,
    pub content_length: Option<u64>,
    pub loudness_db: Option<f32>,
    /// False for dubbed or descriptive alternative audio tracks.
    pub is_default_track: bool,
}

impl AudioFormat {
    /// AAC in MP4, the only kind the audio engine plays.
    pub fn is_aac(&self) -> bool {
        self.mime.starts_with("audio/mp4") || self.mime == "audio/m4a"
    }
}

#[derive(Clone, Debug)]
pub struct StreamInfo {
    pub formats: Vec<AudioFormat>,
    /// How much louder than YouTube's reference the song is, in dB.
    pub loudness_db: Option<f32>,
    pub duration: Option<f64>,
    /// The User-Agent the URLs were issued for.
    pub user_agent: String,
    pub expires: SystemTime,
    pub source: &'static str,
}

impl StreamInfo {
    /// The format to download: AAC at 128 kbps if offered, else the best AAC.
    pub fn best(&self) -> Option<&AudioFormat> {
        let aac = self.formats.iter().filter(|f| f.is_aac() && f.is_default_track);
        self.formats.iter().find(|f| f.itag == 140 && f.is_default_track).or_else(|| aac.max_by_key(|f| f.bitrate))
    }

    /// Gain that brings the song to YouTube's reference loudness. Like
    /// YouTube, it only turns loud songs down.
    pub fn normalization_gain_db(&self) -> f32 {
        let loudness = self.best().and_then(|f| f.loudness_db).or(self.loudness_db).unwrap_or(0.0);
        (-loudness).min(0.0)
    }
}

/// Downloaded songs, kept on disk up to a size limit; least recently played go first.
pub struct Cache {
    dir: PathBuf,
    limit: u64,
}

impl Cache {
    pub fn new(dir: impl Into<PathBuf>, limit_bytes: u64) -> Self {
        Self { dir: dir.into(), limit: limit_bytes }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn safe(video_id: &str) -> String {
        video_id.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_').collect()
    }

    pub fn path(&self, video_id: &str) -> PathBuf {
        self.dir.join(format!("{}.m4a", Self::safe(video_id)))
    }

    /// A complete cached copy, marked as recently used.
    pub fn get(&self, video_id: &str) -> Option<PathBuf> {
        let path = self.path(video_id);
        let file = std::fs::File::options().append(true).open(&path).ok()?;
        let _ = file.set_modified(SystemTime::now());
        Some(path)
    }

    /// Deletes the oldest files until the cache fits its limit, never touching `keep`.
    pub fn prune(&self, keep: &[&Path]) {
        let Ok(entries) = std::fs::read_dir(&self.dir) else { return };
        let mut files: Vec<(SystemTime, u64, PathBuf)> = entries
            .filter_map(|e| e.ok())
            .filter_map(|e| {
                let meta = e.metadata().ok()?;
                meta.is_file().then(|| (meta.modified().unwrap_or(SystemTime::UNIX_EPOCH), meta.len(), e.path()))
            })
            .collect();
        let mut total: u64 = files.iter().map(|f| f.1).sum();
        files.sort_by_key(|f| f.0);
        for (_, size, path) in files {
            if total <= self.limit {
                break;
            }
            if keep.iter().any(|k| *k == path) {
                continue;
            }
            if std::fs::remove_file(&path).is_ok() {
                total -= size;
            }
        }
    }

    pub fn size(&self) -> u64 {
        std::fs::read_dir(&self.dir).map(|entries| entries.filter_map(|e| e.ok()?.metadata().ok()).map(|m| m.len()).sum()).unwrap_or(0)
    }

    pub fn clear(&self) {
        if let Ok(entries) = std::fs::read_dir(&self.dir) {
            for entry in entries.flatten() {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }
}

/// A song ready to play from disk.
#[derive(Clone, Debug)]
pub struct Fetched {
    /// Where the audio came from: "cache", "player API" or "yt-dlp".
    pub source: &'static str,
    pub path: PathBuf,
    pub gain_db: f32,
    pub duration: Option<f64>,
}

/// Looks up and downloads songs. Share it behind an `Arc`.
pub struct Streams {
    http: reqwest::Client,
    tools: Tools,
    cache: Cache,
    cookies_file: std::sync::Mutex<Option<PathBuf>>,
    /// Loudness of cached songs, so a cache hit needs no lookup.
    gains: std::sync::Mutex<HashMap<String, (f32, Option<f64>)>>,
    in_flight: tokio::sync::Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
}

const CHUNK: u64 = 2 * 1024 * 1024;

impl Streams {
    /// `tools_dir` holds yt-dlp and Deno; `cache` holds downloaded songs.
    pub fn new(tools_dir: impl Into<PathBuf>, cache: Cache) -> Result<Self> {
        let http = reqwest::Client::builder().connect_timeout(Duration::from_secs(10)).timeout(Duration::from_secs(60)).build()?;
        let gains = load_gains(cache.dir());
        Ok(Self {
            tools: Tools::new(tools_dir, http.clone()),
            http,
            cache,
            cookies_file: Default::default(),
            gains: std::sync::Mutex::new(gains),
            in_flight: Default::default(),
        })
    }

    pub fn cache(&self) -> &Cache {
        &self.cache
    }

    /// A Netscape cookies file for yt-dlp, for songs that need sign-in.
    pub fn set_cookies_file(&self, path: Option<PathBuf>) {
        *self.cookies_file.lock().unwrap() = path;
    }

    /// Finds the stream for a song without downloading it.
    pub async fn resolve(&self, video_id: &str) -> Result<StreamInfo> {
        let fast = async {
            let info = innertube::parse(&innertube::player(&self.http, video_id).await?)?;
            info.best().ok_or_else(|| Error::Unavailable("no AAC stream".into()))?;
            Ok::<_, Error>(info)
        };
        match fast.await {
            Ok(info) => Ok(info),
            Err(fast_error) => {
                let cookies = self.cookies_file.lock().unwrap().clone();
                self.tools.resolve(video_id, cookies.as_deref()).await.map_err(|e| match e {
                    Error::Tool(_) | Error::Io(_) => fast_error,
                    other => other,
                })
            }
        }
    }

    /// Returns the cached file for a song, downloading it first if needed.
    /// `progress` receives (bytes done, total bytes).
    pub async fn fetch(&self, video_id: &str, progress: impl Fn(u64, u64)) -> Result<Fetched> {
        let gate = self.in_flight.lock().await.entry(video_id.to_owned()).or_default().clone();
        let result = {
            let _guard = gate.lock().await;
            self.fetch_locked(video_id, &progress).await
        };
        self.in_flight.lock().await.remove(video_id);
        result
    }

    async fn fetch_locked(&self, video_id: &str, progress: &impl Fn(u64, u64)) -> Result<Fetched> {
        let path = self.cache.path(video_id);
        if self.cache.get(video_id).is_some() {
            let known = self.gains.lock().unwrap().get(video_id).copied();
            if let Some((gain_db, duration)) = known {
                return Ok(Fetched { source: "cache", path, gain_db, duration });
            }
        }
        let info = self.resolve(video_id).await?;
        let mut info_used = info.clone();
        let mut source = info.source;
        if self.cache.get(video_id).is_none() {
            let format = info.best().ok_or_else(|| Error::Unavailable("no AAC stream".into()))?.clone();
            if let Err(error) = self.download(&format, &info.user_agent, &path, progress).await {
                // URLs from the fast path can be refused while yt-dlp's still work.
                if info.source == "yt-dlp" {
                    return Err(error);
                }
                let cookies = self.cookies_file.lock().unwrap().clone();
                let Ok(other) = self.tools.resolve(video_id, cookies.as_deref()).await else { return Err(error) };
                let format = other.best().ok_or_else(|| Error::Unavailable("no AAC stream".into()))?.clone();
                self.download(&format, &other.user_agent, &path, progress).await?;
                source = other.source;
                if info_used.loudness_db.is_none() {
                    info_used.loudness_db = other.loudness_db;
                }
                info_used.duration = info_used.duration.or(other.duration);
            }
        }
        let fetched = Fetched { source, path, gain_db: info_used.normalization_gain_db(), duration: info_used.duration };
        {
            let mut gains = self.gains.lock().unwrap();
            gains.insert(video_id.to_owned(), (fetched.gain_db, fetched.duration));
            save_gains(self.cache.dir(), &gains);
        }
        self.cache.prune(&[&fetched.path]);
        Ok(fetched)
    }

    async fn download(&self, format: &AudioFormat, user_agent: &str, path: &Path, progress: &impl Fn(u64, u64)) -> Result<()> {
        tokio::fs::create_dir_all(self.cache.dir()).await?;
        let partial = path.with_extension("part");
        let mut file = tokio::fs::File::create(&partial).await?;
        let mut done = 0u64;
        let mut total = format.content_length;
        // Ranged requests in small chunks: YouTube throttles single large requests.
        loop {
            if let Some(t) = total {
                if done >= t {
                    break;
                }
            }
            let end = match total {
                Some(t) => (done + CHUNK).min(t) - 1,
                None => done + CHUNK - 1,
            };
            let mut attempt = 0;
            let bytes = loop {
                let result = async {
                    let response = self
                        .http
                        .get(&format.url)
                        .header("User-Agent", user_agent)
                        .header("Range", format!("bytes={done}-{end}"))
                        .send()
                        .await?
                        .error_for_status()?;
                    if total.is_none() {
                        total = response
                            .headers()
                            .get("content-range")
                            .and_then(|v| v.to_str().ok())
                            .and_then(|v| v.rsplit('/').next())
                            .and_then(|v| v.parse().ok());
                    }
                    response.bytes().await
                }
                .await;
                match result {
                    Ok(bytes) => break bytes,
                    Err(e) if attempt < 3 && !e.status().is_some_and(|s| s.as_u16() == 403) => {
                        attempt += 1;
                        tokio::time::sleep(Duration::from_millis(400 * attempt)).await;
                    }
                    Err(e) => {
                        drop(file);
                        let _ = tokio::fs::remove_file(&partial).await;
                        return Err(Error::Download(e.without_url().to_string()));
                    }
                }
            };
            if bytes.is_empty() {
                break;
            }
            file.write_all(&bytes).await?;
            done += bytes.len() as u64;
            progress(done, total.unwrap_or(done));
            if total.is_none() && (bytes.len() as u64) < CHUNK {
                break;
            }
        }
        file.flush().await?;
        drop(file);
        if total.is_some_and(|t| done < t) || done == 0 {
            let _ = tokio::fs::remove_file(&partial).await;
            return Err(Error::Download(format!("stopped after {done} bytes")));
        }
        tokio::fs::rename(&partial, path).await?;
        Ok(())
    }
}

fn gains_file(dir: &Path) -> PathBuf {
    dir.join("loudness.json")
}

fn load_gains(dir: &Path) -> HashMap<String, (f32, Option<f64>)> {
    std::fs::read(gains_file(dir)).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

fn save_gains(dir: &Path, gains: &HashMap<String, (f32, Option<f64>)>) {
    if let Ok(json) = serde_json::to_vec(gains) {
        let _ = std::fs::create_dir_all(dir);
        let _ = std::fs::write(gains_file(dir), json);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> serde_json::Value {
        serde_json::from_str(include_str!("../tests/fixtures/player-android-vr.json")).unwrap()
    }

    #[test]
    fn player_response_gives_aac_with_loudness() {
        let info = parse_player(&fixture()).unwrap();
        let best = info.best().unwrap();
        assert_eq!(best.itag, 140);
        assert!(best.is_aac());
        assert!(best.content_length.unwrap() > 1_000_000);
        assert_eq!(info.duration, Some(213.0));
        // The fixture song is about 1 dB louder than the reference.
        let gain = info.normalization_gain_db();
        assert!((-1.1..-0.8).contains(&gain), "{gain}");
    }

    #[test]
    fn unplayable_songs_report_the_reason() {
        let response = serde_json::json!({ "playabilityStatus": { "status": "LOGIN_REQUIRED", "reason": "Sign in to confirm your age" } });
        let error = parse_player(&response).unwrap_err().to_string();
        assert!(error.contains("Sign in to confirm your age"), "{error}");
    }

    #[test]
    fn quiet_songs_are_not_boosted() {
        let mut info = parse_player(&fixture()).unwrap();
        info.formats.iter_mut().for_each(|f| f.loudness_db = Some(-5.0));
        assert_eq!(info.normalization_gain_db(), 0.0);
    }

    #[test]
    fn checksum_files_in_both_formats() {
        let sums = "aa  other\n57fb976d662123be366065e364f0f4a8924007c2988c7b1ca3b309201333cc7a  yt-dlp_linux\n";
        assert_eq!(
            ytdlp::find_checksum(sums, "yt-dlp_linux").as_deref(),
            Some("57fb976d662123be366065e364f0f4a8924007c2988c7b1ca3b309201333cc7a")
        );
        let ps = "Algorithm : SHA256\nHash      : EFDEB5D780FABA02B4AF2DDDAAAE6B360C188F97F0E43774DF56E0240B7AEADE\nPath : C:\\a\\deno.zip";
        assert_eq!(
            ytdlp::find_checksum(ps, "deno.zip").as_deref(),
            Some("efdeb5d780faba02b4af2dddaaae6b360c188f97f0e43774df56e0240b7aeade")
        );
        assert_eq!(ytdlp::find_checksum("nothing here", "x"), None);
    }

    #[test]
    fn ytdlp_output_is_read() {
        let json = serde_json::json!({
            "format_id": "140", "ext": "m4a", "url": "https://example.invalid/a", "duration": 212.0, "abr": 129.5,
            "filesize": 3449447, "http_headers": { "User-Agent": "UA" }
        });
        let info = ytdlp::parse(&json).unwrap();
        assert_eq!(info.best().unwrap().itag, 140);
        assert_eq!(info.user_agent, "UA");
        assert_eq!(info.normalization_gain_db(), 0.0);
    }

    #[test]
    fn cache_prunes_oldest_first() {
        let dir = std::env::temp_dir().join(format!("ytm-cache-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let cache = Cache::new(&dir, 250);
        for (i, id) in ["old", "mid", "new"].iter().enumerate() {
            let path = cache.path(id);
            std::fs::write(&path, vec![0u8; 100]).unwrap();
            let file = std::fs::File::options().append(true).open(&path).unwrap();
            file.set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(1000 + i as u64)).unwrap();
        }
        cache.prune(&[]);
        assert!(cache.get("old").is_none());
        assert!(cache.get("mid").is_some());
        assert!(cache.get("new").is_some());
        assert_eq!(cache.path("../evil"), dir.join("evil.m4a"));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
