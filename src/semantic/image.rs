use std::path::PathBuf;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use base64::{
    Engine as _, alphabet,
    engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig, general_purpose},
};
use image::ImageFormat;
#[cfg(not(feature = "php-gd"))]
use {
    image::{DynamicImage, GenericImageView, GrayImage, ImageReader, Rgb, RgbImage, codecs::jpeg::JpegEncoder},
    std::{borrow::Cow, io::Cursor},
};

use super::{Result, SemanticError};

#[cfg(feature = "php-gd")]
mod gd;
#[cfg(feature = "php-gd")]
use gd::resize as resize_image_impl;

const IMAGE_BASE64: GeneralPurpose = GeneralPurpose::new(
    &alphabet::STANDARD,
    GeneralPurposeConfig::new()
        .with_decode_padding_mode(DecodePaddingMode::Indifferent)
        .with_decode_allow_trailing_bits(true),
);

/// Check whether a string is an HTTP or HTTPS image URL.
pub fn image_url(source: &str) -> bool {
    let Some((scheme, location)) = source.split_once("://") else {
        return false;
    };
    if !(scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https"))
        || source.bytes().any(|byte| byte <= b' ' || byte == 0x7f)
    {
        return false;
    }
    let authority = location.split(['/', '?', '#']).next().unwrap_or_default();
    if authority.is_empty() {
        return false;
    }
    let Ok(url) = reqwest::Url::parse(source) else {
        return false;
    };
    if let Some(userinfo) = authority.rsplit_once('@').map(|(userinfo, _)| userinfo) {
        let valid = userinfo.as_bytes().iter().copied().enumerate().all(|(index, byte)| {
            byte.is_ascii_alphanumeric()
                || !byte.is_ascii()
                || b"-._~!$&'()*+,;=:".contains(&byte)
                || (byte == b'%'
                    && userinfo
                        .as_bytes()
                        .get(index + 1..index + 3)
                        .is_some_and(|pair| pair[0].is_ascii_digit() && pair[1].is_ascii_hexdigit()))
        });
        if !valid {
            return false;
        }
    }
    let host_port = authority.rsplit('@').next().unwrap_or_default();
    if host_port.starts_with('[') {
        return url.host_str().is_some_and(|host| host.starts_with('['));
    }
    let host = host_port.split(':').next().unwrap_or_default();
    host.strip_suffix('.').unwrap_or(host).split('.').all(|label| {
        !label.is_empty()
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || !ch.is_ascii())
    })
}

#[derive(Debug, PartialEq, Eq, Hash)]
enum ImageSource {
    Url(String),
    Encoded { uri: String, bytes: Vec<u8> },
    Bytes { mime: &'static str, bytes: Vec<u8> },
}

/// A validated image source for semantic queries and embedding providers.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ImageInput(Arc<ImageSource>);

impl ImageInput {
    /// Accept an HTTP(S) URL, image data URI, or base64-encoded image.
    pub fn parse(source: &str) -> Result<Self> {
        let source = if image_url(source) {
            ImageSource::Url(source.to_owned())
        } else if let Some((uri, bytes)) = encoded_image(source) {
            ImageSource::Encoded { uri, bytes }
        } else {
            return Err(SemanticError::Image(
                "Expected an HTTP(S) image URL, image data URI, or base64-encoded image.".into(),
            ));
        };
        Ok(Self(Arc::new(source)))
    }

    /// Use image bytes that the caller has already loaded.
    pub fn from_bytes(bytes: Vec<u8>) -> Result<Self> {
        let mime = image_mime(&bytes).ok_or_else(invalid_image)?;
        Ok(Self(Arc::new(ImageSource::Bytes { mime, bytes })))
    }

    /// Read an image from a local path selected by trusted application code.
    pub async fn from_trusted_path(path: impl Into<PathBuf>) -> Result<Self> {
        let path = path.into();
        tokio::task::spawn_blocking(move || {
            let bytes = std::fs::read(&path)
                .map_err(|error| SemanticError::Image(format!("Failed to read {}: {error}", path.display())))?;
            Self::from_bytes(bytes)
        })
        .await
        .map_err(image_task_error)?
    }

    pub fn url(&self) -> Option<&str> {
        match self.0.as_ref() {
            ImageSource::Url(url) => Some(url),
            _ => None,
        }
    }

    /// Return the remote URL or an image data URI for a JSON image field.
    pub fn uri(&self) -> std::borrow::Cow<'_, str> {
        match self.0.as_ref() {
            ImageSource::Url(url) | ImageSource::Encoded { uri: url, .. } => url.as_str().into(),
            ImageSource::Bytes { mime, bytes } => {
                format!("data:{mime};base64,{}", general_purpose::STANDARD.encode(bytes)).into()
            }
        }
    }

