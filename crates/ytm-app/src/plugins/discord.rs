//! Discord Rich Presence through Discord's local IPC.

use discord_rich_presence::activity::{Activity, ActivityType, Assets, Button, Timestamps};
use discord_rich_presence::{DiscordIpc, DiscordIpcClient};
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
    pub duration: f64,
    pub playing: bool,
}

pub struct Discord {
    tx: Sender<Option<Presence>>,
}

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
                let mut dirty = false;
                let mut last_try = Instant::now() - Duration::from_secs(60);
                loop {
                    match rx.recv_timeout(Duration::from_secs(5)) {
                        Ok(p) => {
                            wanted = p;
                            dirty = true;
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
                    if !dirty {
                        continue;
                    }
                    if client.is_none() {
                        if last_try.elapsed() < Duration::from_secs(15) {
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
                    if result.is_err() {
                        client = None;
                    } else {
                        dirty = false;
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
    if p.image.starts_with("https://") {
        assets = assets.large_image(p.image.clone());
    }
    if !p.album.is_empty() {
        assets = assets.large_text(clip(&p.album));
    }
    activity = activity.assets(assets);
    if p.playing && p.duration > 0.0 {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
        let start = now - p.position as i64;
        activity = activity.timestamps(Timestamps::new().start(start).end(start + p.duration as i64));
    }
    if !p.video_id.is_empty() {
        activity =
            activity.buttons(vec![Button::new("Listen on YouTube Music", format!("https://music.youtube.com/watch?v={}", p.video_id))]);
    }
    activity
}
