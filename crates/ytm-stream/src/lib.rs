//! Finds a song's audio stream and downloads it into a local cache.
//!
//! [`Streams::fetch`] tries YouTube's player API first (fast, no extra
//! programs) and falls back to yt-dlp. Audio is AAC in MP4 (itag 140, about
//! 128 kbps), which the audio engine decodes natively.

mod download;
mod innertube;
pub mod ytdlp;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

pub use download::{Buffer, Reader, Status};
pub use innertube::{parse as parse_player, Client};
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
    /// The server refused the URL (403 or 410): a fresh one may still work.
    #[error("download refused: {0}")]
    Refused(String),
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
    /// Where the audio came from: "cache", a player client's name or "yt-dlp".
    pub source: &'static str,
    pub path: PathBuf,
    pub gain_db: f32,
    pub duration: Option<f64>,
}

/// Where to read a song that is ready to start.
#[derive(Clone, Debug)]
pub enum Audio {
    /// Complete in the cache.
    File(PathBuf),
    /// Still downloading; read it through [`Buffer::reader`].
    Stream(Arc<Buffer>),
}

/// A song that can start playing, possibly before its download finished.
#[derive(Clone, Debug)]
pub struct Opened {
    /// Where the audio came from: "cache", a player client's name or "yt-dlp".
    pub source: &'static str,
    pub audio: Audio,
    pub gain_db: f32,
    pub duration: Option<f64>,
    /// How long each step took, for the log.
    pub steps: String,
}

/// Receives (bytes done, total bytes) while a song downloads.
pub type Progress = Arc<dyn Fn(u64, u64) + Send + Sync>;

struct Active {
    buffer: Arc<Buffer>,
    source: &'static str,
    gain_db: f32,
    duration: Option<f64>,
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
    active: std::sync::Mutex<HashMap<String, Arc<Active>>>,
    /// Streams looked up ahead of time, until their URLs expire.
    resolved: std::sync::Mutex<HashMap<String, StreamInfo>>,
    /// Downloads refused in a row for URLs from the player clients; after a
    /// few, they are skipped for a while and songs go straight to yt-dlp.
    fast_failures: std::sync::atomic::AtomicU32,
    fast_off_until: std::sync::Mutex<Option<std::time::Instant>>,
}

const FAST_FAILURES_TO_SKIP: u32 = 2;
const FAST_SKIP_FOR: Duration = Duration::from_secs(10 * 60);
/// How long the player clients get before yt-dlp starts alongside them.
const YTDLP_AFTER: Duration = Duration::from_millis(2500);

impl Streams {
    /// `tools_dir` holds yt-dlp and Deno; `cache` holds downloaded songs.
    pub fn new(tools_dir: impl Into<PathBuf>, cache: Cache) -> Result<Self> {
        let http = reqwest::Client::builder().connect_timeout(Duration::from_secs(10)).timeout(Duration::from_secs(30)).build()?;
        let gains = load_gains(cache.dir());
        Ok(Self {
            tools: Tools::new(tools_dir, http.clone()),
            http,
            cache,
            cookies_file: Default::default(),
            gains: std::sync::Mutex::new(gains),
            in_flight: Default::default(),
            active: Default::default(),
            resolved: Default::default(),
            fast_failures: Default::default(),
            fast_off_until: Default::default(),
        })
    }

    pub fn cache(&self) -> &Cache {
        &self.cache
    }

    /// A Netscape cookies file for yt-dlp, for songs that need sign-in.
    pub fn set_cookies_file(&self, path: Option<PathBuf>) {
        *self.cookies_file.lock().unwrap() = path;
    }

    /// Whether any song is downloading now.
    pub fn is_downloading(&self) -> bool {
        !self.active.lock().unwrap().is_empty()
    }

    fn fast_path_on(&self) -> bool {
        let mut off = self.fast_off_until.lock().unwrap();
        match *off {
            Some(until) if std::time::Instant::now() < until => false,
            Some(_) => {
                *off = None;
                self.fast_failures.store(0, std::sync::atomic::Ordering::Relaxed);
                true
            }
            None => true,
        }
    }