    pub(super) fn blob(&self) -> Option<String> {
        match self.0.as_ref() {
            ImageSource::Bytes { bytes, .. } => Some(general_purpose::STANDARD.encode(bytes)),
            _ => None,
        }
    }

    pub async fn fetch(&self) -> Result<Vec<u8>> {
        match self.0.as_ref() {
            ImageSource::Encoded { bytes, .. } | ImageSource::Bytes { bytes, .. } => Ok(bytes.clone()),
            ImageSource::Url(url) => {
                static CLIENT: LazyLock<std::result::Result<reqwest::Client, reqwest::Error>> = LazyLock::new(|| {
                    reqwest::Client::builder()
                        .timeout(Duration::from_secs(30))
                        .user_agent("Sigmie/1.0")
                        .build()
                });
                let client = CLIENT
                    .as_ref()
                    .map_err(|error| SemanticError::Image(format!("Failed to initialize the image client: {error}")))?;
                let bytes = client.get(url).send().await?.error_for_status()?.bytes().await?;
                image_mime(&bytes)
                    .ok_or_else(|| SemanticError::Image("URL does not point to a valid image.".into()))?;
                Ok(bytes.to_vec())
            }
        }
    }

    pub async fn process(&self, max_dimension: u32) -> Result<String> {
        let bytes = self.fetch().await?;
        tokio::task::spawn_blocking(move || {
            let mut encoded = general_purpose::STANDARD.encode(resize_image(&bytes, max_dimension)?);
            if encoded.len() > 100_000 {
                encoded = general_purpose::STANDARD.encode(resize_image(&bytes, 128)?);
            }
            Ok(encoded)
        })
        .await
        .map_err(image_task_error)?
    }
}

fn image_task_error(error: tokio::task::JoinError) -> SemanticError {
    SemanticError::Image(format!("Image task failed: {error}"))
}

pub fn image_data_uri(source: &str) -> Option<String> {
    encoded_image(source).map(|(uri, _)| uri)
}

fn encoded_image(source: &str) -> Option<(String, Vec<u8>)> {
    let (header, mut payload) = if source.get(..5).is_some_and(|s| s.eq_ignore_ascii_case("data:")) {
        let (header, value) = source.split_once(',')?;
        let normalized = header.to_ascii_lowercase();
        let mime = normalized
            .strip_prefix("data:image/")?
            .strip_suffix(";base64")?
            .split(';')
            .next()?;
        if mime.is_empty() || !mime.bytes().all(|c| c.is_ascii_alphanumeric() || b".+-".contains(&c)) {
            return None;
        }
        (Some(header), percent_decode(value)?)
    } else {
        (None, source.to_owned())
    };

    payload.retain(|ch: char| !ch.is_ascii_whitespace() && ch != '\u{b}');
    // PHP accepts omitted padding and nonzero unused bits, but rejects partial padding.
    if payload.ends_with('=') && payload.len() % 4 != 0 {
        return None;
    }
    let bytes = IMAGE_BASE64.decode(&payload).ok()?;
    let mime = image_mime(&bytes)?;
    let uri = match header {
        Some(header) => format!("{header},{payload}"),
        None => format!("data:{mime};base64,{payload}"),
    };
    Some((uri, bytes))
}

fn percent_decode(text: &str) -> Option<String> {
    let mut decoded = Vec::with_capacity(text.len());
    let mut bytes = text.bytes();
    while let Some(byte) = bytes.next() {
        if byte == b'%' {
            let high = bytes.next().and_then(|byte| (byte as char).to_digit(16))?;
            let low = bytes.next().and_then(|byte| (byte as char).to_digit(16))?;
            decoded.push((high * 16 + low) as u8);
        } else {
            decoded.push(byte);
        }
    }
    String::from_utf8(decoded).ok()
}

