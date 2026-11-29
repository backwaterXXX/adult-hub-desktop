//! Decoding, downscaling and encoding artwork into a Slint image.

use std::io::Cursor;
use std::sync::atomic::Ordering;

use super::cache_memory::{LOW_RAM_MODE, decode_permit, record_decode};

/// Persistent cache entries are normalised to this width.
const CACHE_ARTWORK_WIDTH: u32 = 1280;

const CACHE_JPEG_QUALITY: u8 = 82;

pub(crate) fn decode_dynamic_image(bytes: &[u8]) -> Option<image::DynamicImage> {
    let mut reader = image::ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(8192);
    limits.max_image_height = Some(8192);
    limits.max_alloc = Some(96 * 1024 * 1024);
    reader.limits(limits);
    reader.decode().ok()
}

/// Artwork decoded once on a worker thread and handed to the UI as plain RGBA.
///
/// `slint::Image` is not `Send`, so the pipeline never moves image handles
/// between threads: workers decode, resize and report whether the artwork is
/// usable, and the UI only copies the bytes into a `SharedPixelBuffer`.
#[derive(Clone, Debug)]
pub struct DecodedArtwork {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    pub poor: bool,
}

impl DecodedArtwork {
    pub fn byte_len(&self) -> usize {
        self.rgba.len()
    }
}

pub(crate) fn rgba_from_dynamic(image: image::DynamicImage) -> image::RgbaImage {
    image.into_rgba8()
}

fn display_width(requested: u32) -> u32 {
    if LOW_RAM_MODE.load(Ordering::Relaxed) {
        requested.min(320)
    } else {
        requested.max(1)
    }
}

/// Ask the resolver for a pre-rendered derivative of this width.
///
/// Only artwork routes understand ``w``; anything else (Telegram CDN, phash
/// frames, a resolver that predates derivatives) keeps its original URL. An
/// older server ignores the unknown parameter, so this stays backward
/// compatible.
pub(crate) fn with_artwork_width(url: &str, width: u32) -> String {
    if width == 0 {
        return url.to_owned();
    }
    let Ok(mut parsed) = url::Url::parse(url) else {
        return url.to_owned();
    };
    if !parsed.path().contains("/artwork/") {
        return url.to_owned();
    }
    if parsed.query_pairs().any(|(key, _)| key == "w") {
        return url.to_owned();
    }
    parsed
        .query_pairs_mut()
        .append_pair("w", &display_width(width).to_string());
    parsed.to_string()
}

/// Memory entries are shared across widths; the width bucket already keeps
/// sizes apart, and the request URL may carry a ``w`` the card never had.
pub(crate) fn memory_cache_key(url: &str, max_width: u32) -> (String, u32) {
    let clean = url::Url::parse(url)
        .ok()
        .filter(|parsed| parsed.query_pairs().any(|(key, _)| key == "w"))
        .map(|mut parsed| {
            let pairs = parsed
                .query_pairs()
                .filter(|(key, _)| key != "w")
                .map(|(key, value)| (key.into_owned(), value.into_owned()))
                .collect::<Vec<_>>();
            parsed.set_query(None);
            if !pairs.is_empty() {
                parsed.query_pairs_mut().extend_pairs(pairs);
            }
            parsed.to_string()
        })
        .unwrap_or_else(|| url.to_owned());
    (clean, display_width(max_width))
}

fn downscale_rgba(image: image::RgbaImage, max_width: u32) -> image::RgbaImage {
    let max_width = max_width.max(1);
    if image.width() <= max_width {
        return image;
    }
    let height = ((u64::from(image.height()) * u64::from(max_width)) / u64::from(image.width()))
        .max(1) as u32;
    image::imageops::resize(
        &image,
        max_width,
        height,
        image::imageops::FilterType::Triangle,
    )
}

/// Mirrors the Android client check for missing or unhelpfully dark artwork.
/// Samples a 12x12 grid straight from the decoded pixels, which matches the old
/// 24x24 NEAREST downscale at even coordinates without a second allocation.
pub(crate) fn rgba_is_poor(image: &image::RgbaImage) -> bool {
    let (width, height) = image.dimensions();
    if (1..320).contains(&width) || (1..160).contains(&height) {
        return true;
    }
    let mut count = 0usize;
    let mut dark_count = 0usize;
    let mut luminance_sum = 0.0f64;
    let mut luminance_squared_sum = 0.0f64;
    for row in 0..12u32 {
        let y = ((u64::from(row) * u64::from(height)) / 12) as u32;
        let y = y.min(height.saturating_sub(1));
        for column in 0..12u32 {
            let x = ((u64::from(column) * u64::from(width)) / 12) as u32;
            let x = x.min(width.saturating_sub(1));
            let pixel = image.get_pixel(x, y).0;
            let alpha = f64::from(pixel[3]) / 255.0;
            let luminance = (0.2126 * f64::from(pixel[0])
                + 0.7152 * f64::from(pixel[1])
                + 0.0722 * f64::from(pixel[2]))
                * alpha;
            if luminance < 18.0 {
                dark_count += 1;
            }
            luminance_sum += luminance;
            luminance_squared_sum += luminance * luminance;
            count += 1;
        }
    }
    if count == 0 {
        return false;
    }
    let average = luminance_sum / count as f64;
    let variance = (luminance_squared_sum / count as f64 - average * average).max(0.0);
    let nearly_all_black = dark_count as f64 / count as f64 >= 0.88 && average < 55.0;
    nearly_all_black || (average < 32.0 && variance < 180.0)
}

pub(crate) fn artwork_from_rgba(
    image: image::RgbaImage,
    max_width: u32,
    poor: bool,
) -> DecodedArtwork {
    let image = downscale_rgba(image, display_width(max_width));
    let (width, height) = image.dimensions();
    DecodedArtwork {
        width,
        height,
        rgba: image.into_raw(),
        poor,
    }
}

/// Decode artwork once, at most `max_width` pixels wide.
pub(crate) fn decode_artwork(bytes: &[u8], max_width: u32) -> Option<DecodedArtwork> {
    let _permit = decode_permit();
    let started = std::time::Instant::now();
    let image = rgba_from_dynamic(decode_dynamic_image(bytes)?);
    record_decode(started);
    let poor = rgba_is_poor(&image);
    Some(artwork_from_rgba(image, max_width, poor))
}

pub(crate) fn encode_cache_jpeg(image: &image::RgbaImage) -> Option<Vec<u8>> {
    let image = downscale_rgba(image.clone(), CACHE_ARTWORK_WIDTH);
    let rgb = image::DynamicImage::ImageRgba8(image).into_rgb8();
    let mut encoded = Vec::new();
    let mut encoder =
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut encoded, CACHE_JPEG_QUALITY);
    encoder.encode_image(&rgb).ok()?;
    Some(encoded)
}

/// Build the Slint image from already decoded pixels. Cheap: one copy of the
/// RGBA buffer, no decoding, safe to call on the UI thread.
pub fn artwork_to_image(artwork: &DecodedArtwork) -> slint::Image {
    let buffer = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(
        &artwork.rgba,
        artwork.width,
        artwork.height,
    );
    slint::Image::from_rgba8(buffer)
}
