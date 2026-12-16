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
        let bytes = self.http.get(url).send().await.ok()?.error_for_status().ok()?.bytes().await.ok()?;
        let pixels = tokio::task::spawn_blocking(move || decode(&bytes, max)).await.ok()??;
        self.remember(url, pixels.clone());
        self.pending.lock().await.remove(url);
        Some(pixels)
    }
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
    fn accent_prefers_saturated_colors() {
        let mut buf = SharedPixelBuffer::<Rgba8Pixel>::new(10, 10);
        for (i, px) in buf.make_mut_slice().iter_mut().enumerate() {
            *px = if i % 10 == 0 { Rgba8Pixel::new(30, 90, 220, 255) } else { Rgba8Pixel::new(128, 128, 128, 255) };
        }
        let (r, g, b) = accent(&buf).unwrap();
        assert!(b > r && b > g);
    }
}