fn image_mime(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"GIF8") {
        return Some("image/gif");
    }
    if bytes.starts_with(b"\xff\x0a") || bytes.starts_with(b"\0\0\0\x0cJXL \r\n\x87\n") {
        return Some("image/jxl");
    }
    #[cfg(feature = "php-gd")]
    if gd::is_avif(bytes) {
        return Some("image/avif");
    }
    if let Ok(format) = image::guess_format(bytes) {
        return match format {
            ImageFormat::Jpeg if bytes.len() < 4 => None,
            ImageFormat::Png => {
                let ihdr = Some(b"\0\0\0\rIHDR".as_slice());
                (bytes.get(8..16) == ihdr || (bytes.get(8..16) == Some(b"\0\0\0\x04CgBI") && bytes.get(24..32) == ihdr))
                    .then_some("image/png")
            }
            ImageFormat::Bmp
                if !matches!(
                    bytes.get(14..18),
                    Some([12 | 16 | 40 | 52 | 56 | 64 | 108 | 124, 0, 0, 0])
                ) =>
            {
                None
            }
            ImageFormat::Ico => (bytes.len() >= 22 && bytes[4..6] != [0, 0]).then_some("image/vnd.microsoft.icon"),
            ImageFormat::Pnm if bytes[1] == b'7' => bytes
                .get(3..bytes.len().min(259))?
                .windows(5)
                .any(|token| token == b"WIDTH")
                .then_some("image/x-portable-arbitrarymap"),
            ImageFormat::Pnm if bytes.get(2).is_some_and(u8::is_ascii_whitespace) => match bytes[1] {
                b'1' if bytes.len() > 3 => Some("image/x-portable-bitmap"),
                b'4' => Some("image/x-portable-bitmap"),
                b'2' => Some("image/x-portable-graymap"),
                b'5' => Some("image/x-portable-greymap"),
                b'3' | b'6' => Some("image/x-portable-pixmap"),
                _ => None,
            },
            ImageFormat::Dds | ImageFormat::Pnm => None,
            _ => {
                let mime = format.to_mime_type();
                mime.starts_with("image/").then_some(mime)
            }
        };
    }
    let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
    let doctype = b"<!doctype svg";
    let xml_prefix = &bytes[..bytes.len().min(19 + 4096)];
    let svg = bytes.starts_with(b"<svg")
        || (bytes.starts_with(b"<?xml version=")
            && xml_prefix
                .get(19..)
                .unwrap_or_default()
                .windows(4)
                .any(|tag| tag == b"<svg"))
        || bytes[..bytes.len().min(4096)]
            .windows(doctype.len())
            .any(|tag| tag.eq_ignore_ascii_case(doctype));
    svg.then_some("image/svg+xml")
}

pub async fn fetch_image(source: &str) -> Result<Vec<u8>> {
    ImageInput::parse(source)?.fetch().await
}

pub fn resize_image(bytes: &[u8], max_dimension: u32) -> Result<Vec<u8>> {
    if max_dimension == 0 {
        return Err(SemanticError::Configuration("Image size must be positive.".into()));
    }
    resize_image_impl(bytes, max_dimension)
}

fn invalid_image() -> SemanticError {
    SemanticError::Image("Failed to create image from content.".into())
}

#[cfg(not(feature = "php-gd"))]
fn resize_image_impl(bytes: &[u8], max_dimension: u32) -> Result<Vec<u8>> {
    let decode_error = |error: image::ImageError| SemanticError::Image(error.to_string());
    let format = image::guess_format(bytes);
    let bytes = if matches!(format, Ok(ImageFormat::Gif)) {
        gif_frame_bytes(bytes).ok_or_else(invalid_image)?
    } else {
        Cow::Borrowed(bytes)
    };
    let image = match format {
        Ok(ImageFormat::WebP) if animated_webp(&bytes) => return Err(invalid_image()),
        Ok(
            format @ (ImageFormat::Bmp | ImageFormat::Gif | ImageFormat::Jpeg | ImageFormat::Png | ImageFormat::WebP),
        ) => ImageReader::with_format(Cursor::new(bytes), format)
            .decode()
            .map_err(decode_error)?,
        _ => DynamicImage::ImageLuma8(decode_wbmp(&bytes).ok_or_else(invalid_image)?),
    };
    let (width, height) = (image.width(), image.height());
    let (new_width, new_height) = resized_dimensions(width, height, max_dimension)?;
    let rgb = match image {
        DynamicImage::ImageRgb8(rgb) if (new_width, new_height) == (width, height) => rgb,
        image => resample_on_white(&image, new_width, new_height),
    };
    let mut jpeg = Vec::new();
    JpegEncoder::new_with_quality(&mut jpeg, 60)
        .encode_image(&rgb)
        .map_err(decode_error)?;
    Ok(jpeg)
}

fn animated_webp(bytes: &[u8]) -> bool {
    bytes.get(12..16) == Some(b"VP8X") && bytes.get(20).is_some_and(|flags| flags & 2 != 0)
}

fn resized_dimensions(width: u32, height: u32, max_dimension: u32) -> Result<(u32, u32)> {
    let long_side = width.max(height);
    let (new_width, new_height) = if long_side <= max_dimension {
        (width, height)
    } else {
        let ratio = f64::from(max_dimension) / f64::from(long_side);
        let scaled = |side| (f64::from(side) * ratio) as u32;
        if width > height {
            (max_dimension, scaled(height).max(1))
        } else {
            (scaled(width).max(1), max_dimension)
        }
    };
    if new_width > 65_500 || new_height > 65_500 {
        return Err(SemanticError::Image("Image dimensions exceed the JPEG limit.".into()));
    }
    Ok((new_width, new_height))
}

