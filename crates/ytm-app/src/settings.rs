//! User settings, stored as JSON in the config folder.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub struct PluginInfo {
    pub id: &'static str,
    pub name: &'static str,
    pub description: &'static str,
    pub default: bool,
}

pub const PLUGINS: &[PluginInfo] = &[
    PluginInfo {
        id: "media-controls",
        name: "Media keys and system controls",
        description: "Control playback with the keyboard's media keys and from the Windows media flyout or lock screen.",
        default: true,
    },
    PluginInfo {
        id: "discord",
        name: "Discord Rich Presence",
        description: "Show the song you are listening to on your Discord profile.",
        default: true,
    },
    PluginInfo {
        id: "synced-lyrics",
        name: "Synced lyrics",
        description: "Time-synced lyrics from LRCLIB, highlighted as the song plays. Falls back to YouTube Music's lyrics.",
        default: true,
    },
    PluginInfo {
        id: "sponsorblock",
        name: "SponsorBlock",
        description: "Skip intros, outros and non-music parts of music videos, as reported by the SponsorBlock community.",
        default: true,
    },
    PluginInfo {
        id: "notifications",
        name: "Notifications",
        description: "Show a system notification when the song changes.",
        default: false,
    },
    PluginInfo {
        id: "scrobbler",
        name: "ListenBrainz scrobbler",
        description: "Send what you listen to to ListenBrainz. Needs your user token below.",
        default: false,
    },
    PluginInfo {
        id: "skip-disliked",
        name: "Skip disliked songs",
        description: "Songs you disliked are skipped automatically.",
        default: true,
    },
    PluginInfo { id: "autoplay", name: "Autoplay", description: "When the queue ends, keep playing similar songs.", default: true },
    PluginInfo {
        id: "resume",
        name: "Resume last session",
        description: "Restore the queue and position when the app starts (paused).",
        default: true,
    },
    PluginInfo {
        id: "ambient",
        name: "Ambient mode",
        description: "A soft, blurred version of the artwork behind the Now playing page.",
        default: true,
    },
    PluginInfo { id: "clock", name: "Clock", description: "Show the time in the sidebar.", default: false },
    PluginInfo {
        id: "api-server",
        name: "Local control API",
        description: "Control the player from other apps or scripts at http://127.0.0.1:26538 (this computer only).",
        default: false,
    },
];

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub theme: String,
    pub layout: String,
    pub album_color: bool,
    pub volume: f32,
    pub muted: bool,
    pub crossfade: f32,
    /// Output device name; empty follows the system default.
    pub output_device: String,
    pub window_width: f32,
    pub window_height: f32,
    pub maximized: bool,
    /// Download new builds in the background (copies built by CI only).
    pub auto_update: bool,
    pub normalize: bool,
    pub mono: bool,
    pub eq_enabled: bool,
    pub eq_gains: [f32; 10],
    pub eq_preset: String,
    pub plugins: BTreeMap<String, bool>,
    pub language: String,
    pub region: String,
    pub listenbrainz_token: String,
    pub cache_mb: u64,
    pub shuffle: bool,
    pub repeat: u8,
    pub sponsor_categories: Vec<String>,
    pub disliked: Vec<String>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            theme: "midnight".into(),
            layout: "classic".into(),
            album_color: true,
            volume: 0.8,
            muted: false,
            crossfade: 0.0,
            output_device: String::new(),
            window_width: 0.0,
            window_height: 0.0,
            maximized: false,
            auto_update: true,
            normalize: true,
            mono: false,
            eq_enabled: false,
            eq_gains: [0.0; 10],
            eq_preset: "Flat".into(),
            plugins: BTreeMap::new(),
            language: "en".into(),
            region: "US".into(),
            listenbrainz_token: String::new(),
            cache_mb: 1024,
            shuffle: false,
            repeat: 0,
            sponsor_categories: vec!["music_offtopic".into(), "sponsor".into(), "selfpromo".into(), "intro".into(), "outro".into()],
            disliked: Vec::new(),
        }
    }
}

impl Settings {
    pub fn plugin(&self, id: &str) -> bool {
        self.plugins.get(id).copied().unwrap_or_else(|| PLUGINS.iter().find(|p| p.id == id).is_some_and(|p| p.default))
    }

    pub fn audio(&self) -> ytm_audio::Settings {
        ytm_audio::Settings {
            crossfade: self.crossfade,
            normalize: self.normalize,
            eq_enabled: self.eq_enabled,
            eq_gains: self.eq_gains,
            mono: self.mono,
        }
    }

    pub fn load(path: &Path) -> Self {
        std::fs::read(path).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default()
    }

    pub fn save(&self, path: &Path) {
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Ok(json) = serde_json::to_vec_pretty(self) {
            let tmp = path.with_extension("tmp");
            if std::fs::write(&tmp, json).is_ok() {
                let _ = std::fs::rename(&tmp, path);
            }
        }
    }
}

/// Where the app keeps its files.
#[derive(Clone)]
pub struct Paths {
    pub settings: PathBuf,
    pub session: PathBuf,
    pub cookies: PathBuf,
    pub data: PathBuf,
    pub tools: PathBuf,
    pub cache: PathBuf,
    pub downloads: PathBuf,
}

impl Paths {
    pub fn new() -> Self {
        let dirs = directories::ProjectDirs::from("", "", "YouTube Music Native");
        let (config, data, cache) = match &dirs {
            Some(d) => (d.config_dir().to_path_buf(), d.data_local_dir().to_path_buf(), d.cache_dir().to_path_buf()),
            None => {
                let base = std::env::temp_dir().join("youtube-music-native");
                (base.clone(), base.clone(), base.join("cache"))
            }
        };
        let downloads = directories::UserDirs::new()
            .and_then(|u| u.audio_dir().map(|p| p.to_path_buf()))
            .unwrap_or_else(|| data.join("downloads"))
            .join("YouTube Music");
        Self {
            settings: config.join("settings.json"),
            session: data.join("session.json"),
            cookies: data.join("account.bin"),
            tools: data.join("tools"),
            cache: cache.join("songs"),
            data,
            downloads,
        }
    }
}
