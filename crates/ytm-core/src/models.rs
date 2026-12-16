//! Plain data returned by the client. Nothing here depends on the response layout.

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Thumbnail {
    pub url: String,
    pub width: u32,
    pub height: u32,
}

/// Picks the smallest thumbnail at least `size` pixels wide, or the largest one.
pub fn best_thumbnail(thumbnails: &[Thumbnail], size: u32) -> Option<&Thumbnail> {
    thumbnails.iter().filter(|t| t.width >= size).min_by_key(|t| t.width).or_else(|| thumbnails.iter().max_by_key(|t| t.width))
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtistRef {
    pub name: String,
    /// Channel id (`UC…`) when the artist has a page.
    pub id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AlbumRef {
    pub name: String,
    /// Album browse id (`MPREb_…`).
    pub id: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum VideoKind {
    /// Official audio track ("Song").
    Song,
    /// Official music video.
    MusicVideo,
    /// Any other uploaded video.
    Video,
    /// Podcast episode.
    Episode,
}

impl VideoKind {
    pub(crate) fn from_music_video_type(value: &str) -> Option<Self> {
        Some(match value {
            "MUSIC_VIDEO_TYPE_ATV" => Self::Song,
            "MUSIC_VIDEO_TYPE_OMV" | "MUSIC_VIDEO_TYPE_OFFICIAL_SOURCE_MUSIC" => Self::MusicVideo,
            "MUSIC_VIDEO_TYPE_UGC" => Self::Video,
            "MUSIC_VIDEO_TYPE_PODCAST_EPISODE" => Self::Episode,
            _ => return None,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Track {
    pub video_id: String,
    pub title: String,
    pub artists: Vec<ArtistRef>,
    pub album: Option<AlbumRef>,
    /// Length in seconds, when the listing shows it.
    pub duration: Option<u32>,
    pub thumbnails: Vec<Thumbnail>,
    pub kind: Option<VideoKind>,
    /// Identifies this entry inside a playlist (needed to remove or move it).
    pub set_video_id: Option<String>,
    /// False for greyed-out entries that cannot be played in this region.
    pub playable: bool,
    /// Short extra text such as "1.9B plays" or "22M views".
    pub detail: Option<String>,
}

impl Track {
    pub fn artist_names(&self) -> String {
        self.artists.iter().map(|a| a.name.as_str()).collect::<Vec<_>>().join(", ")
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AlbumItem {
    pub id: String,
    pub title: String,
    pub artists: Vec<ArtistRef>,
    /// "Album", "Single", "EP"…
    pub kind: Option<String>,
    pub year: Option<String>,
    pub thumbnails: Vec<Thumbnail>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ArtistItem {
    pub id: String,
    pub name: String,
    /// "7.24M subscribers", "74.8M monthly audience"…
    pub detail: Option<String>,
    pub thumbnails: Vec<Thumbnail>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PlaylistItem {
    /// Browse id, including the `VL` prefix for regular playlists.
    pub id: String,
    pub title: String,
    pub author: Option<String>,
    pub detail: Option<String>,
    pub thumbnails: Vec<Thumbnail>,
}

impl PlaylistItem {
    /// The playlist id without the browse prefix, as used to play it.
    pub fn playlist_id(&self) -> &str {
        self.id.strip_prefix("VL").unwrap_or(&self.id)
    }
}

/// A page the app can open but does not model in detail (podcast, profile…).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PageLink {
    pub id: String,
    pub page_type: String,
    pub title: String,
    pub subtitle: Option<String>,
    pub thumbnails: Vec<Thumbnail>,
    pub params: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Item {
    Track(Track),
    Album(AlbumItem),
    Artist(ArtistItem),
    Playlist(PlaylistItem),
    Other(PageLink),
}

impl Item {
    pub fn title(&self) -> &str {
        match self {
            Item::Track(t) => &t.title,
            Item::Album(a) => &a.title,
            Item::Artist(a) => &a.name,
            Item::Playlist(p) => &p.title,
            Item::Other(o) => &o.title,
        }
    }
}

/// Endpoint behind a section's "More" or "See all" button.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowseLink {
    pub browse_id: String,
    pub params: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Section {
    pub title: String,
    pub subtitle: Option<String>,
    pub items: Vec<Item>,
    pub more: Option<BrowseLink>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SearchFilter {
    Songs,
    Videos,
    Albums,
    Artists,
    CommunityPlaylists,
    Episodes,
    Podcasts,
    Profiles,
}

impl SearchFilter {
    pub(crate) fn params(self) -> &'static str {
        // Captured from the filter chips that YouTube Music itself sends.
        match self {
            SearchFilter::Songs => "EgWKAQIIAWoQEAkQBRADEAQQEBAKEBUQEQ%3D%3D",
            SearchFilter::Videos => "EgWKAQIQAWoQEAkQBRADEAQQEBAKEBUQEQ%3D%3D",
            SearchFilter::Albums => "EgWKAQIYAWoQEAkQBRADEAQQEBAKEBUQEQ%3D%3D",
            SearchFilter::Artists => "EgWKAQIgAWoQEAkQBRADEAQQEBAKEBUQEQ%3D%3D",
            SearchFilter::CommunityPlaylists => "EgeKAQQoAEABahAQCRAFEAMQBBAQEAoQFRAR",
            SearchFilter::Episodes => "EgWKAQJIAWoQEAkQBRADEAQQEBAKEBUQEQ%3D%3D",
            SearchFilter::Podcasts => "EgWKAQJQAWoQEAkQBRADEAQQEBAKEBUQEQ%3D%3D",
            SearchFilter::Profiles => "EgWKAQJYAWoQEAkQBRADEAQQEBAKEBUQEQ%3D%3D",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SearchResults {
    pub top_result: Option<Item>,
    pub items: Vec<Item>,
    pub continuation: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Suggestions {
    pub queries: Vec<String>,
    pub items: Vec<Item>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AlbumPage {
    pub id: String,
    pub title: String,
    pub kind: Option<String>,
    pub year: Option<String>,
    pub artists: Vec<ArtistRef>,
    pub description: Option<String>,
    /// "13 songs • 1 hour, 14 minutes"
    pub summary: Option<String>,
    pub thumbnails: Vec<Thumbnail>,
    /// Playlist id (`OLAK5uy_…`) that plays the whole album.
    pub audio_playlist_id: Option<String>,
    pub tracks: Vec<Track>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PlaylistPage {
    pub id: String,
    pub title: String,
    pub author: Option<String>,
    /// "Playlist • 2026"
    pub kind: Option<String>,
    /// "79K views • 50 tracks • 4 hours"
    pub summary: Option<String>,
    pub description: Option<String>,
    pub thumbnails: Vec<Thumbnail>,
    pub tracks: Vec<Track>,
    pub continuation: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ArtistPage {
    pub id: String,
    pub name: String,
    pub description: Option<String>,
    pub subscribers: Option<String>,
    pub monthly_audience: Option<String>,
    pub thumbnails: Vec<Thumbnail>,
    pub top_songs: Vec<Track>,
    pub top_songs_more: Option<BrowseLink>,
    pub sections: Vec<Section>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct HomePage {
    pub sections: Vec<Section>,
    pub continuation: Option<String>,
}

/// The "Up next" list returned when a song starts, plus links for its tabs.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Queue {
    pub playlist_id: Option<String>,
    pub tracks: Vec<Track>,
    /// Position of the requested song in `tracks`.
    pub current: Option<usize>,
    pub continuation: Option<String>,
    pub lyrics_id: Option<String>,
    pub related_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Lyrics {
    pub text: String,
    pub source: Option<String>,
}

/// The signed-in account, for showing its name and photo.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct AccountInfo {
    pub name: String,
    pub handle: Option<String>,
    pub thumbnails: Vec<Thumbnail>,
}