fn gif_frame_offset(bytes: &[u8]) -> Option<usize> {
    let options = *bytes.get(10)?;
    let mut offset = 13;
    if options & 0x80 != 0 {
        offset += 3 * (2 << (options & 7));
    }
    while *bytes.get(offset)? == 0x21 {
        offset += 2;
        loop {
            let size = usize::from(*bytes.get(offset)?);
            offset += 1 + size;
            if size == 0 {
                break;
            }
        }
    }
    (bytes.get(offset) == Some(&0x2c)).then_some(offset)
}

#[cfg(not(feature = "php-gd"))]
fn gif_frame_bytes(bytes: &[u8]) -> Option<Cow<'_, [u8]>> {
    let offset = gif_frame_offset(bytes)?;
    // GD uses the first frame's rectangle. The Rust decoder draws it on the logical screen.
    let origin = bytes.get(offset + 1..offset + 5)?;
    let dimensions = bytes.get(offset + 5..offset + 9)?;
    if origin == [0; 4] && dimensions == &bytes[6..10] {
        return Some(Cow::Borrowed(bytes));
    }
    let mut standalone = bytes.to_vec();
    standalone[6..10].copy_from_slice(dimensions);
    standalone[offset + 1..offset + 5].fill(0);
    Some(Cow::Owned(standalone))
}

fn wbmp_bitmap(bytes: &[u8]) -> Option<(u32, u32, &[u8])> {
    if bytes.len() < 12 || bytes.first() != Some(&0) {
        return None;
    }
    let mut input = bytes[1..].iter();
    input.find(|&&byte| byte & 0x80 == 0)?;
    let mut dimension = || {
        let mut value = 0u32;
        loop {
            let byte = *input.next()?;
            value = value.checked_mul(128)?.checked_add(u32::from(byte & 0x7f))?;
            if byte & 0x80 == 0 {
                return (value > 0).then_some(value);
            }
        }
    };
    let (width, height) = (dimension()?, dimension()?);
    let stride = width.div_ceil(8) as usize;
    let bitmap = input.as_slice().get(..stride.checked_mul(height as usize)?)?;
    Some((width, height, bitmap))
}

#[cfg(not(feature = "php-gd"))]
fn decode_wbmp(bytes: &[u8]) -> Option<GrayImage> {
    let (width, height, bitmap) = wbmp_bitmap(bytes)?;
    if u64::from(width) * u64::from(height) > image::Limits::default().max_alloc? / 4 {
        return None;
    }
    let stride = width.div_ceil(8) as usize;
    Some(GrayImage::from_fn(width, height, |x, y| {
        let white = bitmap[y as usize * stride + x as usize / 8] & (0x80 >> (x % 8)) != 0;
        image::Luma([if white { 255 } else { 0 }])
    }))
}

#[cfg(not(feature = "php-gd"))]
fn resample_on_white(image: &DynamicImage, width: u32, height: u32) -> RgbImage {
    let sample_span = |offset, source, target| {
        let start = f64::from(offset) * f64::from(source) / f64::from(target);
        let end = f64::from(offset + 1) * f64::from(source) / f64::from(target);
        (start, end, start as u32..(end.ceil() as u32).min(source))
    };

    // GD weights each source pixel by its covered area and its 7-bit opacity.
    RgbImage::from_fn(width, height, |x, y| {
        let (left, right, columns) = sample_span(x, image.width(), width);
        let (top, bottom, rows) = sample_span(y, image.height(), height);
        let mut opacity_sum = 0.0;
        let mut rgb_sum = [0.0; 3];
        for row in rows {
            let y = f64::from(row);
            let dy = bottom.min(y + 1.0) - top.max(y);
            for col in columns.clone() {
                let x = f64::from(col);
                let dx = right.min(x + 1.0) - left.max(x);
                let [red, green, blue, alpha] = image.get_pixel(col, row).0;
                let opacity = f64::from(alpha >> 1) * dx * dy;
                opacity_sum += opacity;
                for (sum, channel) in rgb_sum.iter_mut().zip([red, green, blue]) {
                    *sum += f64::from(channel) * opacity;
                }
            }
        }
        let area = (right - left) * (bottom - top);
        let transparency = (127.0 - opacity_sum / area).round() as u32;
        let opacity = 127 - transparency;
        Rgb(rgb_sum.map(|sum| {
            let channel = if opacity_sum > 0.0 {
                (sum / opacity_sum).round() as u32
            } else {
                0
            };
            ((channel * opacity + 255 * transparency) / 127) as u8
        }))
    })
}

pub async fn process_image(source: &str, max_dimension: u32) -> Result<String> {
    ImageInput::parse(source)?.process(max_dimension).await
}