    fn fast_path_result(&self, ok: bool) {
        use std::sync::atomic::Ordering;
        if ok {
            self.fast_failures.store(0, Ordering::Relaxed);
        } else if self.fast_failures.fetch_add(1, Ordering::Relaxed) + 1 >= FAST_FAILURES_TO_SKIP {
            *self.fast_off_until.lock().unwrap() = Some(std::time::Instant::now() + FAST_SKIP_FOR);
        }
    }

    /// Looks up a song's stream ahead of time, so starting it later skips
    /// that step. Does nothing for cached or already looked-up songs.
    pub async fn prepare(&self, video_id: &str) {
        if self.cache.get(video_id).is_some() || self.cached_info(video_id).is_some() || self.active.lock().unwrap().contains_key(video_id)
        {
            return;
        }
        if let Ok(info) = self.resolve(video_id).await {
            let mut resolved = self.resolved.lock().unwrap();
            let now = SystemTime::now();
            resolved.retain(|_, i| i.expires > now);
            resolved.insert(video_id.to_owned(), info);
        }
    }

    /// A looked-up stream whose URLs are good for at least a few more minutes.
    fn cached_info(&self, video_id: &str) -> Option<StreamInfo> {
        let soon = SystemTime::now() + Duration::from_secs(300);
        self.resolved.lock().unwrap().get(video_id).filter(|i| i.expires > soon).cloned()
    }

    /// Finds the stream for a song without downloading it.
    pub async fn resolve(&self, video_id: &str) -> Result<StreamInfo> {
        self.resolve_except(video_id, &[]).await
    }

    /// Finds the stream, leaving out the sources in `skip`. The player
    /// clients race each other; yt-dlp, which takes seconds, joins only when
    /// they all failed or are slow to answer.
    async fn resolve_except(&self, video_id: &str, skip: &[&str]) -> Result<StreamInfo> {
        let clients: Vec<Client> =
            if self.fast_path_on() { Client::ALL.into_iter().filter(|c| !skip.contains(&c.name())).collect() } else { Vec::new() };
        let use_ytdlp = !skip.contains(&"yt-dlp");
        let fast = race(&self.http, video_id, &clients);
        tokio::pin!(fast);
        let fast_error = match tokio::time::timeout(YTDLP_AFTER, &mut fast).await {
            Ok(Ok(info)) => return Ok(info),
            Ok(Err(e)) => Some(e),
            Err(_) => None,
        };
        if !use_ytdlp {
            return match fast_error {
                Some(e) => Err(e),
                None => fast.await,
            };
        }
        let slow = self.ytdlp_resolve(video_id);
        tokio::pin!(slow);
        // yt-dlp's reason is the better one, unless yt-dlp itself could not run.
        let pick = |fast: Error, slow: Error| match slow {
            Error::Tool(_) | Error::Io(_) if !clients.is_empty() => fast,
            other => other,
        };
        match fast_error {
            Some(fast) => slow.await.map_err(|e| pick(fast, e)),
            None => tokio::select! {
                r = &mut fast => match r {
                    Ok(info) => Ok(info),
                    Err(fast) => slow.await.map_err(|e| pick(fast, e)),
                },
                r = &mut slow => match r {
                    Ok(info) => Ok(info),
                    Err(slow) => fast.await.map_err(|fast| pick(fast, slow)),
                },
            },
        }
    }

    async fn ytdlp_resolve(&self, video_id: &str) -> Result<StreamInfo> {
        let cookies = self.cookies_file.lock().unwrap().clone();
        self.tools.resolve(video_id, cookies.as_deref()).await
    }

