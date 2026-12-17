//! Downloads artwork and decodes it into pixel buffers for the UI.

use slint::{Rgba8Pixel, SharedPixelBuffer};
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use ytm_core::Thumbnail;

pub type Pixels = SharedPixelBuffer<Rgba8Pixel>;

/// Picks a thumbnail URL close to `size` pixels wide. Google image URLs can
/// be resized by rewriting their size suffix.
pub fn url_for(thumbnails: &[Thumbnail], size: u32) -> String {
    let Some(best) = ytm_core::best_thumbnail(thumbnails, size) else { return String::new() };
    resize_url(&best.url, size)
}

pub fn resize_url(url: &str, size: u32) -> String {
    let google = url.contains("googleusercontent.com") || url.contains("ggpht.com");
    if google {
        if let Some(pos) = url.rfind('=') {
            let suffix = &url[pos + 1..];
            if suffix.starts_with('w') || suffix.starts_with('s') {
                return format!("{}=w{size}-h{size}-l90-rj", &url[..pos]);
            }
        }
    }
    url.to_owned()
}

pub struct Thumbs {
    http: reqwest::Client,
    cache: Mutex<(HashMap<String, Pixels>, VecDeque<String>)>,
    pending: tokio::sync::Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
}

const KEEP: usize = 400;

impl Thumbs {
    pub fn new(http: reqwest::Client) -> Self {
        Self { http, cache: Mutex::new((HashMap::new(), VecDeque::new())), pending: Default::default() }
    }

    pub fn cached(&self, url: &str) -> Option<Pixels> {
        self.cache.lock().unwrap().0.get(url).cloned()
    }

    fn remember(&self, url: &str, pixels: Pixels) {
        let mut cache = self.cache.lock().unwrap();
        if cache.0.insert(url.to_owned(), pixels).is_none() {
            cache.1.push_back(url.to_owned());
        }
        while cache.1.len() > KEEP {
            if let Some(old) = cache.1.pop_front() {
                cache.0.remove(&old);
            }
        }
    }

    /// Fetches and decodes an image, at most `max` pixels on its longer side.
    pub async fn load(&self, url: &str, max: u32) -> Option<Pixels> {
        if url.is_empty() {
            return None;
        }
        if let Some(p) = self.cached(url) {
            return Some(p);
        }
        let gate = self.pending.lock().await.entry(url.to_owned()).or_default().clone();
        let _g = gate.lock().await;
        if let Some(p) = self.cached(url) {
            return Some(p);
        }
        let (bytes, video) = self.fetch(url, max).await?;
        let pixels = tokio::task::spawn_blocking(move || {
            let pixels = decode(&bytes, max)?;
            Some(if video { square_from_video(&pixels) } else { pixels })
        })
        .await
        .ok()??;
        self.remember(url, pixels.clone());
        self.pending.lock().await.remove(url);
        Some(pixels)
    }
}

impl Thumbs {
    /// Downloads an image. Large artwork for a video asks for the video's
    /// biggest frame instead of the small one in the listing; the flag says
    /// it is a video frame, to be cut to a square.
    async fn fetch(&self, url: &str, max: u32) -> Option<(bytes::Bytes, bool)> {
        let get = |url: String| async move { self.http.get(url).send().await.ok()?.error_for_status().ok()?.bytes().await.ok() };
        if let Some(id) = video_id(url) {
            if max > 200 {
                for name in ["maxresdefault", "sddefault", "hqdefault"] {
                    if let Some(bytes) = get(format!("https://i.ytimg.com/vi/{id}/{name}.jpg")).await {
                        // A missing maxres frame comes back as a 120 px placeholder.
                        if bytes.len() > 4096 {
                            return Some((bytes, true));
                        }
                    }
                }
            }
            return get(url.to_owned()).await.map(|b| (b, true));
        }
        get(url.to_owned()).await.map(|b| (b, false))
    }
}

/// The video id in a YouTube thumbnail URL such as `https://i.ytimg.com/vi/ID/hqdefault.jpg`.
fn video_id(url: &str) -> Option<&str> {
    let rest = url.strip_prefix("https://i.ytimg.com/").or_else(|| url.strip_prefix("https://i9.ytimg.com/"))?;
    let rest = rest.strip_prefix("vi/").or_else(|| rest.strip_prefix("vi_webp/"))?;
    let id = rest.split('/').next()?;
    (id.len() == 11).then_some(id)
}

/// Video frames are 16:9, sometimes inside black bars (4:3 sizes). Keeps
/// the square in the middle of the picture, like the album art YouTube Music shows.
fn square_from_video(pixels: &Pixels) -> Pixels {
    let (w, h) = (pixels.width(), pixels.height());
    let side = h.min(w * 9 / 16).min(w);
    if side == 0 || (side == w && side == h) {
        return pixels.clone();
    }
    let (x0, y0) = ((w - side) / 2, (h - side) / 2);
    let source = pixels.as_bytes();
    let mut out = Vec::with_capacity((side * side * 4) as usize);
    for y in y0..y0 + side {
        let start = ((y * w + x0) * 4) as usize;
        out.extend_from_slice(&source[start..start + (side * 4) as usize]);
    }
    SharedPixelBuffer::clone_from_slice(&out, side, side)
}

