//! Browse pages: album, playlist, artist and home.

use super::items::any_item;
use super::{at, browse_link, continuation, runs, single, str_at, text, thumbnails};
use crate::error::{parse_error, Error, Result};
use crate::models::*;
use serde_json::Value;

fn tracks(items: &Value) -> Vec<Track> {
    items
        .as_array()
        .map(|list| list.iter().filter_map(any_item).filter_map(|i| if let Item::Track(t) = i { Some(t) } else { None }).collect())
        .unwrap_or_default()
}

fn items(list: &Value) -> Vec<Item> {
    list.as_array().map(|l| l.iter().filter_map(any_item).collect()).unwrap_or_default()
}

/// A shelf or carousel as a [`Section`]; `None` for decorative shelves.
pub(crate) fn section(wrapper: &Value) -> Option<Section> {
    let (key, s) = single(wrapper)?;
    let (title, subtitle, more, list) = match key {
        "musicCarouselShelfRenderer" => {
            let header = at(s, "/header/musicCarouselShelfBasicHeaderRenderer");
            let more = browse_link(at(header, "/moreContentButton/buttonRenderer/navigationEndpoint"))
                .or_else(|| browse_link(at(header, "/title/runs/0/navigationEndpoint")));
            (text(&header["title"]), text(&header["strapline"]), more, &s["contents"])
        }
        "musicShelfRenderer" => (text(&s["title"]), None, browse_link(at(s, "/bottomEndpoint")), &s["contents"]),
        "gridRenderer" => (text(at(s, "/header/gridHeaderRenderer/title")), None, None, &s["items"]),
        "musicPlaylistShelfRenderer" => (None, None, None, &s["contents"]),
        _ => return None,
    };
    let items = items(list);
    (!items.is_empty()).then(|| Section { title: title.unwrap_or_default(), subtitle, items, more })
}

fn header_of(response: &Value) -> &Value {
    let in_tab = at(response, "/contents/twoColumnBrowseResultsRenderer/tabs/0/tabRenderer/content/sectionListRenderer/contents/0");
    let header = if in_tab.is_null() { &response["header"] } else { in_tab };
    let header = single(header).map(|(_, v)| v).unwrap_or(&Value::Null);
    // Your own playlists wrap the usual header in an editable one.
    match header.get("header").and_then(|h| single(h)) {
        Some((_, inner)) if header.get("title").is_none() => inner,
        _ => header,
    }
}

fn secondary_shelf(response: &Value) -> &Value {
    at(response, "/contents/twoColumnBrowseResultsRenderer/secondaryContents/sectionListRenderer/contents/0")
}

fn ensure_content(response: &Value) -> Result<()> {
    if response.get("contents").is_none() {
        return Err(Error::NotFound);
    }
    Ok(())
}

fn label_and_year(subtitle: &Value) -> (Option<String>, Option<String>) {
    let parts: Vec<String> = text(subtitle).unwrap_or_default().split(" • ").map(|s| s.trim().to_owned()).collect();
    let year = parts.iter().find(|p| p.len() == 4 && p.bytes().all(|b| b.is_ascii_digit())).cloned();
    let label = parts.first().filter(|p| Some(*p) != year.as_ref() && !p.is_empty()).cloned();
    (label, year)
}

pub(crate) fn album(id: &str, response: &Value) -> Result<AlbumPage> {
    ensure_content(response)?;
    let header = header_of(response);
    let title = text(&header["title"]).ok_or_else(|| parse_error("album title"))?;
    let (kind, year) = label_and_year(&header["subtitle"]);
    let artists = runs(&header["straplineTextOne"])
        .iter()
        .filter_map(|r| {
            let name = r["text"].as_str()?.trim();
            (!name.is_empty() && name != "&" && name != ",")
                .then(|| ArtistRef { name: name.to_owned(), id: str_at(r, "/navigationEndpoint/browseEndpoint/browseId") })
        })
        .filter(|a| a.id.is_some() || !a.name.contains(" • "))
        .collect::<Vec<_>>();
    let shelf = single(secondary_shelf(response)).map(|(_, v)| v).unwrap_or(&Value::Null);
    let mut list = tracks(&shelf["contents"]);
    let album_ref = AlbumRef { name: title.clone(), id: Some(id.to_owned()) };
    let audio_playlist_id = shelf["contents"].as_array().and_then(|items| {
        items.iter().find_map(|i| str_at(i, "/musicResponsiveListItemRenderer/flexColumns/0/musicResponsiveListItemFlexColumnRenderer/text/runs/0/navigationEndpoint/watchEndpoint/playlistId"))
    });
    let thumbs = thumbnails(&header["thumbnail"]);
    for track in &mut list {
        track.album.get_or_insert_with(|| album_ref.clone());
        if track.artists.is_empty() {
            track.artists = artists.clone();
        }
        if track.thumbnails.is_empty() {
            track.thumbnails = thumbs.clone();
        }
    }
    Ok(AlbumPage {
        id: id.to_owned(),
        title,
        kind,
        year,
        artists,
        description: text(at(&header["description"], "/musicDescriptionShelfRenderer/description")),
        summary: text(&header["secondSubtitle"]),
        thumbnails: thumbs,
        audio_playlist_id,
        tracks: list,
    })
}