    /// Returns the cached file for a song, downloading it first if needed.
    /// `progress` receives (bytes done, total bytes).
    pub async fn fetch(self: &Arc<Self>, video_id: &str, progress: impl Fn(u64, u64) + Send + Sync + 'static) -> Result<Fetched> {
        let opened = self.open(video_id, Arc::new(progress)).await?;
        let path = match &opened.audio {
            Audio::File(path) => path.clone(),
            Audio::Stream(buffer) => match buffer.finished().await {
                Status::Saved => self.cache.path(video_id),
                Status::Failed(e) => return Err(Error::Download(e)),
                Status::Downloading { .. } => return Err(Error::Download("download stopped".into())),
            },
        };
        Ok(Fetched { source: opened.source, path, gain_db: opened.gain_db, duration: opened.duration })
    }

    /// Gets a song ready to play: from the cache, or as soon as the start of
    /// its download arrived. The rest keeps downloading in the background
    /// and goes into the cache.
    pub async fn open(self: &Arc<Self>, video_id: &str, progress: Progress) -> Result<Opened> {
        let gate = self.in_flight.lock().await.entry(video_id.to_owned()).or_default().clone();
        let result = {
            let _guard = gate.lock().await;
            self.open_locked(video_id, progress).await
        };
        self.in_flight.lock().await.remove(video_id);
        result
    }

    async fn open_locked(self: &Arc<Self>, video_id: &str, progress: Progress) -> Result<Opened> {
        let path = self.cache.path(video_id);
        if self.cache.get(video_id).is_some() {
            let known = self.gains.lock().unwrap().get(video_id).copied();
            let (gain_db, duration) = match known {
                Some(known) => known,
                None => match self.resolve(video_id).await {
                    Ok(info) => {
                        let known = (info.normalization_gain_db(), info.duration);
                        self.remember_gain(video_id, known);
                        known
                    }
                    Err(_) => (0.0, None),
                },
            };
            return Ok(Opened { source: "cache", audio: Audio::File(path), gain_db, duration, steps: String::new() });
        }
        let running = self.active.lock().unwrap().get(video_id).cloned();
        if let Some(active) = running {
            return Ok(Opened {
                source: active.source,
                audio: Audio::Stream(active.buffer.clone()),
                gain_db: active.gain_db,
                duration: active.duration,
                steps: "joined its download".into(),
            });
        }
        let started = std::time::Instant::now();
        let looked_up = self.resolved.lock().unwrap().remove(video_id);
        let (mut info, mut steps) = match looked_up {
            Some(info) if info.expires > SystemTime::now() + Duration::from_secs(60) => (info, "looked up earlier".to_owned()),
            _ => {
                let info = self.resolve(video_id).await?;
                let steps = format!("looked up by {} in {} ms", info.source, started.elapsed().as_millis());
                (info, steps)
            }
        };
        let mut skip: Vec<&'static str> = Vec::new();
        loop {
            let began = std::time::Instant::now();
            match self.start(video_id, &info, progress.clone()).await {
                Ok(mut opened) => {
                    if info.source != "yt-dlp" {
                        self.fast_path_result(true);
                    }
                    opened.steps = format!("{steps}, first part in {} ms", began.elapsed().as_millis());
                    return Ok(opened);
                }
                // A URL can be refused while another client's still works:
                // try the other player client, then yt-dlp.
                Err(error) if info.source != "yt-dlp" => {
                    if matches!(error, Error::Refused(_)) {
                        self.fast_path_result(false);
                    }
                    skip.push(info.source);
                    let again = std::time::Instant::now();
                    let Ok(mut other) = self.resolve_except(video_id, &skip).await else { return Err(error) };
                    steps =
                        format!("{steps}, {} refused ({error}), then {} in {} ms", info.source, other.source, again.elapsed().as_millis());
                    other.loudness_db = other.loudness_db.or(info.loudness_db);
                    other.duration = other.duration.or(info.duration);
                    info = other;
                }
                Err(error) => return Err(error),
            }
        }
    }