pub fn decode(bytes: &[u8], max: u32) -> Option<Pixels> {
    let mut img = image::load_from_memory(bytes).ok()?;
    if img.width() > max || img.height() > max {
        img = img.resize(max, max, image::imageops::FilterType::Triangle);
    }
    let rgba = img.to_rgba8();
    Some(SharedPixelBuffer::clone_from_slice(rgba.as_raw(), rgba.width(), rgba.height()))
}

/// A very blurred copy: shrink to a few pixels, then let the renderer
/// stretch it smoothly.
pub fn ambient(pixels: &Pixels) -> Pixels {
    let img = image::RgbaImage::from_raw(pixels.width(), pixels.height(), pixels.as_bytes().to_vec());
    match img {
        Some(img) => {
            let small = image::imageops::resize(&img, 6, 6, image::imageops::FilterType::Triangle);
            let soft = image::imageops::resize(&small, 48, 48, image::imageops::FilterType::CatmullRom);
            SharedPixelBuffer::clone_from_slice(soft.as_raw(), soft.width(), soft.height())
        }
        None => pixels.clone(),
    }
}

/// A vivid color from the artwork, for the accent.
pub fn accent(pixels: &Pixels) -> Option<(u8, u8, u8)> {
    let mut best = None;
    let mut best_score = 0.0f32;
    let step = ((pixels.width() * pixels.height()) as usize / 2048).max(1);
    for px in pixels.as_slice().iter().step_by(step) {
        let (r, g, b) = (px.r as f32 / 255.0, px.g as f32 / 255.0, px.b as f32 / 255.0);
        let max = r.max(g).max(b);
        let min = r.min(g).min(b);
        let saturation = if max > 0.0 { (max - min) / max } else { 0.0 };
        // Prefer saturated colors that are neither too dark nor washed out.
        let score = saturation * (1.0 - (max - 0.75).abs());
        if score > best_score {
            best_score = score;
            best = Some((px.r, px.g, px.b));
        }
    }
    if best_score < 0.15 {
        return None;
    }
    best.map(|(r, g, b)| {
        // Lift dark picks so the accent stays readable on the dark theme.
        let m = r.max(g).max(b).max(1) as f32;
        let k = (200.0 / m).max(1.0);
        ((r as f32 * k).min(255.0) as u8, (g as f32 * k).min(255.0) as u8, (b as f32 * k).min(255.0) as u8)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn google_urls_are_resized() {
        assert_eq!(
            resize_url("https://lh3.googleusercontent.com/abc=w60-h60-l90-rj", 226),
            "https://lh3.googleusercontent.com/abc=w226-h226-l90-rj"
        );
        assert_eq!(resize_url("https://i.ytimg.com/vi/x/hqdefault.jpg", 226), "https://i.ytimg.com/vi/x/hqdefault.jpg");
    }

    #[test]
    fn video_frames_become_centered_squares() {
        assert_eq!(video_id("https://i.ytimg.com/vi/zhl-Cs1-sG4/hqdefault.jpg?sqp=abc"), Some("zhl-Cs1-sG4"));
        assert_eq!(video_id("https://lh3.googleusercontent.com/abc=w60-h60"), None);
        // 480x360 with black bars above and below a 480x270 picture.
        let mut frame = SharedPixelBuffer::<Rgba8Pixel>::new(480, 360);
        for (i, px) in frame.make_mut_slice().iter_mut().enumerate() {
            let (x, y) = ((i % 480) as u8, (i / 480) as u32);
            let inside = (45..315).contains(&y);
            *px = Rgba8Pixel { r: if inside { 200 } else { 0 }, g: x, b: 0, a: 255 };
        }
        let square = square_from_video(&frame);
        assert_eq!((square.width(), square.height()), (270, 270));
        assert!(square.as_slice().iter().all(|p| p.r == 200), "no black bars left");
        assert_eq!(square.as_slice()[0].g, 105, "taken from the middle");
    }

    #[test]
    fn accent_prefers_saturated_colors() {
        let mut buf = SharedPixelBuffer::<Rgba8Pixel>::new(10, 10);
        for (i, px) in buf.make_mut_slice().iter_mut().enumerate() {
            *px = if i % 10 == 0 { Rgba8Pixel::new(30, 90, 220, 255) } else { Rgba8Pixel::new(128, 128, 128, 255) };
        }
        let (r, g, b) = accent(&buf).unwrap();
        assert!(b > r && b > g);
    }
}
