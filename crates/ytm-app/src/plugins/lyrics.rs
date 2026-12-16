//! Synced lyrics from LRCLIB (lrclib.net), with LRC parsing.

use serde::Deserialize;
use std::time::Duration;

#[derive(Clone, Debug, PartialEq)]
pub struct Line {
    pub time: f32,
    pub text: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Found {
    pub synced: Vec<Line>,
    pub plain: String,
}

#[derive(Deserialize)]
struct Record {
    #[serde(rename = "syncedLyrics")]
    synced: Option<String>,
    #[serde(rename = "plainLyrics")]
    plain: Option<String>,
    duration: Option<f64>,
    instrumental: Option<bool>,
}

/// Parses `[mm:ss.xx] text` lines; a line may carry several time tags.
pub fn parse_lrc(lrc: &str) -> Vec<Line> {
    let mut lines = Vec::new();
    for raw in lrc.lines() {
        let mut rest = raw.trim();
        let mut times = Vec::new();
        while let Some(stripped) = rest.strip_prefix('[') {
            let Some(end) = stripped.find(']') else { break };
            let tag = &stripped[..end];
            rest = &stripped[end + 1..];
            if let Some((m, s)) = tag.split_once(':') {
                if let (Ok(m), Ok(s)) = (m.trim().parse::<f32>(), s.trim().parse::<f32>()) {
                    times.push(m * 60.0 + s);
                }
            }
        }
        for time in times {
            lines.push(Line { time, text: rest.trim().to_owned() });
        }
    }
    lines.sort_by(|a, b| a.time.total_cmp(&b.time));
    lines
}

/// Index of the line being sung at `position` seconds.
pub fn current_line(lines: &[Line], position: f32) -> Option<usize> {
    // Show a line a moment early; people read ahead.
    let p = position + 0.25;
    lines.iter().rposition(|l| l.time <= p)
}

/// Strips extras that LRCLIB titles rarely have: "(Official Video)", "[Remastered]", "- Topic".
pub fn clean_title(title: &str) -> String {
    let mut out = String::new();
    let mut depth = 0;
    for c in title.chars() {
        match c {
            '(' | '[' => depth += 1,
            ')' | ']' if depth > 0 => depth -= 1,
            _ if depth == 0 => out.push(c),
            _ => {}
        }
    }
    let out = out.split(" - ").last().unwrap_or(&out).to_owned();
    let lower = out.to_lowercase();
    let cut = ["feat.", "ft."].iter().filter_map(|k| lower.find(k)).min().unwrap_or(out.len());
    out[..cut].trim().to_owned()
}

pub async fn search(http: &reqwest::Client, title: &str, artist: &str, album: &str, duration: Option<u32>) -> Option<Found> {
    let title = clean_title(title);
    let artist = artist.split(',').next().unwrap_or(artist).split(" & ").next().unwrap_or(artist).trim();
    let mut query: Vec<(&str, String)> = vec![("track_name", title.clone()), ("artist_name", artist.to_owned())];
    if !album.is_empty() {
        query.push(("album_name", album.to_owned()));
    }
    if let Some(d) = duration {
        query.push(("duration", d.to_string()));
    }
    let get = |url: &'static str, query: Vec<(&'static str, String)>| {
        http.get(url)
            .query(&query)
            .header("User-Agent", "YouTube Music Native (https://github.com/StonkyWasTaken/youtube-music-native)")
            .timeout(Duration::from_secs(10))
            .send()
    };
    // Exact match first, then a search that tolerates differences in the title.
    if let Ok(response) = get("https://lrclib.net/api/get", query.clone()).await {
        if response.status().is_success() {
            if let Ok(record) = response.json::<Record>().await {
                if let Some(found) = to_found(record) {
                    return Some(found);
                }
            }
        }
    }
    let response = get("https://lrclib.net/api/search", vec![("track_name", title), ("artist_name", artist.to_owned())]).await.ok()?;
    let records: Vec<Record> = response.json().await.ok()?;
    let mut records: Vec<Record> = records
        .into_iter()
        .filter(|r| match (duration, r.duration) {
            (Some(d), Some(rd)) => (d as f64 - rd).abs() < 8.0,
            _ => true,
        })
        .collect();
    records.sort_by_key(|r| r.synced.is_none());
    records.into_iter().find_map(to_found)
}

fn to_found(record: Record) -> Option<Found> {
    if record.instrumental == Some(true) {
        return Some(Found { synced: vec![Line { time: 0.0, text: "♪ Instrumental ♪".into() }], plain: String::new() });
    }
    let synced = record.synced.as_deref().map(parse_lrc).unwrap_or_default();
    let plain = record.plain.unwrap_or_default();
    if synced.is_empty() && plain.trim().is_empty() {
        None
    } else {
        Some(Found { synced, plain })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lrc_lines_are_parsed_and_sorted() {
        let lines = parse_lrc("[ar: x]\n[00:12.50] Hello\n[00:05.00][00:20.00] Chorus\n[01:02.3]\nnot a line");
        assert_eq!(lines.len(), 4);
        assert_eq!(lines[0], Line { time: 5.0, text: "Chorus".into() });
        assert_eq!(lines[1].text, "Hello");
        assert_eq!(lines[2].time, 20.0);
        assert!((lines[3].time - 62.3).abs() < 0.001);
        assert_eq!(current_line(&lines, 0.0), None);
        assert_eq!(current_line(&lines, 13.0), Some(1));
        assert_eq!(current_line(&lines, 100.0), Some(3));
    }

    #[test]
    fn titles_lose_decorations() {
        assert_eq!(clean_title("Never Gonna Give You Up (Official Music Video)"), "Never Gonna Give You Up");
        assert_eq!(clean_title("Rick Astley - Never Gonna Give You Up [4K Remaster]"), "Never Gonna Give You Up");
        assert_eq!(clean_title("Song feat. Someone"), "Song");
    }
}
