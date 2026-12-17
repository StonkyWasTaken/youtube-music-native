//! Parses responses recorded from the live API (signed out, en/US).

use serde_json::Value;
use ytm_core::{raw, Item, VideoKind};

fn load(name: &str) -> Value {
    let path = format!("{}/tests/fixtures/{name}.json", env!("CARGO_MANIFEST_DIR"));
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

#[test]
fn unfiltered_search_has_a_top_result_and_mixed_items() {
    let results = raw::search(&load("search_all"));
    match results.top_result.expect("top result") {
        Item::Artist(a) => {
            assert_eq!(a.name, "Daft Punk");
            assert_eq!(a.id, "UCRr1xG_2WIDs18a6cIiCxeA");
        }
        other => panic!("unexpected top result {other:?}"),
    }
    assert!(results.items.len() >= 10);
    // Songs listed with the artist card name no artist themselves; it is filled in.
    for item in &results.items {
        if let Item::Track(t) = item {
            assert!(!t.artists.is_empty(), "{} has no artist", t.title);
        }
    }
    let videos = results
        .items
        .iter()
        .filter(|i| matches!(i, Item::Track(t) if t.kind == Some(VideoKind::Video) || t.kind == Some(VideoKind::MusicVideo)))
        .count();
    let artists = results.items.iter().filter(|i| matches!(i, Item::Artist(_))).count();
    let playlists = results.items.iter().filter(|i| matches!(i, Item::Playlist(_))).count();
    assert!(videos >= 1 && artists >= 1 && playlists >= 1, "{videos} {artists} {playlists}");
    let digital_love = results
        .items
        .iter()
        .find_map(|i| match i {
            Item::Track(t) if t.title == "Digital Love" => Some(t),
            _ => None,
        })
        .unwrap();
    assert_eq!(digital_love.artist_names(), "Daft Punk");
    assert_eq!(digital_love.detail.as_deref(), Some("22M views"));
    assert!(!digital_love.thumbnails.is_empty());
}

#[test]
fn song_search_returns_playable_songs_with_artists_and_a_next_page() {
    let results = raw::search(&load("search_songs"));
    assert_eq!(results.items.len(), 20);
    assert!(results.continuation.is_some());
    let Item::Track(first) = &results.items[0] else { panic!("not a track") };
    assert_eq!(first.video_id, "4D7u5KF7SP8");
    assert!(first.title.starts_with("Get Lucky"));
    assert_eq!(first.kind, Some(VideoKind::Song));
    assert_eq!(first.artists[0].id.as_deref(), Some("UCRr1xG_2WIDs18a6cIiCxeA"));
    assert!(first.artists.len() >= 2);
    assert!(results.items.iter().all(|i| matches!(i, Item::Track(t) if t.video_id.len() == 11)));
}

#[test]
fn album_and_artist_filters() {
    let albums = raw::search(&load("search_albums"));
    let Item::Album(album) = &albums.items[0] else { panic!("not an album: {:?}", albums.items[0]) };
    assert!(album.id.starts_with("MPREb_"));
    assert_eq!(album.title, "Random Access Memories");
    assert!(album.year.is_some());
    let artists = raw::search(&load("search_artists"));
    assert!(artists.items.iter().all(|i| matches!(i, Item::Artist(_))));
    assert!(!artists.items.is_empty());
}

#[test]
fn suggestions_have_queries_and_entities() {
    let s = raw::suggestions(&load("suggestions"));
    assert!(s.queries.iter().any(|q| q == "daft punk get lucky"));
    assert!(s.items.iter().any(|i| matches!(i, Item::Artist(a) if a.name == "Daft Punk")));
    assert!(s.items.iter().any(|i| matches!(i, Item::Track(t) if t.title == "Harder, Better, Faster, Stronger" && t.album.as_ref().is_some_and(|a| a.name == "Discovery"))));
}

#[test]
fn album_page() {
    let album = raw::album("MPREb_K8qWMWVqXGi", &load("album")).unwrap();
    assert_eq!(album.title, "Random Access Memories");
    assert_eq!(album.kind.as_deref(), Some("Album"));
    assert_eq!(album.year.as_deref(), Some("2013"));
    assert_eq!(album.artists[0].name, "Daft Punk");
    assert_eq!(album.tracks.len(), 13);
    assert!(album.audio_playlist_id.as_deref().unwrap().starts_with("OLAK5uy_"));
    let first = &album.tracks[0];
    assert_eq!(first.title, "Give Life Back to Music");
    assert_eq!(first.duration, Some(276));
    assert_eq!(first.album.as_ref().unwrap().id.as_deref(), Some("MPREb_K8qWMWVqXGi"));
    assert!(album.tracks.iter().all(|t| t.duration.is_some() && !t.artists.is_empty()));
    assert!(album.summary.unwrap().contains("13 songs"));
}

#[test]
fn playlist_page() {
    let playlist = raw::playlist("VLPL5A-FXHBxgj3Gfluaje-MuhXC5iBsZF5w", &load("playlist")).unwrap();
    assert_eq!(playlist.title, "Daft Punk Greatest Hits");
    assert_eq!(playlist.tracks.len(), 50);
    assert!(playlist.summary.unwrap().contains("50 tracks"));
    assert!(playlist.tracks.iter().all(|t| t.set_video_id.is_some() && t.duration.is_some()));
    assert_eq!(playlist.tracks[0].artists[0].name, "Daft Punk");
}

#[test]
fn own_playlist_with_an_editable_header() {
    // Playlists you made wrap the header: { musicEditablePlaylistDetailHeaderRenderer: { header: {...}, editHeader: {...} } }.
    let mut response = load("playlist");
    let slot =
        response.pointer_mut("/contents/twoColumnBrowseResultsRenderer/tabs/0/tabRenderer/content/sectionListRenderer/contents/0").unwrap();
    let inner = slot.take();
    *slot = serde_json::json!({ "musicEditablePlaylistDetailHeaderRenderer": { "header": inner, "editHeader": { "musicPlaylistEditHeaderRenderer": {} } } });
    let playlist = raw::playlist("VLPL5A-FXHBxgj3Gfluaje-MuhXC5iBsZF5w", &response).unwrap();
    assert_eq!(playlist.title, "Daft Punk Greatest Hits");
    assert_eq!(playlist.tracks.len(), 50);
}

#[test]
fn artist_page() {
    let artist = raw::artist("UCRr1xG_2WIDs18a6cIiCxeA", &load("artist")).unwrap();
    assert_eq!(artist.name, "Daft Punk");
    assert_eq!(artist.top_songs.len(), 5);
    assert!(artist.top_songs_more.is_some());
    assert!(artist.monthly_audience.unwrap().contains("monthly"));
    let titles: Vec<_> = artist.sections.iter().map(|s| s.title.as_str()).collect();
    assert!(titles.contains(&"Albums") && titles.contains(&"Singles & EPs"), "{titles:?}");
    let albums = artist.sections.iter().find(|s| s.title == "Albums").unwrap();
    assert!(albums.items.iter().all(|i| matches!(i, Item::Album(a) if a.id.starts_with("MPREb_"))));
    assert!(albums.more.is_some());
}

#[test]
fn home_page_sections() {
    let home = raw::sections(&load("home")).unwrap();
    assert!(!home.sections.is_empty());
    assert!(home.sections.iter().all(|s| !s.items.is_empty() && !s.title.is_empty()));
}

#[test]
fn queue_is_a_radio_with_lyrics_and_related_tabs() {
    let queue = raw::queue(&load("next"), "4D7u5KF7SP8");
    assert_eq!(queue.tracks.len(), 15);
    assert_eq!(queue.current, Some(0));
    assert_eq!(queue.tracks[0].video_id, "4D7u5KF7SP8");
    assert_eq!(queue.tracks[0].duration, Some(370));
    assert_eq!(queue.tracks[0].artists[0].name, "Daft Punk");
    assert!(queue.continuation.is_some());
    assert_eq!(queue.lyrics_id.as_deref(), Some("MPLYt_K8qWMWVqXGi-8"));
    assert!(queue.related_id.unwrap().starts_with("MPTR"));
    assert_eq!(queue.playlist_id.as_deref(), Some("RDAMVM4D7u5KF7SP8"));
}

#[test]
fn missing_lyrics_are_none() {
    assert_eq!(raw::lyrics(&load("lyrics")), None);
}
