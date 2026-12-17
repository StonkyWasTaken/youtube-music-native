//! Discord Rich Presence through Discord's local IPC.

use discord_rich_presence::activity::{Activity, ActivityType, Assets, Button, Timestamps};
use discord_rich_presence::{DiscordIpc, DiscordIpcClient};
use std::collections::VecDeque;
use std::sync::mpsc::{channel, RecvTimeoutError, Sender};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const CLIENT_ID: &str = "1177081335727267940";

#[derive(Clone, Debug, PartialEq)]
pub struct Presence {
    pub title: String,
    pub artists: String,
    pub album: String,
    pub video_id: String,
    pub image: String,
    pub position: f64,
    /// When `position` was read.
    pub at: Instant,
    pub duration: f64,
    pub playing: bool,
}

pub struct Discord {
    tx: Sender<Option<Presence>>,
}

/// Discord takes at most this many updates per [`WINDOW`]; more queue up
/// on its side and the status falls behind the music.
const UPDATES_PER_WINDOW: usize = 5;
const WINDOW: Duration = Duration::from_secs(20);
/// Changes arriving this close together (a new song brings several) are
/// sent as one update.
const SETTLE: Duration = Duration::from_millis(300);
/// Discord shows images by URL only up to this length.
const MAX_IMAGE_URL: usize = 256;

impl Discord {
    /// Starts a thread that keeps the presence in sync and reconnects
    /// whenever Discord restarts.
    pub fn start() -> Self {
        let (tx, rx) = channel::<Option<Presence>>();
        std::thread::Builder::new()
            .name("discord".into())
            .spawn(move || {
                let mut client: Option<DiscordIpcClient> = None;
                let mut wanted: Option<Presence> = None;
                let mut sent: Option<Option<Presence>> = None;
                let mut sends: VecDeque<Instant> = VecDeque::new();
                let mut last_try = Instant::now() - Duration::from_secs(60);
                // When to look again without a new message: to reconnect, or
                // when the rate limit allows the next update.
                let mut wait = Duration::from_secs(5);
                loop {
                    match rx.recv_timeout(wait) {
                        Ok(p) => {
                            wanted = p;
                            // Let the rest of a burst arrive.
                            let until = Instant::now() + SETTLE;
                            loop {
                                match rx.recv_timeout(until.saturating_duration_since(Instant::now())) {
                                    Ok(p) => wanted = p,
                                    Err(RecvTimeoutError::Timeout) => break,
                                    Err(RecvTimeoutError::Disconnected) => break,
                                }
                            }
                        }
                        Err(RecvTimeoutError::Timeout) => {}
                        Err(RecvTimeoutError::Disconnected) => {
                            if let Some(mut c) = client.take() {
                                let _ = c.clear_activity();
                                let _ = c.close();
                            }
                            return;
                        }
                    }
                    wait = Duration::from_secs(5);
                    if sent.as_ref().is_some_and(|s| same(s, &wanted)) {
                        continue;
                    }
                    while sends.front().is_some_and(|t| t.elapsed() >= WINDOW) {
                        sends.pop_front();
                    }
                    if sends.len() >= UPDATES_PER_WINDOW {
                        wait = WINDOW.saturating_sub(sends[0].elapsed()) + Duration::from_millis(50);
                        continue;
                    }
                    if client.is_none() {
                        if last_try.elapsed() < Duration::from_secs(5) {
                            continue;
                        }
                        last_try = Instant::now();
                        let mut c = DiscordIpcClient::new(CLIENT_ID);
                        if c.connect().is_err() {
                            continue;
                        }
                        client = Some(c);
                    }
                    let c = client.as_mut().unwrap();
                    let result = match &wanted {
                        Some(p) => c.set_activity(activity(p)),
                        None => c.clear_activity(),
                    };
                    sends.push_back(Instant::now());
                    match result {
                        Ok(()) => sent = Some(wanted.clone()),
                        Err(_) => {
                            client = None;
                            sent = None;
                        }
                    }
                }
            })
            .expect("spawn discord thread");
        Self { tx }
    }

