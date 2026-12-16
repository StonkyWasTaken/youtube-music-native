//! Turns API data into the structs the Slint UI displays. Runs on the UI thread.

use crate::thumbs::{self, Thumbs};
use crate::{Card, Shelf, TrackRow};
use slint::{Image, ModelRc, SharedString, VecModel};
use std::rc::Rc;
use ytm_core::{Item, Section, Track, VideoKind};

pub const CARD_PX: u32 = 320;
pub const ROW_PX: u32 = 120;
pub const LARGE_PX: u32 = 720;

pub fn duration(seconds: Option<u32>) -> String {
    match seconds {
        Some(s) if s >= 3600 => format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60),
        Some(s) => format!("{}:{:02}", s / 60, s % 60),
        None => String::new(),
    }
}

pub fn image(thumbs: &Thumbs, url: &str) -> Image {
    thumbs.cached(url).map(Image::from_rgba8).unwrap_or_default()
}

pub fn model<T: Clone + 'static>(items: Vec<T>) -> ModelRc<T> {
    ModelRc::from(Rc::new(VecModel::from(items)))
}

fn is_video(track: &Track) -> bool {
    matches!(track.kind, Some(VideoKind::MusicVideo | VideoKind::Video | VideoKind::Episode))
}

pub fn track_row(thumbs: &Thumbs, track: &Track, index: usize, playing_id: &str) -> TrackRow {
    let url = thumbs::url_for(&track.thumbnails, ROW_PX);
    let mut artists = track.artist_names();
    if artists.is_empty() {
        artists = track.detail.clone().unwrap_or_default();
    }
    TrackRow {
        index: index as i32,
        video_id: track.video_id.clone().into(),
        title: track.title.clone().into(),
        artists: artists.into(),
        artist_id: track.artists.iter().find_map(|a| a.id.clone()).unwrap_or_default().into(),
        album: track.album.as_ref().map(|a| a.name.clone()).unwrap_or_default().into(),
        album_id: track.album.as_ref().and_then(|a| a.id.clone()).unwrap_or_default().into(),
        duration: duration(track.duration).into(),
        thumb: image(thumbs, &url),
        thumb_url: url.into(),
        playing: !playing_id.is_empty() && track.video_id == playing_id,
        playable: track.playable,
    }
}

pub fn track_rows(thumbs: &Thumbs, tracks: &[Track], playing_id: &str) -> Vec<TrackRow> {
    tracks.iter().enumerate().map(|(i, t)| track_row(thumbs, t, i, playing_id)).collect()
}

pub fn card(thumbs: &Thumbs, item: &Item) -> Card {
    let (kind, id, params, title, subtitle, thumbnails, round) = match item {
        Item::Track(t) => (
            if is_video(t) { "video" } else { "song" },
            t.video_id.clone(),
            String::new(),
            t.title.clone(),
            {
                let a = t.artist_names();
                if a.is_empty() {
                    t.detail.clone().unwrap_or_default()
                } else {
                    a
                }
            },
            &t.thumbnails,
            false,
        ),
        Item::Album(a) => {
            let artists = a.artists.iter().map(|r| r.name.as_str()).collect::<Vec<_>>().join(", ");
            let subtitle = [a.kind.clone().unwrap_or_default(), artists, a.year.clone().unwrap_or_default()]
                .into_iter()
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join(" • ");
            ("album", a.id.clone(), String::new(), a.title.clone(), subtitle, &a.thumbnails, false)
        }
        Item::Artist(a) => {
            ("artist", a.id.clone(), String::new(), a.name.clone(), a.detail.clone().unwrap_or_default(), &a.thumbnails, true)
        }
        Item::Playlist(p) => {
            let subtitle = [p.author.clone().unwrap_or_default(), p.detail.clone().unwrap_or_default()]
                .into_iter()
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join(" • ");
            ("playlist", p.id.clone(), String::new(), p.title.clone(), subtitle, &p.thumbnails, false)
        }
        Item::Other(o) => (
            "page",
            o.id.clone(),
            o.params.clone().unwrap_or_default(),
            o.title.clone(),
            o.subtitle.clone().unwrap_or_default(),
            &o.thumbnails,
            false,
        ),
    };
    let url = thumbs::url_for(thumbnails, CARD_PX);
    Card {
        kind: kind.into(),
        id: id.into(),
        params: params.into(),
        title: title.into(),
        subtitle: subtitle.into(),
        thumb: image(thumbs, &url),
        thumb_url: url.into(),
        round,
    }
}

/// Songs with small square artwork are listed as rows; everything else,
/// including videos, is shown as cards.
pub fn split(section: &Section) -> (Vec<Track>, Vec<&Item>) {
    let mut rows = Vec::new();
    let mut cards = Vec::new();
    for item in &section.items {
        match item {
            Item::Track(t) if !is_video(t) && t.thumbnails.iter().all(|th| th.width <= 130) => rows.push(t.clone()),
            other => cards.push(other),
        }
    }
    (rows, cards)
}

/// A shelf, plus the songs it lists as rows (for playing them later).
pub fn shelf(thumbs: &Thumbs, section: &Section, playing_id: &str) -> (Shelf, Vec<Track>) {
    let (rows, cards) = split(section);
    let shelf = Shelf {
        title: section.title.clone().into(),
        subtitle: section.subtitle.clone().unwrap_or_default().into(),
        cards: model(cards.iter().map(|i| card(thumbs, i)).collect()),
        tracks: model(track_rows(thumbs, &rows, playing_id)),
        more_id: section.more.as_ref().map(|m| m.browse_id.clone()).unwrap_or_default().into(),
        more_params: section.more.as_ref().and_then(|m| m.params.clone()).unwrap_or_default().into(),
    };
    (shelf, rows)
}

/// Thumbnail URLs used in a list of shelves, for loading.
pub fn shelf_urls(shelves: &[Shelf]) -> Vec<(SharedString, u32)> {
    use slint::Model;
    let mut urls = Vec::new();
    for shelf in shelves {
        urls.extend(shelf.cards.iter().map(|c| (c.thumb_url, CARD_PX)));
        urls.extend(shelf.tracks.iter().map(|t| (t.thumb_url, ROW_PX)));
    }
    urls
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations() {
        assert_eq!(duration(Some(59)), "0:59");
        assert_eq!(duration(Some(213)), "3:33");
        assert_eq!(duration(Some(3723)), "1:02:03");
        assert_eq!(duration(None), "");
    }
}
