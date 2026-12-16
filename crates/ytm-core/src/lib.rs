//! YouTube Music API client used by the native app.
//!
//! It speaks the same InnerTube API as the web player (`WEB_REMIX` client):
//! search, home, album, artist and playlist pages, the "Up next" queue,
//! lyrics and, with sign-in cookies, the account library and ratings.
//! Audio stream addresses are resolved elsewhere.

mod auth;
mod client;
mod error;
pub mod models;
mod parse;

pub use auth::Cookies;
pub use client::{Client, ClientBuilder, Rating, DEFAULT_CLIENT_VERSION};
pub use error::{Error, Result};
pub use models::*;

/// Parses raw responses, for tests and tools that record them.
pub mod raw {
    use crate::models::*;
    use serde_json::Value;

    pub fn search(response: &Value) -> SearchResults {
        crate::parse::search::results(response)
    }
    pub fn suggestions(response: &Value) -> Suggestions {
        crate::parse::search::suggestions(response)
    }
    pub fn album(id: &str, response: &Value) -> crate::Result<AlbumPage> {
        crate::parse::pages::album(id, response)
    }
    pub fn playlist(id: &str, response: &Value) -> crate::Result<PlaylistPage> {
        crate::parse::pages::playlist(id, response)
    }
    pub fn artist(id: &str, response: &Value) -> crate::Result<ArtistPage> {
        crate::parse::pages::artist(id, response)
    }
    pub fn sections(response: &Value) -> crate::Result<HomePage> {
        crate::parse::pages::sections_page(response)
    }
    pub fn queue(response: &Value, video_id: &str) -> Queue {
        crate::parse::watch::queue(response, video_id)
    }
    pub fn lyrics(response: &Value) -> Option<Lyrics> {
        crate::parse::watch::lyrics(response)
    }
}
