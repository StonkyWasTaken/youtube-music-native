use crate::auth::Cookies;
use crate::error::{Error, Result};
use crate::models::*;
use crate::parse::{pages, search, watch};
use serde_json::{json, Value};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const ORIGIN: &str = "https://music.youtube.com";
const DEFAULT_API_BASE: &str = "https://music.youtube.com/youtubei/v1/";
/// Web player version sent with each request. YouTube accepts recent versions;
/// update it if requests start failing with "precondition" errors.
pub const DEFAULT_CLIENT_VERSION: &str = "1.20261201.01.00";
const USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/143.0.0.0 Safari/537.36";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rating {
    Like,
    Dislike,
    None,
}

pub struct ClientBuilder {
    api_base: String,
    language: String,
    region: String,
    client_version: String,
    cookies: Option<Cookies>,
    timeout: Duration,
}

impl Default for ClientBuilder {
    fn default() -> Self {
        Self {
            api_base: DEFAULT_API_BASE.into(),
            language: "en".into(),
            region: "US".into(),
            client_version: DEFAULT_CLIENT_VERSION.into(),
            cookies: None,
            timeout: Duration::from_secs(20),
        }
    }
}

impl ClientBuilder {
    /// Interface language of returned text (`hl`), e.g. "en" or "ro".
    pub fn language(mut self, value: impl Into<String>) -> Self {
        self.language = value.into();
        self
    }
    /// Content region (`gl`), e.g. "US" or "RO".
    pub fn region(mut self, value: impl Into<String>) -> Self {
        self.region = value.into();
        self
    }
    pub fn client_version(mut self, value: impl Into<String>) -> Self {
        self.client_version = value.into();
        self
    }
    /// Alternative API host, for example `https://youtubei.googleapis.com/youtubei/v1/`.
    pub fn api_base(mut self, value: impl Into<String>) -> Self {
        let mut base: String = value.into();
        if !base.ends_with('/') {
            base.push('/');
        }
        self.api_base = base;
        self
    }
    pub fn cookies(mut self, cookies: Cookies) -> Self {
        self.cookies = Some(cookies);
        self
    }
    pub fn timeout(mut self, value: Duration) -> Self {
        self.timeout = value;
        self
    }
    pub fn build(self) -> Result<Client> {
        let http = reqwest::Client::builder().user_agent(USER_AGENT).timeout(self.timeout).gzip(true).build()?;
        Ok(Client {
            http,
            api_base: self.api_base,
            language: self.language,
            region: self.region,
            client_version: self.client_version,
            cookies: self.cookies,
            visitor_data: Mutex::new(None),
        })
    }
}

/// YouTube Music API client. Cheap to share behind an `Arc`.
pub struct Client {
    http: reqwest::Client,
    api_base: String,
    language: String,
    region: String,
    client_version: String,
    cookies: Option<Cookies>,
    visitor_data: Mutex<Option<String>>,
}

fn browse_id_for_playlist(id: &str) -> String {
    if id.starts_with("VL") || id.starts_with("MPRE") || id.starts_with("FE") {
        id.to_owned()
    } else {
        format!("VL{id}")
    }
}

impl Client {
    pub fn builder() -> ClientBuilder {
        ClientBuilder::default()
    }

    /// A signed-out client with default settings.
    pub fn new() -> Result<Self> {
        ClientBuilder::default().build()
    }

    pub fn is_signed_in(&self) -> bool {
        self.cookies.is_some()
    }

    fn require_sign_in(&self) -> Result<()> {
        if self.is_signed_in() {
            Ok(())
        } else {
            Err(Error::SignInRequired)
        }
    }

    fn context(&self) -> Value {
        let visitor = self.visitor_data.lock().ok().and_then(|v| v.clone());
        let mut client = json!({
            "clientName": "WEB_REMIX",
            "clientVersion": self.client_version,
            "hl": self.language,
            "gl": self.region,
            "platform": "DESKTOP",
        });
        if let Some(visitor) = visitor {
            client["visitorData"] = json!(visitor);
        }
        json!({ "client": client, "user": { "lockedSafetyMode": false } })
    }

