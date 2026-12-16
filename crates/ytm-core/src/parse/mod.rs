//! Turns InnerTube JSON into [`crate::models`]. The layout changes often, so
//! every reader is lenient: a missing field yields `None` or skips the item
//! instead of failing the whole page.

pub(crate) mod items;
pub(crate) mod pages;
pub(crate) mod search;
pub(crate) mod watch;

use crate::models::{BrowseLink, Thumbnail};
use serde_json::Value;

/// `at(v, "/a/0/b")` is `v.pointer`, returning `Value::Null` when absent.
pub(crate) fn at<'a>(value: &'a Value, path: &str) -> &'a Value {
    static NULL: Value = Value::Null;
    value.pointer(path).unwrap_or(&NULL)
}

pub(crate) fn str_at(value: &Value, path: &str) -> Option<String> {
    at(value, path).as_str().filter(|s| !s.is_empty()).map(str::to_owned)
}

/// The only key of a `{ "somethingRenderer": {...} }` wrapper.
pub(crate) fn single(value: &Value) -> Option<(&str, &Value)> {
    value.as_object()?.iter().next().map(|(k, v)| (k.as_str(), v))
}

pub(crate) fn runs(text: &Value) -> &[Value] {
    text.get("runs").and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[])
}

/// Joins `runs` (or reads `simpleText`).
pub(crate) fn text(value: &Value) -> Option<String> {
    let joined: String = runs(value).iter().filter_map(|r| r["text"].as_str()).collect();
    let joined = if joined.is_empty() { value["simpleText"].as_str().unwrap_or("").to_owned() } else { joined };
    let joined = joined.trim().to_owned();
    (!joined.is_empty()).then_some(joined)
}

pub(crate) fn thumbnails(value: &Value) -> Vec<Thumbnail> {
    let list = [
        "/musicThumbnailRenderer/thumbnail/thumbnails",
        "/croppedSquareThumbnailRenderer/thumbnail/thumbnails",
        "/thumbnail/thumbnails",
        "/thumbnails",
    ]
    .iter()
    .find_map(|p| value.pointer(p).and_then(Value::as_array));
    list.map(|items| {
        items
            .iter()
            .filter_map(|t| {
                Some(Thumbnail {
                    url: t["url"].as_str()?.to_owned(),
                    width: t["width"].as_u64().unwrap_or(0) as u32,
                    height: t["height"].as_u64().unwrap_or(0) as u32,
                })
            })
            .collect()
    })
    .unwrap_or_default()
}

/// "4:36" or "1:02:03" to seconds.
pub(crate) fn parse_duration(value: &str) -> Option<u32> {
    let value = value.trim();
    if value.is_empty() || !value.contains(':') {
        return None;
    }
    let parts: Vec<&str> = value.split(':').collect();
    if parts.len() > 3 {
        return None;
    }
    let mut total = 0u32;
    for (i, part) in parts.into_iter().enumerate() {
        let valid_len = if i == 0 { (1..=3).contains(&part.len()) } else { part.len() == 2 };
        if !valid_len || !part.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        total = total.checked_mul(60)?.checked_add(part.parse().ok()?)?;
    }
    Some(total)
}

pub(crate) struct Browse {
    pub id: String,
    pub page_type: String,
    pub params: Option<String>,
}

pub(crate) fn browse_endpoint(endpoint: &Value) -> Option<Browse> {
    let browse = endpoint.get("browseEndpoint")?;
    Some(Browse {
        id: browse["browseId"].as_str()?.to_owned(),
        page_type: str_at(browse, "/browseEndpointContextSupportedConfigs/browseEndpointContextMusicConfig/pageType").unwrap_or_default(),
        params: str_at(browse, "/params"),
    })
}

pub(crate) fn browse_link(endpoint: &Value) -> Option<BrowseLink> {
    browse_endpoint(endpoint).map(|b| BrowseLink { browse_id: b.id, params: b.params })
}

/// Continuation token in either the legacy or the current shape.
pub(crate) fn continuation(shelf: &Value) -> Option<String> {
    str_at(shelf, "/continuations/0/nextContinuationData/continuation")
        .or_else(|| str_at(shelf, "/continuations/0/nextRadioContinuationData/continuation"))
        .or_else(|| {
            shelf["contents"]
                .as_array()?
                .iter()
                .rev()
                .find_map(|item| str_at(item, "/continuationItemRenderer/continuationEndpoint/continuationCommand/token"))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations() {
        assert_eq!(parse_duration("4:36"), Some(276));
        assert_eq!(parse_duration("1:02:03"), Some(3723));
        assert_eq!(parse_duration("0:05"), Some(5));
        for bad in ["", "4", "a:bc", "1::2", "22M views", "1:2:3:x"] {
            assert_eq!(parse_duration(bad), None, "{bad}");
        }
    }

    #[test]
    fn text_reads_runs_and_simple_text() {
        let v: Value = serde_json::json!({"runs": [{"text": "A"}, {"text": " • "}, {"text": "B"}]});
        assert_eq!(text(&v).as_deref(), Some("A • B"));
        assert_eq!(text(&serde_json::json!({"simpleText": " x "})).as_deref(), Some("x"));
        assert_eq!(text(&Value::Null), None);
    }
}