    /// Downloads the first part, then the rest in the background.
    async fn start(self: &Arc<Self>, video_id: &str, info: &StreamInfo, progress: Progress) -> Result<Opened> {
        let format = info.best().ok_or_else(|| Error::Unavailable("no AAC stream".into()))?.clone();
        let user_agent = info.user_agent.clone();
        let head = format.content_length.map_or(download::HEAD, |t| t.min(download::HEAD));
        let (first, total) = get_range(&self.http, &format.url, &user_agent, 0, head).await?;
        let total = format.content_length.or(total).unwrap_or(first.len() as u64);
        if total == 0 {
            return Err(Error::Download("empty file".into()));
        }
        let buffer = Buffer::new(total);
        if buffer.take_part() != Some(0) || !buffer.put(0, &first) {
            return Err(Error::Download(format!("unexpected first part of {} bytes", first.len())));
        }
        progress(first.len() as u64, total);
        let active = Arc::new(Active {
            buffer: buffer.clone(),
            source: info.source,
            gain_db: info.normalization_gain_db(),
            duration: info.duration,
        });
        self.active.lock().unwrap().insert(video_id.to_owned(), active.clone());

        let opened = Opened {
            source: info.source,
            audio: Audio::Stream(buffer.clone()),
            gain_db: active.gain_db,
            duration: active.duration,
            steps: String::new(),
        };
        let streams = self.clone();
        let id = video_id.to_owned();
        let link = Arc::new(Link::new(format.url.clone(), user_agent.clone()));
        tokio::spawn(async move {
            let mut workers = Vec::new();
            for _ in 0..download::CONNECTIONS.min(buffer.parts()) {
                let (streams, id, itag, link, buffer, progress) =
                    (streams.clone(), id.clone(), format.itag, link.clone(), buffer.clone(), progress.clone());
                workers.push(tokio::spawn(async move {
                    while let Some(part) = buffer.take_part() {
                        let (start, end) = buffer.range(part);
                        let (url, user_agent, version) = link.current();
                        match get_range(&streams.http, &url, &user_agent, start, end - start).await {
                            Ok((bytes, _)) if buffer.put(part, &bytes) => {
                                progress(buffer.done(), buffer.len());
                            }
                            Ok((bytes, _)) => buffer.fail(format!("part {part} came back with {} bytes", bytes.len())),
                            // YouTube can stop honouring a URL partway through
                            // a song. Look the song up again and carry on from
                            // the parts still missing.
                            Err(Error::Refused(e)) => {
                                buffer.release(part);
                                if let Err(e) = streams.refresh(&id, itag, buffer.len(), &link, version, e).await {
                                    buffer.fail(e.to_string());
                                }
                            }
                            Err(e) => buffer.fail(e.to_string()),
                        }
                    }
                }));
            }
            for worker in workers {
                let _ = worker.await;
            }
            if let Some(bytes) = buffer.contents() {
                match streams.save(&id, &bytes).await {
                    Ok(path) => {
                        streams.remember_gain(&id, (active.gain_db, active.duration));
                        streams.cache.prune(&[&path]);
                        buffer.set_saved();
                    }
                    Err(e) => buffer.fail(format!("cannot save the song: {e}")),
                }
            }
            streams.active.lock().unwrap().remove(&id);
        });
        Ok(opened)
    }

    /// Replaces a refused URL with a fresh one for the same file. Only the
    /// first worker to see the refusal looks the song up; the others wait
    /// and use what it found.
    async fn refresh(&self, video_id: &str, itag: u32, total: u64, link: &Link, version: u32, error: String) -> Result<()> {
        let mut refreshing = link.refreshing.lock().await;
        if link.current().2 != version {
            return Ok(());
        }
        if *refreshing >= MAX_REFRESHES {
            return Err(Error::Refused(error));
        }
        *refreshing += 1;
        let same_file = |info: &StreamInfo| {
            info.formats.iter().find(|f| f.itag == itag && f.content_length.is_none_or(|n| n == total)).map(|f| f.url.clone())
        };
        let fresh = |info: StreamInfo| same_file(&info).map(|url| (url, info.user_agent));
        let clients: &[Client] = if self.fast_path_on() { &Client::ALL } else { &[] };
        let found = match race(&self.http, video_id, clients).await.ok().and_then(fresh) {
            Some(found) => Some(found),
            None => self.ytdlp_resolve(video_id).await.ok().and_then(fresh),
        };
        let (url, user_agent) = found.ok_or(Error::Refused(error))?;
        link.replace(url, user_agent);
        Ok(())
    }