pub(crate) fn playlist(id: &str, response: &Value) -> Result<PlaylistPage> {
    ensure_content(response)?;
    let header = header_of(response);
    let title = text(&header["title"]).ok_or_else(|| parse_error("playlist title"))?;
    let shelf = single(secondary_shelf(response)).map(|(_, v)| v).unwrap_or(&Value::Null);
    Ok(PlaylistPage {
        id: id.to_owned(),
        title,
        author: text(&header["straplineTextOne"]).or_else(|| str_at(header, "/facepile/avatarStackViewModel/text/content")),
        kind: text(&header["subtitle"]),
        summary: text(&header["secondSubtitle"]),
        description: text(at(&header["description"], "/musicDescriptionShelfRenderer/description")),
        thumbnails: thumbnails(&header["thumbnail"]),
        tracks: tracks(&shelf["contents"]),
        continuation: continuation(shelf),
    })
}

/// Items appended by a playlist (or queue) continuation request.
pub(crate) fn continuation_tracks(response: &Value) -> (Vec<Track>, Option<String>) {
    let appended = at(response, "/onResponseReceivedActions/0/appendContinuationItemsAction/continuationItems");
    if appended.is_array() {
        let holder = serde_json::json!({ "contents": appended });
        return (tracks(appended), continuation(&holder));
    }
    let legacy = response["continuationContents"].as_object().and_then(|o| o.values().next()).unwrap_or(&Value::Null);
    (tracks(&legacy["contents"]), continuation(legacy))
}

pub(crate) fn artist(id: &str, response: &Value) -> Result<ArtistPage> {
    ensure_content(response)?;
    let header = header_of(response);
    let name = text(&header["title"]).ok_or_else(|| parse_error("artist name"))?;
    let shelves = at(response, "/contents/singleColumnBrowseResultsRenderer/tabs/0/tabRenderer/content/sectionListRenderer/contents");
    let mut top_songs = Vec::new();
    let mut top_songs_more = None;
    let mut sections = Vec::new();
    for shelf in shelves.as_array().into_iter().flatten() {
        if let Some(s) = shelf.get("musicShelfRenderer") {
            if top_songs.is_empty() {
                top_songs = tracks(&s["contents"]);
                top_songs_more = browse_link(at(s, "/bottomEndpoint")).or_else(|| browse_link(at(s, "/title/runs/0/navigationEndpoint")));
                continue;
            }
        }
        if let Some(section) = section(shelf) {
            sections.push(section);
        }
    }
    let subscribers = text(at(header, "/subscriptionButton/subscribeButtonRenderer/subscriberCountText"));
    Ok(ArtistPage {
        id: id.to_owned(),
        name,
        description: text(&header["description"]),
        subscribers,
        monthly_audience: text(&header["monthlyListenerCount"]),
        thumbnails: thumbnails(&header["thumbnail"]),
        top_songs,
        top_songs_more,
        sections,
    })
}

/// Home, explore, mood pages and "More" pages share this shape.
pub(crate) fn sections_page(response: &Value) -> Result<HomePage> {
    let list = at(response, "/contents/singleColumnBrowseResultsRenderer/tabs/0/tabRenderer/content/sectionListRenderer");
    let list = if list.is_null() { response["continuationContents"]["sectionListContinuation"].clone() } else { list.clone() };
    if list.is_null() {
        return Err(Error::NotFound);
    }
    Ok(HomePage {
        sections: list["contents"].as_array().into_iter().flatten().filter_map(section).collect(),
        continuation: continuation(&list),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subtitle_label_and_year() {
        let v = serde_json::json!({"runs": [{"text": "Album"}, {"text": " • "}, {"text": "2013"}]});
        assert_eq!(label_and_year(&v), (Some("Album".into()), Some("2013".into())));
        let v = serde_json::json!({"runs": [{"text": "2013"}]});
        assert_eq!(label_and_year(&v), (None, Some("2013".into())));
    }
}
