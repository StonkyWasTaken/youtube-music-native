//! The `next` endpoint (queue / radio) and lyrics.

use super::items::any_item;
use super::{at, continuation, str_at, text};
use crate::models::*;
use serde_json::Value;

fn queue_tracks(list: &Value) -> Vec<Track> {
    list.as_array().into_iter().flatten().filter_map(any_item).filter_map(|i| if let Item::Track(t) = i { Some(t) } else { None }).collect()
}

pub(crate) fn queue(response: &Value, video_id: &str) -> Queue {
    let tabs = at(response, "/contents/singleColumnMusicWatchNextResultsRenderer/tabbedRenderer/watchNextTabbedResultsRenderer/tabs");
    let panel = at(tabs, "/0/tabRenderer/content/musicQueueRenderer/content/playlistPanelRenderer");
    let tracks = queue_tracks(&panel["contents"]);
    let selected = panel["contents"].as_array().and_then(|items| {
        items
            .iter()
            .filter(|i| i.get("playlistPanelVideoRenderer").is_some() || i.get("playlistPanelVideoWrapperRenderer").is_some())
            .position(|i| i.pointer("/playlistPanelVideoRenderer/selected").and_then(Value::as_bool) == Some(true))
    });
    let current = selected.or_else(|| tracks.iter().position(|t| t.video_id == video_id));
    let tab_id = |prefix: &str| {
        tabs.as_array()?.iter().find_map(|t| str_at(t, "/tabRenderer/endpoint/browseEndpoint/browseId").filter(|id| id.starts_with(prefix)))
    };
    Queue {
        playlist_id: str_at(panel, "/playlistId"),
        tracks,
        current,
        continuation: continuation(panel),
        lyrics_id: tab_id("MPLY"),
        related_id: tab_id("MPTR"),
    }
}

pub(crate) fn queue_continuation(response: &Value) -> (Vec<Track>, Option<String>) {
    let panel = &response["continuationContents"]["playlistPanelContinuation"];
    (queue_tracks(&panel["contents"]), continuation(panel))
}

pub(crate) fn lyrics(response: &Value) -> Option<Lyrics> {
    let shelf = at(response, "/contents/sectionListRenderer/contents/0/musicDescriptionShelfRenderer");
    let body = text(&shelf["description"])?;
    Some(Lyrics { text: body, source: text(&shelf["footer"]) })
}