    async fn save(&self, video_id: &str, bytes: &[u8]) -> std::io::Result<PathBuf> {
        tokio::fs::create_dir_all(self.cache.dir()).await?;
        let path = self.cache.path(video_id);
        let partial = path.with_extension("part");
        tokio::fs::write(&partial, bytes).await?;
        tokio::fs::rename(&partial, &path).await?;
        Ok(path)
    }

    fn remember_gain(&self, video_id: &str, known: (f32, Option<f64>)) {
        let mut gains = self.gains.lock().unwrap();
        gains.insert(video_id.to_owned(), known);
        save_gains(self.cache.dir(), &gains);
    }
}

/// Asks every client at once; the first usable answer wins and the others
/// are cancelled.
async fn race(http: &reqwest::Client, video_id: &str, clients: &[Client]) -> Result<StreamInfo> {
    let mut lookups = tokio::task::JoinSet::new();
    for &client in clients {
        let (http, id) = (http.clone(), video_id.to_owned());
        lookups.spawn(async move { innertube::lookup(&http, &id, client).await });
    }
    let mut failure: Option<Error> = None;
    while let Some(result) = lookups.join_next().await {
        match result {
            Ok(Ok(info)) => return Ok(info),
            // The song's own reason (age, region) says more than a network error.
            Ok(Err(e)) if failure.as_ref().is_none_or(|f| !matches!(f, Error::Unavailable(_))) => failure = Some(e),
            _ => {}
        }
    }
    Err(failure.unwrap_or_else(|| Error::Unavailable("no player client is on".into())))
}

/// How many times one download may swap a refused URL for a fresh one.
const MAX_REFRESHES: u32 = 3;

/// The URL a download's workers fetch from, which changes when YouTube
/// refuses it partway through.
struct Link {
    now: std::sync::Mutex<(String, String, u32)>,
    refreshing: tokio::sync::Mutex<u32>,
}

impl Link {
    fn new(url: String, user_agent: String) -> Self {
        Self { now: std::sync::Mutex::new((url, user_agent, 0)), refreshing: Default::default() }
    }

    /// URL, User-Agent and how many times they changed.
    fn current(&self) -> (String, String, u32) {
        self.now.lock().unwrap().clone()
    }

    fn replace(&self, url: String, user_agent: String) {
        let mut now = self.now.lock().unwrap();
        *now = (url, user_agent, now.2 + 1);
    }
}

