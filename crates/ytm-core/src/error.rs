use thiserror::Error;

#[derive(Debug, Error)]
pub enum Error {
    #[error("network error: {0}")]
    Http(#[from] reqwest::Error),
    #[error("YouTube Music answered {status}: {message}")]
    Status { status: u16, message: String },
    #[error("unexpected response: {0}")]
    Parse(String),
    #[error("not found or not available in this region")]
    NotFound,
    #[error("this request needs a signed-in account")]
    SignInRequired,
    #[error("invalid sign-in cookies: {0}")]
    Auth(String),
}

pub type Result<T> = std::result::Result<T, Error>;

pub(crate) fn parse_error(what: &str) -> Error {
    Error::Parse(format!("missing {what}"))
}
