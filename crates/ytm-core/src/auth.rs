//! Signed-in requests use the browser session cookies plus a `SAPISIDHASH`
//! authorization header derived from them, exactly like the web player.

use crate::error::{Error, Result};
use sha1::{Digest, Sha1};
use std::fmt;

/// Cookies of a signed-in YouTube Music session. The value is never printed.
#[derive(Clone)]
pub struct Cookies {
    header: String,
    sapisid: String,
    sapisid_1p: Option<String>,
    sapisid_3p: Option<String>,
}

impl fmt::Debug for Cookies {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Cookies(<redacted>)")
    }
}

fn cookie<'a>(header: &'a str, name: &str) -> Option<&'a str> {
    header.split(';').find_map(|pair| {
        let (key, value) = pair.trim().split_once('=')?;
        (key == name && !value.is_empty()).then_some(value)
    })
}

impl Cookies {
    /// Parses a `Cookie` header value (`name=value; name2=value2`).
    pub fn parse(header: &str) -> Result<Self> {
        let header = header.trim();
        if header.chars().any(|c| c.is_control()) {
            return Err(Error::Auth("cookie text contains control characters".into()));
        }
        let sapisid = cookie(header, "SAPISID")
            .or_else(|| cookie(header, "__Secure-3PAPISID"))
            .ok_or_else(|| Error::Auth("SAPISID cookie missing; sign in again".into()))?;
        Ok(Self {
            header: header.to_owned(),
            sapisid: sapisid.to_owned(),
            sapisid_1p: cookie(header, "__Secure-1PAPISID").map(str::to_owned),
            sapisid_3p: cookie(header, "__Secure-3PAPISID").map(str::to_owned),
        })
    }

    /// Builds cookies from name/value pairs, such as those read from a login window.
    pub fn from_pairs<'a>(pairs: impl IntoIterator<Item = (&'a str, &'a str)>) -> Result<Self> {
        let header = pairs.into_iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join("; ");
        Self::parse(&header)
    }

    pub(crate) fn header(&self) -> &str {
        &self.header
    }

    /// The `Authorization` header value for `origin` at Unix time `now`.
    pub fn authorization(&self, origin: &str, now: u64) -> String {
        let hash = |secret: &str| {
            let digest = Sha1::digest(format!("{now} {secret} {origin}").as_bytes());
            let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
            format!("{now}_{hex}")
        };
        let mut value = format!("SAPISIDHASH {}", hash(&self.sapisid));
        if let Some(secret) = &self.sapisid_1p {
            value.push_str(&format!(" SAPISID1PHASH {}", hash(secret)));
        }
        if let Some(secret) = &self.sapisid_3p {
            value.push_str(&format!(" SAPISID3PHASH {}", hash(secret)));
        }
        value
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sapisid_hash_matches_the_web_algorithm() {
        let c = Cookies::parse("HSID=a; SAPISID=abc/DEF; __Secure-3PAPISID=xyz").unwrap();
        // sha1("1700000000 abc/DEF https://music.youtube.com")
        let expected = {
            let d = Sha1::digest(b"1700000000 abc/DEF https://music.youtube.com");
            d.iter().map(|b| format!("{b:02x}")).collect::<String>()
        };
        let value = c.authorization("https://music.youtube.com", 1_700_000_000);
        assert!(value.starts_with(&format!("SAPISIDHASH 1700000000_{expected}")));
        assert!(value.contains(" SAPISID3PHASH 1700000000_"));
        assert!(!value.contains("SAPISID1PHASH"));
    }

    #[test]
    fn rejects_missing_or_unsafe_cookies_and_never_prints_them() {
        assert!(Cookies::parse("HSID=a; SID=b").is_err());
        assert!(Cookies::parse("SAPISID=a\r\nX-Evil: 1").is_err());
        let c = Cookies::from_pairs([("SAPISID", "secret")]).unwrap();
        assert!(!format!("{c:?}").contains("secret"));
    }
}