    /// Sends one InnerTube request. `query` holds extra URL parameters.
    async fn call(&self, endpoint: &str, mut body: Value, query: &[(&str, &str)]) -> Result<Value> {
        body["context"] = self.context();
        let mut request = self
            .http
            .post(format!("{}{endpoint}", self.api_base))
            .query(&[("prettyPrint", "false")])
            .query(query)
            .header("Origin", ORIGIN)
            .header("Referer", format!("{ORIGIN}/"))
            .header("X-Youtube-Client-Name", "67")
            .header("X-Youtube-Client-Version", &self.client_version)
            .json(&body);
        if self.api_base.starts_with(ORIGIN) {
            // Only the music host accepts it; other API hosts reject a mismatched X-Origin.
            request = request.header("X-Origin", ORIGIN);
        }
        if let Some(visitor) = self.visitor_data.lock().ok().and_then(|v| v.clone()) {
            request = request.header("X-Goog-Visitor-Id", visitor);
        }
        if let Some(cookies) = &self.cookies {
            let now = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
            request = request
                .header("Cookie", cookies.header())
                .header("Authorization", cookies.authorization(ORIGIN, now))
                .header("X-Goog-AuthUser", "0");
        }
        let response = request.send().await?;
        let status = response.status();
        let value: Value = response.json().await.unwrap_or(Value::Null);
        if !status.is_success() {
            let message = value.pointer("/error/message").and_then(Value::as_str).unwrap_or("request failed").to_owned();
            return Err(match status.as_u16() {
                401 | 403 if self.cookies.is_some() => Error::Auth(message),
                404 => Error::NotFound,
                code => Error::Status { status: code, message },
            });
        }
        if let Some(visitor) = value.pointer("/responseContext/visitorData").and_then(Value::as_str) {
            if let Ok(mut slot) = self.visitor_data.lock() {
                slot.get_or_insert_with(|| visitor.to_owned());
            }
        }
        Ok(value)
    }

    /// YouTube sometimes answers a valid request with an empty page, mostly for
    /// new visitors. Retry twice with a fresh visitor identity before trusting it.
    async fn retry_empty<T, F, Fut>(&self, request: F, empty: impl Fn(&T) -> bool) -> Result<T>
    where
        F: Fn() -> Fut,
        Fut: std::future::Future<Output = Result<T>>,
    {
        let mut result = request().await?;
        for attempt in 1..=2u64 {
            if !empty(&result) {
                break;
            }
            if let Ok(mut visitor) = self.visitor_data.lock() {
                *visitor = None;
            }
            tokio::time::sleep(Duration::from_millis(150 * attempt)).await;
            result = request().await?;
        }
        Ok(result)
    }

    async fn browse(&self, browse_id: &str, params: Option<&str>) -> Result<Value> {
        let mut body = json!({ "browseId": browse_id });
        if let Some(params) = params {
            body["params"] = json!(params);
        }
        self.call("browse", body, &[]).await
    }

    async fn browse_continuation(&self, token: &str) -> Result<Value> {
        self.call("browse", json!({ "continuation": token }), &[("ctoken", token), ("continuation", token), ("type", "next")]).await
    }

    /* search */

    pub async fn search(&self, query: &str, filter: Option<SearchFilter>) -> Result<SearchResults> {
        let mut body = json!({ "query": query });
        if let Some(filter) = filter {
            body["params"] = json!(filter.params());
        }
        self.retry_empty(
            || async { Ok(search::results(&self.call("search", body.clone(), &[]).await?)) },
            |r| r.items.is_empty() && r.top_result.is_none(),
        )
        .await
    }

    /// Next page of a filtered search.
    pub async fn search_more(&self, continuation: &str) -> Result<SearchResults> {
        let response =
            self.call("search", json!({}), &[("ctoken", continuation), ("continuation", continuation), ("type", "next")]).await?;
        Ok(search::continuation_results(&response))
    }

    pub async fn suggestions(&self, input: &str) -> Result<Suggestions> {
        Ok(search::suggestions(&self.call("music/get_search_suggestions", json!({ "input": input }), &[]).await?))
    }

    /* pages */

    pub async fn home(&self) -> Result<HomePage> {
        pages::sections_page(&self.browse("FEmusic_home", None).await?)
    }

    pub async fn home_more(&self, continuation: &str) -> Result<HomePage> {
        pages::sections_page(&self.browse_continuation(continuation).await?)
    }

    /// Opens a section's "More" link, or any page made of shelves (explore, moods).
    pub async fn sections(&self, link: &BrowseLink) -> Result<HomePage> {
        pages::sections_page(&self.browse(&link.browse_id, link.params.as_deref()).await?)
    }

    pub async fn album(&self, browse_id: &str) -> Result<AlbumPage> {
        pages::album(browse_id, &self.browse(browse_id, None).await?)
    }

