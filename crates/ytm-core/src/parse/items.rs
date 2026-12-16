//! List items: `musicResponsiveListItemRenderer` (rows), `musicTwoRowItemRenderer`
//! (carousel cards) and `playlistPanelVideoRenderer` (queue entries).

use super::{at, browse_endpoint, parse_duration, runs, single, str_at, text, thumbnails, Browse};
use crate::models::*;
use serde_json::Value;

const TYPE_LABELS: &[&str] =
    &["Song", "Video", "Episode", "Album", "Single", "EP", "Playlist", "Artist", "Podcast", "Profile", "Station", "Audiobook"];

fn is_separator(run: &Value) -> bool {
    matches!(run["text"].as_str().map(str::trim), Some("•"))
}

/// Splits runs on " • " separators.
fn segments(all: &[Value]) -> Vec<Vec<&Value>> {
    let mut out = vec![Vec::new()];
    for run in all {
        if is_separator(run) {
            out.push(Vec::new());
        } else {
            out.last_mut().unwrap().push(run);
        }
    }
    out.retain(|segment| segment.iter().any(|r| !r["text"].as_str().unwrap_or("").trim().is_empty()));
    out
}

fn segment_text(segment: &[&Value]) -> String {
    segment.iter().filter_map(|r| r["text"].as_str()).collect::<String>().trim().to_owned()
}

fn run_browse(run: &Value) -> Option<Browse> {
    browse_endpoint(&run["navigationEndpoint"])
}

fn is_count(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    ["views", "plays", "monthly", "subscribers", "likes", "listeners", "songs", "tracks", "episodes", "audience"]
        .iter()
        .any(|w| lower.contains(w))
}

fn is_year(text: &str) -> bool {
    text.len() == 4 && text.bytes().all(|b| b.is_ascii_digit())
}

/// What the descriptive runs ("Song • Artist • Album • 3:21") say about an item.
#[derive(Default)]
struct Described {
    label: Option<String>,
    artists: Vec<ArtistRef>,
    album: Option<AlbumRef>,
    duration: Option<u32>,
    year: Option<String>,
    detail: Option<String>,
    author: Option<String>,
}

fn describe(all: &[Value]) -> Described {
    let mut d = Described::default();
    let mut plain = Vec::new();
    for (index, segment) in segments(all).into_iter().enumerate() {
        let joined = segment_text(&segment);
        if index == 0 && TYPE_LABELS.contains(&joined.as_str()) {
            d.label = Some(joined);
            continue;
        }
        let mut linked = false;
        for run in &segment {
            if let Some(browse) = run_browse(run) {
                let name = run["text"].as_str().unwrap_or("").trim().to_owned();
                match browse.page_type.as_str() {
                    "MUSIC_PAGE_TYPE_ARTIST" | "MUSIC_PAGE_TYPE_USER_CHANNEL" | "MUSIC_PAGE_TYPE_LIBRARY_ARTIST" => {
                        d.artists.push(ArtistRef { name, id: Some(browse.id) });
                        linked = true;
                    }
                    "MUSIC_PAGE_TYPE_ALBUM" | "MUSIC_PAGE_TYPE_AUDIOBOOK" => {
                        d.album = Some(AlbumRef { name, id: Some(browse.id) });
                        linked = true;
                    }
                    _ => {}
                }
            }
        }
        if linked {
            continue;
        }
        if let Some(seconds) = parse_duration(&joined) {
            d.duration = Some(seconds);
        } else if is_year(&joined) {
            d.year = Some(joined);
        } else if is_count(&joined) {
            d.detail.get_or_insert(joined);
        } else {
            plain.push(joined);
        }
    }
    // Unlinked artists ("Daft Punk, Pharrell Williams & Nile Rodgers").
    if d.artists.is_empty() {
        if let Some(first) = plain.first() {
            d.author = Some(first.clone());
            d.artists = first
                .split(", ")
                .flat_map(|part| part.split(" & "))
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|name| ArtistRef { name: name.to_owned(), id: None })
                .collect();
        }
    } else {
        d.author = Some(d.artists.iter().map(|a| a.name.clone()).collect::<Vec<_>>().join(", "));
    }
    d
}

