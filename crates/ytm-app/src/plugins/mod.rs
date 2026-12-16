pub mod api;
pub mod discord;
pub mod lyrics;
pub mod media;
pub mod scrobble;
pub mod sponsorblock;

/// A system notification for a new song.
pub fn notify_song(title: &str, artists: &str) {
    let title = title.to_owned();
    let artists = artists.to_owned();
    std::thread::spawn(move || {
        let _ = notify_rust::Notification::new().summary(&title).body(&artists).appname("YouTube Music").timeout(4000).show();
    });
}
