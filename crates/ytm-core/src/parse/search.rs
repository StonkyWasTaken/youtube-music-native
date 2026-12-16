use super::items::{any_item, responsive_item};
use super::{at, browse_endpoint, continuation, single, text, thumbnails};
use crate::models::*;
use serde_json::Value;

/// The "Top result" card at the start of an unfiltered search.
fn top_card(card: &Value) -> Option<Item> {
    let title_run = at(card, "/title/runs/0");
    let title = text(&card["title"])?;
    let subtitle = text(&card["subtitle"]);
    let thumbs = thumbnails(&card["thumbnail"]);
    let endpoint = &title_run["navigationEndpoint"];
    if let Some(video_id) = endpoint.pointer("/watchEndpoint/videoId").and_then(Value::as_str) {
        // Reuse the row parser for the subtitle ("Song • Artist • Album • 3:21").
        let row = serde_json::json!({
            "flexColumns": [
                {"musicResponsiveListItemFlexColumnRenderer": {"text": {"runs": [title_run]}}},
                {"musicResponsiveListItemFlexColumnRenderer": {"text": card["subtitle"]}}
            ],
            "playlistItemData": {"videoId": video_id},
            "thumbnail": card["thumbnail"],
        });
        return responsive_item(&row);
    }
    let browse = browse_endpoint(endpoint)?;
    let row = serde_json::json!({
        "flexColumns": [
            {"musicResponsiveListItemFlexColumnRenderer": {"text": {"runs": [{"text": title}]}}},
            {"musicResponsiveListItemFlexColumnRenderer": {"text": card["subtitle"]}}
        ],
        "navigationEndpoint": endpoint,
        "thumbnail": card["thumbnail"],
    });
    responsive_item(&row).or(Some(Item::Other(PageLink {
        id: browse.id,
        page_type: browse.page_type,
        title: text(&card["title"]).unwrap_or_default(),
        subtitle,
        thumbnails: thumbs,
        params: browse.params,
    })))
}

pub(crate) fn results(response: &Value) -> SearchResults {
    let list = at(response, "/contents/tabbedSearchResultsRenderer/tabs/0/tabRenderer/content/sectionListRenderer/contents");
    let mut out = SearchResults::default();
    for section in list.as_array().into_iter().flatten() {
        let Some((key, s)) = single(section) else { continue };
        match key {
            "musicCardShelfRenderer" => {
                out.top_result = top_card(s);
                // Songs under an artist card leave the artist out ("Song • 3:47").
                let owner = match &out.top_result {
                    Some(Item::Artist(a)) => Some(ArtistRef { name: a.name.clone(), id: Some(a.id.clone()) }),
                    _ => None,
                };
                out.items.extend(s["contents"].as_array().into_iter().flatten().filter_map(any_item).map(|mut item| {
                    if let (Item::Track(track), Some(owner)) = (&mut item, &owner) {
                        if track.artists.is_empty() {
                            track.artists.push(owner.clone());
                        }
                    }
                    item
                }));
            }
            "musicShelfRenderer" | "itemSectionRenderer" => {
                out.items.extend(s["contents"].as_array().into_iter().flatten().filter_map(any_item));
                if out.continuation.is_none() {
                    out.continuation = continuation(s);
                }
            }
            _ => {}
        }
    }
    out
}

pub(crate) fn continuation_results(response: &Value) -> SearchResults {
    let shelf = &response["continuationContents"]["musicShelfContinuation"];
    let appended = at(response, "/onResponseReceivedCommands/0/appendContinuationItemsAction/continuationItems");
    let (list, holder) = if shelf.is_null() {
        (appended.clone(), serde_json::json!({"contents": appended}))
    } else {
        (shelf["contents"].clone(), shelf.clone())
    };
    SearchResults {
        top_result: None,
        items: list.as_array().into_iter().flatten().filter_map(any_item).collect(),
        continuation: continuation(&holder),
    }
}

pub(crate) fn suggestions(response: &Value) -> Suggestions {
    let mut out = Suggestions::default();
    for section in response["contents"].as_array().into_iter().flatten() {
        for entry in at(section, "/searchSuggestionsSectionRenderer/contents").as_array().into_iter().flatten() {
            if let Some(query) = text(at(entry, "/searchSuggestionRenderer/suggestion")) {
                out.queries.push(query);
            } else if let Some(item) = any_item(entry) {
                out.items.push(item);
            }
        }
    }
    out
}