fn music_video_kind(value: &Value) -> Option<VideoKind> {
    let found = str_at(value, "/watchEndpoint/watchEndpointMusicSupportedConfigs/watchEndpointMusicConfig/musicVideoType")?;
    VideoKind::from_music_video_type(&found)
}

fn page_item(browse: Browse, title: String, d: &Described, subtitle: Option<String>, thumbs: Vec<Thumbnail>) -> Item {
    match browse.page_type.as_str() {
        "MUSIC_PAGE_TYPE_ALBUM" | "MUSIC_PAGE_TYPE_AUDIOBOOK" => Item::Album(AlbumItem {
            id: browse.id,
            title,
            artists: d.artists.clone(),
            kind: d.label.clone(),
            year: d.year.clone(),
            thumbnails: thumbs,
        }),
        "MUSIC_PAGE_TYPE_ARTIST" | "MUSIC_PAGE_TYPE_LIBRARY_ARTIST" => {
            Item::Artist(ArtistItem { id: browse.id, name: title, detail: d.detail.clone().or(subtitle), thumbnails: thumbs })
        }
        "MUSIC_PAGE_TYPE_PLAYLIST" => {
            Item::Playlist(PlaylistItem { id: browse.id, title, author: d.author.clone(), detail: d.detail.clone(), thumbnails: thumbs })
        }
        _ => {
            Item::Other(PageLink { id: browse.id, page_type: browse.page_type, title, subtitle, thumbnails: thumbs, params: browse.params })
        }
    }
}

fn opens_page(browse: &Browse) -> bool {
    !browse.page_type.is_empty() && browse.page_type != "MUSIC_PAGE_TYPE_NON_MUSIC_AUDIO_TRACK_PAGE"
}

/// A row in search results, album and playlist track lists, artist top songs…
pub(crate) fn responsive_item(r: &Value) -> Option<Item> {
    let columns: Vec<&Value> =
        r["flexColumns"].as_array()?.iter().map(|c| &c["musicResponsiveListItemFlexColumnRenderer"]["text"]).collect();
    let title_runs = runs(columns.first()?);
    let title = text(columns.first()?)?;
    let thumbs = thumbnails(&r["thumbnail"]);
    let rest: Vec<Value> = columns[1..]
        .iter()
        .enumerate()
        .flat_map(|(i, c)| {
            // Treat each column as its own " • " segment.
            let mut v: Vec<Value> = if i > 0 { vec![serde_json::json!({"text": " • "})] } else { Vec::new() };
            v.extend(runs(c).iter().cloned());
            v
        })
        .collect();
    let d = describe(&rest);
    let subtitle = text(&serde_json::json!({ "runs": rest })).filter(|s| !s.is_empty());

    if let Some(browse) = browse_endpoint(&r["navigationEndpoint"]).filter(opens_page) {
        return Some(page_item(browse, title, &d, subtitle, thumbs));
    }
    let play = &at(r, "/overlay/musicItemThumbnailOverlayRenderer/content/musicPlayButtonRenderer/playNavigationEndpoint");
    let title_endpoint = title_runs.first().map(|run| &run["navigationEndpoint"]).unwrap_or(&Value::Null);
    let video_id = str_at(r, "/playlistItemData/videoId")
        .or_else(|| str_at(title_endpoint, "/watchEndpoint/videoId"))
        .or_else(|| str_at(play, "/watchEndpoint/videoId"))?;
    let duration = r["fixedColumns"]
        .as_array()
        .and_then(|c| c.first())
        .and_then(|c| text(&c["musicResponsiveListItemFixedColumnRenderer"]["text"]))
        .and_then(|t| parse_duration(&t))
        .or(d.duration);
    let kind = music_video_kind(title_endpoint).or_else(|| music_video_kind(play)).or(match d.label.as_deref() {
        Some("Song") => Some(VideoKind::Song),
        Some("Video") => Some(VideoKind::Video),
        Some("Episode") => Some(VideoKind::Episode),
        _ => None,
    });
    Some(Item::Track(Track {
        video_id,
        title,
        artists: d.artists,
        album: d.album,
        duration,
        thumbnails: thumbs,
        kind,
        set_video_id: str_at(r, "/playlistItemData/playlistSetVideoId"),
        playable: r["musicItemRendererDisplayPolicy"].as_str() != Some("MUSIC_ITEM_RENDERER_DISPLAY_POLICY_GREY_OUT"),
        detail: d.detail,
    }))
}

