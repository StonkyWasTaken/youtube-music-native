//! SponsorBlock: community-reported segments to skip in music videos.

use serde::Deserialize;
use std::time::Duration;

#[derive(Deserialize)]
struct Segment {
    segment: [f64; 2],
}

pub async fn segments(http: &reqwest::Client, video_id: &str, categories: &[String]) -> Vec<(f64, f64)> {
    let categories = serde_json::to_string(categories).unwrap_or_else(|_| "[\"music_offtopic\"]".into());
    let response = http
        .get("https://sponsor.ajay.app/api/skipSegments")
        .query(&[("videoID", video_id), ("categories", &categories)])
        .timeout(Duration::from_secs(8))
        .send()
        .await;
    // 404 means no segments for this video.
    let Ok(response) = response else { return Vec::new() };
    if !response.status().is_success() {
        return Vec::new();
    }
    let list: Vec<Segment> = response.json().await.unwrap_or_default();
    merge(list.into_iter().map(|s| (s.segment[0], s.segment[1])).collect())
}

/// Sorts and joins overlapping segments; drops tiny ones.
pub fn merge(mut segments: Vec<(f64, f64)>) -> Vec<(f64, f64)> {
    segments.retain(|(a, b)| b - a >= 1.0);
    segments.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut out: Vec<(f64, f64)> = Vec::new();
    for (start, end) in segments {
        match out.last_mut() {
            Some(last) if start <= last.1 + 0.5 => last.1 = last.1.max(end),
            _ => out.push((start, end)),
        }
    }
    out
}

/// Where to jump if `position` is inside a segment.
pub fn skip_to(segments: &[(f64, f64)], position: f64) -> Option<f64> {
    segments.iter().find(|(start, end)| position >= *start && position < end - 0.5).map(|(_, end)| *end)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn segments_merge_and_skip() {
        let merged = merge(vec![(30.0, 40.0), (0.0, 10.0), (39.0, 50.0), (60.0, 60.4)]);
        assert_eq!(merged, vec![(0.0, 10.0), (30.0, 50.0)]);
        assert_eq!(skip_to(&merged, 5.0), Some(10.0));
        assert_eq!(skip_to(&merged, 20.0), None);
        assert_eq!(skip_to(&merged, 49.8), None);
    }
}
