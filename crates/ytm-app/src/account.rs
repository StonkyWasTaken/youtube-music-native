//! Keeps the signed-in session's cookies on disk, encrypted with Windows
//! DPAPI (readable only by the same Windows user). Elsewhere the file is
//! readable only by the owner.

use std::path::Path;

#[cfg(windows)]
mod dpapi {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{CryptProtectData, CryptUnprotectData, CRYPT_INTEGER_BLOB};

    fn run(data: &[u8], protect: bool) -> Option<Vec<u8>> {
        let input = CRYPT_INTEGER_BLOB { cbData: data.len() as u32, pbData: data.as_ptr() as *mut u8 };
        let mut output = CRYPT_INTEGER_BLOB { cbData: 0, pbData: std::ptr::null_mut() };
        // SAFETY: the blobs point at valid memory for the call; the output is
        // allocated by Windows and freed with LocalFree after copying.
        unsafe {
            let ok = if protect {
                CryptProtectData(&input, std::ptr::null(), std::ptr::null(), std::ptr::null(), std::ptr::null(), 0, &mut output)
            } else {
                CryptUnprotectData(&input, std::ptr::null_mut(), std::ptr::null(), std::ptr::null(), std::ptr::null(), 0, &mut output)
            };
            if ok == 0 || output.pbData.is_null() {
                return None;
            }
            let bytes = std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec();
            LocalFree(output.pbData as _);
            Some(bytes)
        }
    }

    pub fn protect(data: &[u8]) -> Option<Vec<u8>> {
        run(data, true)
    }

    pub fn unprotect(data: &[u8]) -> Option<Vec<u8>> {
        run(data, false)
    }
}

#[cfg(not(windows))]
mod dpapi {
    pub fn protect(data: &[u8]) -> Option<Vec<u8>> {
        Some(data.to_vec())
    }
    pub fn unprotect(data: &[u8]) -> Option<Vec<u8>> {
        Some(data.to_vec())
    }
}

pub fn save(path: &Path, cookie_header: &str) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let data = dpapi::protect(cookie_header.as_bytes()).ok_or_else(|| std::io::Error::other("cannot encrypt cookies"))?;
    std::fs::write(path, data)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

pub fn load(path: &Path) -> Option<String> {
    let data = std::fs::read(path).ok()?;
    String::from_utf8(dpapi::unprotect(&data)?).ok()
}

pub fn forget(path: &Path) {
    let _ = std::fs::remove_file(path);
}

/// yt-dlp reads cookies in the Netscape format.
pub fn netscape(cookie_header: &str) -> String {
    let mut out = String::from("# Netscape HTTP Cookie File\n");
    for pair in cookie_header.split(';') {
        if let Some((name, value)) = pair.trim().split_once('=') {
            out.push_str(&format!(".youtube.com\tTRUE\t/\tTRUE\t0\t{}\t{}\n", name.trim(), value.trim()));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn round_trip_and_netscape() {
        let path = std::env::temp_dir().join(format!("ytm-account-{}.bin", std::process::id()));
        super::save(&path, "SAPISID=abc; HSID=x").unwrap();
        assert_eq!(super::load(&path).as_deref(), Some("SAPISID=abc; HSID=x"));
        super::forget(&path);
        assert!(super::load(&path).is_none());
        let n = super::netscape("A=1; B=2");
        assert!(n.contains(".youtube.com\tTRUE\t/\tTRUE\t0\tA\t1\n"));
    }
}