    pub fn update(&self, presence: Option<Presence>) {
        let _ = self.tx.send(presence);
    }
}

/// Whether Discord already shows `b`: the same song, state and (within a
/// couple of seconds) the same point in it.
fn same(a: &Option<Presence>, b: &Option<Presence>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => {
            // Seconds since the song started.
            let started = |p: &Presence| p.at.elapsed().as_secs_f64() + p.position;
            Presence { position: 0.0, at: b.at, ..a.clone() } == Presence { position: 0.0, ..b.clone() }
                && (started(a) - started(b)).abs() < 2.0
        }
        _ => false,
    }
}

/// The song's cover, or YouTube's own picture for it when the cover is
/// missing or too long a URL for Discord.
fn image(p: &Presence) -> Option<String> {
    if p.image.starts_with("https://") && p.image.len() <= MAX_IMAGE_URL {
        return Some(p.image.clone());
    }
    (!p.video_id.is_empty()).then(|| format!("https://i.ytimg.com/vi/{}/hqdefault.jpg", p.video_id))
}

fn clip(s: &str) -> String {
    // Discord rejects fields shorter than 2 or longer than 128 characters.
    let mut s: String = s.chars().take(127).collect();
    while s.chars().count() < 2 {
        s.push(' ');
    }
    s
}

fn activity(p: &Presence) -> Activity<'_> {
    let mut activity = Activity::new().activity_type(ActivityType::Listening).details(clip(&p.title)).state(clip(&p.artists));
    let mut assets = Assets::new();
    if let Some(image) = image(p) {
        assets = assets.large_image(image);
    }
    if !p.album.is_empty() {
        assets = assets.large_text(clip(&p.album));
    }
    activity = activity.assets(assets);
    if p.playing && p.duration > 0.0 {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
        let start = now - (p.position + p.at.elapsed().as_secs_f64()) as i64;
        activity = activity.timestamps(Timestamps::new().start(start).end(start + p.duration as i64));
    }
    if !p.video_id.is_empty() {
        activity =
            activity.buttons(vec![Button::new("Listen on YouTube Music", format!("https://music.youtube.com/watch?v={}", p.video_id))]);
    }
    activity
}

#[cfg(test)]
mod tests {
    use super::*;

    fn song() -> Presence {
        Presence {
            title: "Key Point".into(),
            artists: "Classic Sans".into(),
            album: String::new(),
            video_id: "abcdefghijk".into(),
            image: String::new(),
            position: 15.0,
            at: Instant::now(),
            duration: 213.0,
            playing: true,
        }
    }

    #[test]
    fn the_same_moment_later_is_not_sent_again() {
        let earlier = Presence { position: 10.0, at: Instant::now() - Duration::from_secs(5), ..song() };
        assert!(same(&Some(earlier), &Some(song())));
        let seeked = Presence { position: 90.0, ..song() };
        assert!(!same(&Some(song()), &Some(seeked)));
        let other = Presence { title: "Other".into(), ..song() };
        assert!(!same(&Some(song()), &Some(other)));
        assert!(!same(&Some(song()), &None));
    }

    #[test]
    fn a_missing_or_long_cover_falls_back_to_the_video_picture() {
        assert_eq!(image(&song()).unwrap(), "https://i.ytimg.com/vi/abcdefghijk/hqdefault.jpg");
        let long = Presence { image: format!("https://lh3.googleusercontent.com/{}", "a".repeat(300)), ..song() };
        assert_eq!(image(&long).unwrap(), "https://i.ytimg.com/vi/abcdefghijk/hqdefault.jpg");
        let cover = Presence { image: "https://lh3.googleusercontent.com/abc=w544-h544".into(), ..song() };
        assert_eq!(image(&cover).unwrap(), cover.image);
    }
}