    /// Accepts a playlist id with or without the `VL` prefix.
    pub async fn playlist(&self, id: &str) -> Result<PlaylistPage> {
        let browse_id = browse_id_for_playlist(id);
        pages::playlist(&browse_id, &self.browse(&browse_id, None).await?)
    }

    pub async fn playlist_more(&self, continuation: &str) -> Result<(Vec<Track>, Option<String>)> {
        Ok(pages::continuation_tracks(&self.browse_continuation(continuation).await?))
    }

    pub async fn artist(&self, channel_id: &str) -> Result<ArtistPage> {
        pages::artist(channel_id, &self.browse(channel_id, None).await?)
    }

    /* playback queue */

    /// The "Up next" queue for a song, optionally inside a playlist or album.
    /// Without a playlist this is the song's radio.
    pub async fn queue(&self, video_id: &str, playlist_id: Option<&str>) -> Result<Queue> {
        let playlist = playlist_id.map(str::to_owned).unwrap_or_else(|| format!("RDAMVM{video_id}"));
        let body = json!({
            "videoId": video_id,
            "playlistId": playlist,
            "isAudioOnly": true,
            "enablePersistentPlaylistPanel": true,
            "tunerSettingValue": "AUTOMIX_SETTING_NORMAL",
        });
        Ok(watch::queue(&self.call("next", body, &[]).await?, video_id))
    }

    pub async fn queue_more(&self, continuation: &str, playlist_id: &str) -> Result<(Vec<Track>, Option<String>)> {
        let body = json!({
            "continuation": continuation,
            "playlistId": playlist_id,
            "isAudioOnly": true,
            "enablePersistentPlaylistPanel": true,
        });
        Ok(watch::queue_continuation(&self.call("next", body, &[]).await?))
    }

    /// Lyrics for the `lyrics_id` of a [`Queue`]; `None` when the song has none.
    pub async fn lyrics(&self, lyrics_id: &str) -> Result<Option<Lyrics>> {
        self.retry_empty(|| async { Ok(watch::lyrics(&self.browse(lyrics_id, None).await?)) }, Option::is_none).await
    }

    /* account */

    pub async fn library_playlists(&self) -> Result<HomePage> {
        self.require_sign_in()?;
        pages::sections_page(&self.browse("FEmusic_liked_playlists", None).await?)
    }

    pub async fn library_albums(&self) -> Result<HomePage> {
        self.require_sign_in()?;
        pages::sections_page(&self.browse("FEmusic_liked_albums", None).await?)
    }

    pub async fn library_artists(&self) -> Result<HomePage> {
        self.require_sign_in()?;
        pages::sections_page(&self.browse("FEmusic_library_corpus_track_artists", None).await?)
    }

    pub async fn liked_songs(&self) -> Result<PlaylistPage> {
        self.require_sign_in()?;
        self.playlist("LM").await
    }

    pub async fn history(&self) -> Result<HomePage> {
        self.require_sign_in()?;
        pages::sections_page(&self.browse("FEmusic_history", None).await?)
    }

    pub async fn account(&self) -> Result<AccountInfo> {
        self.require_sign_in()?;
        let response = self.call("account/account_menu", json!({}), &[]).await?;
        let header = response
            .pointer("/actions/0/openPopupAction/popup/multiPageMenuRenderer/header/activeAccountHeaderRenderer")
            .ok_or_else(|| crate::error::parse_error("account menu without header"))?;
        Ok(AccountInfo {
            name: crate::parse::text(&header["accountName"]).unwrap_or_default(),
            handle: crate::parse::text(&header["channelHandle"]),
            thumbnails: crate::parse::thumbnails(&header["accountPhoto"]),
        })
    }

    pub async fn rate(&self, video_id: &str, rating: Rating) -> Result<()> {
        self.require_sign_in()?;
        let endpoint = match rating {
            Rating::Like => "like/like",
            Rating::Dislike => "like/dislike",
            Rating::None => "like/removelike",
        };
        self.call(endpoint, json!({ "target": { "videoId": video_id } }), &[]).await.map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn playlist_ids_get_the_browse_prefix_once() {
        assert_eq!(browse_id_for_playlist("PL123"), "VLPL123");
        assert_eq!(browse_id_for_playlist("VLPL123"), "VLPL123");
        assert_eq!(browse_id_for_playlist("LM"), "VLLM");
    }

    #[tokio::test]
    async fn account_requests_need_sign_in() {
        let client = Client::new().unwrap();
        assert!(matches!(client.liked_songs().await, Err(Error::SignInRequired)));
        assert!(matches!(client.rate("x", Rating::Like).await, Err(Error::SignInRequired)));
    }
}