/// Fetches `len` bytes from `start`, retrying brief failures. Also returns
/// the file's total size when the server states it.
async fn get_range(http: &reqwest::Client, url: &str, user_agent: &str, start: u64, len: u64) -> Result<(bytes::Bytes, Option<u64>)> {
    let end = start + len - 1;
    let mut attempt = 0;
    loop {
        let result = async {
            let response = http
                .get(url)
                .header("User-Agent", user_agent)
                .header("Range", format!("bytes={start}-{end}"))
                .send()
                .await?
                .error_for_status()?;
            let total = response
                .headers()
                .get("content-range")
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.rsplit('/').next())
                .and_then(|v| v.parse().ok());
            Ok::<_, reqwest::Error>((response.bytes().await?, total))
        }
        .await;
        match result {
            Ok(got) => return Ok(got),
            Err(e) if e.status().is_some_and(|s| s.as_u16() == 403 || s.as_u16() == 410) => {
                return Err(Error::Refused(e.without_url().to_string()));
            }
            Err(_) if attempt < 3 => {
                attempt += 1;
                tokio::time::sleep(Duration::from_millis(400 * attempt)).await;
            }
            Err(e) => return Err(Error::Download(e.without_url().to_string())),
        }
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
        let info = parse_player(&fixture(), Client::AndroidVr).unwrap();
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
        let error = parse_player(&response, Client::AndroidVr).unwrap_err().to_string();
        assert!(error.contains("Sign in to confirm your age"), "{error}");
    }

    #[test]
    fn quiet_songs_are_not_boosted() {
        let mut info = parse_player(&fixture(), Client::AndroidVr).unwrap();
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

    /// Serves `body` with Range support, each request taking `delay`, like a
    /// throttled video server. Returns the URL and a request counter.
    async fn range_server(body: Vec<u8>, delay: Duration) -> (String, Arc<std::sync::atomic::AtomicUsize>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/audio", listener.local_addr().unwrap());
        let body = Arc::new(body);
        let count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = count.clone();
        tokio::spawn(async move {
            loop {
                let (mut socket, _) = listener.accept().await.unwrap();
                let (body, counter) = (body.clone(), counter.clone());
                tokio::spawn(async move {
                    let mut request = vec![0u8; 4096];
                    let n = socket.read(&mut request).await.unwrap_or(0);
                    let text = String::from_utf8_lossy(&request[..n]).to_lowercase();
                    let range = text.lines().find_map(|l| l.strip_prefix("range: bytes=")).unwrap_or("0-").trim().to_owned();
                    let (a, b) = range.split_once('-').unwrap();
                    let start: usize = a.parse().unwrap();
                    let end: usize = b.parse().map(|e: usize| e.min(body.len() - 1)).unwrap_or(body.len() - 1);
                    counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    tokio::time::sleep(delay).await;
                    let head = format!(
                        "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {start}-{end}/{}\r\nConnection: close\r\n\r\n",
                        end + 1 - start,
                        body.len()
                    );
                    let _ = socket.write_all(head.as_bytes()).await;
                    let _ = socket.write_all(&body[start..=end]).await;
                });
            }
        });
        (url, count)
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn plays_from_the_first_part_and_downloads_the_rest_in_parallel() {
        // Parts of 64, 64, 128, 128 KB, then 4 × 256 KB and a bit.
        let body: Vec<u8> = (0..(384 * 1024 + download::PART * 4 + 1234)).map(|i| (i * 7 % 256) as u8).collect();
        let (url, requests) = range_server(body.clone(), Duration::from_millis(150)).await;
        let dir = std::env::temp_dir().join(format!("ytm-stream-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let streams = Arc::new(Streams::new(dir.join("tools"), Cache::new(dir.join("cache"), 1 << 30)).unwrap());
        let info = StreamInfo {
            formats: vec![AudioFormat {
                itag: 140,
                mime: "audio/mp4".into(),
                url,
                bitrate: 128_000,
                content_length: None,
                loudness_db: Some(2.0),
                is_default_track: true,
            }],
            loudness_db: None,
            duration: Some(200.0),
            user_agent: "test".into(),
            expires: SystemTime::now(),
            source: "android_vr",
        };
        let started = std::time::Instant::now();
        let opened = streams.start("abc", &info, Arc::new(|_, _| {})).await.unwrap();
        // Ready after one request, not nine.
        assert!(started.elapsed() < Duration::from_millis(600), "{:?}", started.elapsed());
        assert_eq!(opened.gain_db, -2.0);
        let Audio::Stream(buffer) = opened.audio else { panic!("expected a stream") };
        assert!(!buffer.is_complete());
        assert!(streams.is_downloading());
        assert_eq!(buffer.finished().await, Status::Saved);
        // Eight more parts over four connections: about two rounds, not eight.
        assert_eq!(buffer.parts(), 9);
        assert!(started.elapsed() < Duration::from_millis(150 * 5), "{:?}", started.elapsed());
        assert_eq!(requests.load(std::sync::atomic::Ordering::SeqCst), 9);
        assert_eq!(std::fs::read(streams.cache.path("abc")).unwrap(), body);
        for _ in 0..50 {
            if !streams.is_downloading() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(!streams.is_downloading());
        // Next time it comes from the cache, with its loudness remembered.
        let again = streams.open("abc", Arc::new(|_, _| {})).await.unwrap();
        assert_eq!(again.source, "cache");
        assert_eq!(again.gain_db, -2.0);
        std::fs::remove_dir_all(&dir).unwrap();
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
