//! A small HTTP control API on 127.0.0.1:26538, compatible in spirit with
//! the original app's api-server plugin:
//!
//! GET  /api/v1/song                      current song as JSON
//! POST /api/v1/play | pause | toggle-play | next | previous
//! POST /api/v1/seek-to   {"seconds": 42}
//! POST /api/v1/volume    {"volume": 50}   (0–100)

use serde_json::{json, Value};
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

pub const PORT: u16 = 26538;

pub enum Request {
    Song,
    Play,
    Pause,
    Toggle,
    Next,
    Previous,
    SeekTo(f64),
    Volume(f32),
}

pub type Handler = Arc<dyn Fn(Request) -> Value + Send + Sync>;

/// Serves until the returned handle is aborted.
pub fn start(handler: Handler) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let Ok(listener) = TcpListener::bind(("127.0.0.1", PORT)).await else { return };
        loop {
            let Ok((mut stream, _)) = listener.accept().await else { continue };
            let handler = handler.clone();
            tokio::spawn(async move {
                let mut buf = vec![0u8; 8192];
                let mut len = 0;
                // Read until the end of headers plus the declared body.
                loop {
                    let Ok(n) = stream.read(&mut buf[len..]).await else { return };
                    if n == 0 {
                        break;
                    }
                    len += n;
                    if let Some(end) = find(&buf[..len], b"\r\n\r\n") {
                        let head = String::from_utf8_lossy(&buf[..end]).to_lowercase();
                        let body_len = head
                            .lines()
                            .find_map(|l| l.strip_prefix("content-length:"))
                            .and_then(|v| v.trim().parse::<usize>().ok())
                            .unwrap_or(0);
                        if len >= end + 4 + body_len || len == buf.len() {
                            break;
                        }
                    }
                    if len == buf.len() {
                        break;
                    }
                }
                let text = String::from_utf8_lossy(&buf[..len]).to_string();
                let (status, body) = respond(&text, &handler);
                let body = body.to_string();
                let response = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(response.as_bytes()).await;
            });
        }
    })
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn respond(request: &str, handler: &Handler) -> (&'static str, Value) {
    let mut first = request.lines().next().unwrap_or("").split_whitespace();
    let method = first.next().unwrap_or("");
    let path = first.next().unwrap_or("").split('?').next().unwrap_or("");
    let body: Value = request.split_once("\r\n\r\n").and_then(|(_, b)| serde_json::from_str(b).ok()).unwrap_or(Value::Null);
    let request = match (method, path) {
        ("GET", "/api/v1/song") | ("GET", "/api/v1/song-info") => Request::Song,
        ("POST", "/api/v1/play") => Request::Play,
        ("POST", "/api/v1/pause") => Request::Pause,
        ("POST", "/api/v1/toggle-play") => Request::Toggle,
        ("POST", "/api/v1/next") => Request::Next,
        ("POST", "/api/v1/previous") => Request::Previous,
        ("POST", "/api/v1/seek-to") => match body.get("seconds").and_then(Value::as_f64) {
            Some(s) => Request::SeekTo(s),
            None => return ("400 Bad Request", json!({ "error": "seconds missing" })),
        },
        ("POST", "/api/v1/volume") => match body.get("volume").and_then(Value::as_f64) {
            Some(v) => Request::Volume((v / 100.0).clamp(0.0, 1.0) as f32),
            None => return ("400 Bad Request", json!({ "error": "volume missing" })),
        },
        _ => return ("404 Not Found", json!({ "error": "unknown endpoint" })),
    };
    ("200 OK", handler(request))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn routes_requests() {
        let handler: Handler = Arc::new(|r| match r {
            Request::Song => json!({ "title": "x" }),
            Request::SeekTo(s) => json!({ "seek": s }),
            _ => json!({}),
        });
        assert_eq!(respond("GET /api/v1/song HTTP/1.1\r\n\r\n", &handler).1["title"], "x");
        let (status, body) = respond("POST /api/v1/seek-to HTTP/1.1\r\nContent-Length: 14\r\n\r\n{\"seconds\":42}", &handler);
        assert_eq!(status, "200 OK");
        assert_eq!(body["seek"], 42.0);
        assert_eq!(respond("GET /nope HTTP/1.1\r\n\r\n", &handler).0, "404 Not Found");
    }
}
