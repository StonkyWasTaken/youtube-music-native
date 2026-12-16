//! System media controls: Windows SMTC (media keys, volume flyout, lock
//! screen) and MPRIS on Linux.

use souvlaki::{MediaControlEvent, MediaControls, MediaMetadata, MediaPlayback, MediaPosition, PlatformConfig, SeekDirection};
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Command {
    Play,
    Pause,
    Toggle,
    Next,
    Previous,
    Stop,
    SeekBy(f64),
    SeekTo(f64),
}

pub struct Media {
    controls: MediaControls,
}

impl Media {
    /// `hwnd` is the main window handle on Windows.
    pub fn start(hwnd: Option<*mut std::ffi::c_void>, on_command: impl Fn(Command) + Send + 'static) -> Option<Self> {
        let config = PlatformConfig { dbus_name: "youtube_music_native", display_name: "YouTube Music", hwnd };
        let mut controls = MediaControls::new(config).ok()?;
        controls
            .attach(move |event| {
                let command = match event {
                    MediaControlEvent::Play => Command::Play,
                    MediaControlEvent::Pause => Command::Pause,
                    MediaControlEvent::Toggle => Command::Toggle,
                    MediaControlEvent::Next => Command::Next,
                    MediaControlEvent::Previous => Command::Previous,
                    MediaControlEvent::Stop => Command::Stop,
                    MediaControlEvent::Seek(SeekDirection::Forward) => Command::SeekBy(10.0),
                    MediaControlEvent::Seek(SeekDirection::Backward) => Command::SeekBy(-10.0),
                    MediaControlEvent::SeekBy(SeekDirection::Forward, d) => Command::SeekBy(d.as_secs_f64()),
                    MediaControlEvent::SeekBy(SeekDirection::Backward, d) => Command::SeekBy(-d.as_secs_f64()),
                    MediaControlEvent::SetPosition(MediaPosition(d)) => Command::SeekTo(d.as_secs_f64()),
                    _ => return,
                };
                on_command(command);
            })
            .ok()?;
        Some(Self { controls })
    }

    pub fn set_song(&mut self, title: &str, artist: &str, album: &str, cover: &str, duration: f64) {
        let _ = self.controls.set_metadata(MediaMetadata {
            title: Some(title),
            artist: Some(artist),
            album: Some(album),
            cover_url: if cover.is_empty() { None } else { Some(cover) },
            duration: if duration > 0.0 { Some(Duration::from_secs_f64(duration)) } else { None },
        });
    }

    pub fn set_state(&mut self, playing: bool, position: f64) {
        let progress = Some(MediaPosition(Duration::from_secs_f64(position.max(0.0))));
        let _ = self.controls.set_playback(if playing { MediaPlayback::Playing { progress } } else { MediaPlayback::Paused { progress } });
    }

    pub fn clear(&mut self) {
        let _ = self.controls.set_playback(MediaPlayback::Stopped);
    }
}
