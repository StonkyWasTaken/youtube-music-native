//! Direct stream lookup through YouTube's player API, using a client that
//! receives plain (unciphered) URLs. Fast, but YouTube changes which clients
//! get this treatment, so [`crate::ytdlp`] is the fallback.

use crate::{AudioFormat, Error, Result, StreamInfo};
use serde_json::{json, Value};
use std::time::{Duration, SystemTime};

const PLAYER_URL: &str = "https://www.youtube.com/youtubei/v1/player?prettyPrint=false";

/// A YouTube app whose player responses carry plain URLs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Client {
    /// The Quest headset app.
    AndroidVr,
    /// The Apple Vision Pro app.
    VisionOs,
}

impl Client {
    pub const ALL: [Client; 2] = [Client::AndroidVr, Client::VisionOs];

    /// Also the stream's source name.
    pub fn name(self) -> &'static str {
        match self {
            Client::AndroidVr => "android_vr",
            Client::VisionOs => "visionos",
        }
    }

    fn id(self) -> &'static str {
        match self {
            Client::AndroidVr => "28",
            Client::VisionOs => "101",
        }
    }

    fn version(self) -> &'static str {
        match self {
            Client::AndroidVr => "1.65.10",
            Client::VisionOs => "1.02",
        }
    }

    pub(crate) fn user_agent(self) -> &'static str {
        match self {
            Client::AndroidVr => {
                "com.google.android.apps.youtube.vr.oculus/1.65.10 (Linux; U; Android 12L; eureka-user Build/SQ3A.220605.009.A1) gzip"
            }
            Client::VisionOs => {
                "Mozilla/5.0 (Macintosh; Intel Mac OS X 15_7_3) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/26.0 Safari/605.1.15"
            }
        }
    }

    fn context(self) -> Value {
        match self {
            Client::AndroidVr => json!({
                "clientName": "ANDROID_VR",
                "clientVersion": self.version(),
                "deviceMake": "Oculus",
                "deviceModel": "Quest 3",
                "androidSdkVersion": 32,
                "osName": "Android",
                "osVersion": "12L",
                "hl": "en",
                "gl": "US",
            }),
            Client::VisionOs => json!({
                "clientName": "VISIONOS",
                "clientVersion": self.version(),
                "deviceMake": "Apple",
                "deviceModel": "RealityDevice17,1",
                "osName": "visionOS",
                "osVersion": "26.5.23O471",
                "hl": "en",
                "gl": "US",
            }),
        }
    }
}

pub(crate) async fn player(http: &reqwest::Client, video_id: &str, client: Client) -> Result<Value> {
    let body = json!({
        "videoId": video_id,
        "contentCheckOk": true,
        "racyCheckOk": true,
        "context": { "client": client.context() },
    });
    let response = http
        .post(PLAYER_URL)
        .header("User-Agent", client.user_agent())
        .header("X-Youtube-Client-Name", client.id())
        .header("X-Youtube-Client-Version", client.version())
        .timeout(Duration::from_secs(8))
        .json(&body)
        .send()
        .await?;
    let status = response.status();
    if !status.is_success() {
        return Err(Error::Unavailable(format!("player request failed with HTTP {}", status.as_u16())));
    }
    Ok(response.json().await?)
}

/// Looks a song up with one client.
pub(crate) async fn lookup(http: &reqwest::Client, video_id: &str, client: Client) -> Result<StreamInfo> {
    let info = parse(&player(http, video_id, client).await?, client)?;
    info.best().ok_or_else(|| Error::Unavailable("no AAC stream".into()))?;
    Ok(info)
}

fn number(value: &Value) -> Option<f64> {
    value.as_f64().or_else(|| value.as_str().and_then(|s| s.parse().ok()))
}

/// Reads the audio formats out of a player response.
pub fn parse(response: &Value, client: Client) -> Result<StreamInfo> {
    let status = response.pointer("/playabilityStatus/status").and_then(Value::as_str).unwrap_or("ERROR");
    if status != "OK" {
        let reason = response.pointer("/playabilityStatus/reason").and_then(Value::as_str).unwrap_or("this song cannot be played");
        return Err(Error::Unavailable(format!("{status}: {reason}")));
    }
    let loudness_db = response.pointer("/playerConfig/audioConfig/loudnessDb").and_then(number).map(|v| v as f32);
    let duration = response.pointer("/videoDetails/lengthSeconds").and_then(number);
    let expires_in = response.pointer("/streamingData/expiresInSeconds").and_then(number).unwrap_or(3600.0);
    let formats: Vec<AudioFormat> = response
        .pointer("/streamingData/adaptiveFormats")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(|f| {
                    let mime = f.get("mimeType")?.as_str()?;
                    if !mime.starts_with("audio/") {
                        return None;
                    }
                    Some(AudioFormat {
                        itag: f.get("itag")?.as_u64()? as u32,
                        mime: mime.to_owned(),
                        url: f.get("url")?.as_str()?.to_owned(),
                        bitrate: f.get("bitrate").and_then(Value::as_u64).unwrap_or(0) as u32,
                        content_length: f.get("contentLength").and_then(number).map(|v| v as u64),
                        loudness_db: f.get("loudnessDb").and_then(number).map(|v| v as f32),
                        is_default_track: f.pointer("/audioTrack/audioIsDefault").and_then(Value::as_bool).unwrap_or(true),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    if formats.is_empty() {
        return Err(Error::Unavailable("no audio formats with direct URLs".into()));
    }
    Ok(StreamInfo {
        formats,
        loudness_db,
        duration,
        user_agent: client.user_agent().to_owned(),
        expires: SystemTime::now() + Duration::from_secs_f64((expires_in - 60.0).max(60.0)),
        source: client.name(),
    })
}
