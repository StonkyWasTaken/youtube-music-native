//! ListenBrainz scrobbling: "playing now", then a listen after half the
//! song or four minutes, whichever comes first.

use serde_json::json;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[derive(Clone, Debug)]
pub struct Song {
    pub title: String,
    pub artist: String,
    pub album: String,
    pub video_id: String,
    pub duration: u32,
}

pub fn threshold(duration: u32) -> f64 {
    if duration == 0 {
        240.0
    } else {
        (duration as f64 / 2.0).min(240.0)
    }
}

pub async fn submit(http: &reqwest::Client, token: &str, song: &Song, playing_now: bool) -> Result<(), String> {
    let mut metadata = json!({
        "artist_name": song.artist,
        "track_name": song.title,
        "additional_info": {
            "media_player": "YouTube Music Native",
            "submission_client": "YouTube Music Native",
            "music_service": "music.youtube.com",
            "origin_url": format!("https://music.youtube.com/watch?v={}", song.video_id),
            "duration_ms": song.duration * 1000,
        }
    });
    if !song.album.is_empty() {
        metadata["release_name"] = json!(song.album);
    }
    let mut listen = json!({ "track_metadata": metadata });
    if !playing_now {
        listen["listened_at"] = json!(SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0));
    }
    let body = json!({ "listen_type": if playing_now { "playing_now" } else { "single" }, "payload": [listen] });
    let response = http
        .post("https://api.listenbrainz.org/1/submit-listens")
        .header("Authorization", format!("Token {token}"))
        .json(&body)
        .timeout(Duration::from_secs(10))
        .send()
        .await
        .map_err(|e| e.without_url().to_string())?;
    if response.status().is_success() {
        Ok(())
    } else {
        Err(format!("ListenBrainz answered {}", response.status()))
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn listens_count_after_half_or_four_minutes() {
        assert_eq!(super::threshold(200), 100.0);
        assert_eq!(super::threshold(900), 240.0);
        assert_eq!(super::threshold(0), 240.0);
    }
}