/// A carousel card on the home, artist and explore pages.
pub(crate) fn two_row_item(r: &Value) -> Option<Item> {
    let title = text(&r["title"])?;
    let subtitle_runs = runs(&r["subtitle"]);
    let d = describe(subtitle_runs);
    let subtitle = text(&r["subtitle"]);
    let thumbs = thumbnails(&r["thumbnailRenderer"]);
    let endpoint = &r["navigationEndpoint"];
    if let Some(browse) = browse_endpoint(endpoint) {
        return Some(page_item(browse, title, &d, subtitle, thumbs));
    }
    let video_id = str_at(endpoint, "/watchEndpoint/videoId")?;
    Some(Item::Track(Track {
        video_id,
        title,
        artists: d.artists,
        album: d.album,
        duration: d.duration,
        thumbnails: thumbs,
        kind: music_video_kind(endpoint),
        set_video_id: None,
        playable: true,
        detail: d.detail,
    }))
}

/// An entry in the "Up next" queue.
pub(crate) fn panel_video(r: &Value) -> Option<Track> {
    let video_id = r["videoId"].as_str()?.to_owned();
    // Byline: "Artist • Album • Year" (with links) or "Artist - Topic • 362M views".
    let d = describe(runs(&r["longBylineText"]));
    let mut artists = d.artists;
    for artist in &mut artists {
        if let Some(name) = artist.name.strip_suffix(" - Topic") {
            artist.name = name.to_owned();
        }
    }
    Some(Track {
        video_id,
        title: text(&r["title"])?,
        artists,
        album: d.album,
        duration: text(&r["lengthText"]).and_then(|t| parse_duration(&t)),
        thumbnails: thumbnails(&r["thumbnail"]),
        kind: music_video_kind(&r["navigationEndpoint"]),
        set_video_id: str_at(r, "/playlistSetVideoId"),
        playable: true,
        detail: d.detail,
    })
}

/// Any item wrapper found inside shelves.
pub(crate) fn any_item(wrapper: &Value) -> Option<Item> {
    let (key, r) = single(wrapper)?;
    match key {
        "musicResponsiveListItemRenderer" => responsive_item(r),
        "musicTwoRowItemRenderer" => two_row_item(r),
        "playlistPanelVideoRenderer" => panel_video(r).map(Item::Track),
        "playlistPanelVideoWrapperRenderer" => any_item(at(r, "/primaryRenderer")),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn describes_song_subtitles() {
        let runs = json!([
            {"text": "Song"}, {"text": " • "},
            {"text": "Daft Punk", "navigationEndpoint": {"browseEndpoint": {"browseId": "UC1", "browseEndpointContextSupportedConfigs": {"browseEndpointContextMusicConfig": {"pageType": "MUSIC_PAGE_TYPE_ARTIST"}}}}},
            {"text": " • "},
            {"text": "Discovery", "navigationEndpoint": {"browseEndpoint": {"browseId": "MPREb_1", "browseEndpointContextSupportedConfigs": {"browseEndpointContextMusicConfig": {"pageType": "MUSIC_PAGE_TYPE_ALBUM"}}}}},
            {"text": " • "}, {"text": "3:44"}, {"text": " • "}, {"text": "404M plays"}
        ]);
        let d = describe(runs.as_array().unwrap());
        assert_eq!(d.label.as_deref(), Some("Song"));
        assert_eq!(d.artists, vec![ArtistRef { name: "Daft Punk".into(), id: Some("UC1".into()) }]);
        assert_eq!(d.album.unwrap().id.as_deref(), Some("MPREb_1"));
        assert_eq!(d.duration, Some(224));
        assert_eq!(d.detail.as_deref(), Some("404M plays"));
    }

    #[test]
    fn splits_unlinked_artist_names() {
        let runs = json!([{"text": "Song"}, {"text": " • "}, {"text": "Daft Punk, Pharrell Williams & Nile Rodgers"}, {"text": " • "}, {"text": "1.9B plays"}]);
        let names: Vec<_> = describe(runs.as_array().unwrap()).artists.into_iter().map(|a| a.name).collect();
        assert_eq!(names, ["Daft Punk", "Pharrell Williams", "Nile Rodgers"]);
    }
}
