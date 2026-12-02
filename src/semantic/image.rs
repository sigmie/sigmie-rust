use std::io::Cursor;
use std::path::Path;
use std::time::Duration;

use base64::{Engine as _, engine::general_purpose};
use image::{DynamicImage, ImageReader, codecs::jpeg::JpegEncoder, imageops::FilterType};
use serde_json::{Value, json};

use super::{Result, SemanticError, provider::decode_base64};

pub fn image_url(source: &str) -> bool {
    if source.chars().any(|ch| ch.is_whitespace() || ch.is_control()) {
        return false;
    }
    source.contains("://") && reqwest::Url::parse(source).is_ok_and(|url| url.has_host())
}

#[derive(Debug)]
pub enum ImageSource<'a> {
    Url(&'a str),
    File(&'a Path),
    Encoded { uri: String, bytes: Vec<u8> },
    Text(&'a str),
}

impl<'a> ImageSource<'a> {
    pub fn detect(input: &'a str) -> Self {
        if image_url(input) {
            return Self::Url(input);
        }
        if let Some((uri, bytes)) = encoded_image(input) {
            return Self::Encoded { uri, bytes };
        }
        let path = Path::new(input);
        if path.is_file() {
            return Self::File(path);
        }
        Self::Text(input)
    }

    pub fn is_image(&self) -> bool {
        !matches!(self, Self::Text(_))
    }

    pub(super) fn infinity_input(&self) -> Result<Value> {
        Ok(match self {
            Self::Url(url) => json!(url),
            Self::Encoded { uri, .. } => json!(uri),
            Self::File(path) => {
                let (mime, bytes) = read_image(path)?;
                json!(format!(
                    "data:{mime};base64,{}",
                    general_purpose::STANDARD.encode(bytes)
                ))
            }
            Self::Text(text) => json!(text),
        })
    }

    pub(super) fn jina_input(&self) -> Result<Value> {
        Ok(match self {
            Self::Url(url) => json!({"uri": url}),
            Self::Encoded { uri, .. } => json!({"uri": uri}),
            Self::File(path) => json!({"blob": general_purpose::STANDARD.encode(read_image(path)?.1)}),
            Self::Text(text) => json!({"text": text}),
        })
    }
}

pub fn image_data_uri(source: &str) -> Option<String> {
    encoded_image(source).map(|(uri, _)| uri)
}

fn encoded_image(source: &str) -> Option<(String, Vec<u8>)> {
    let (header, payload) = if source.get(..5).is_some_and(|s| s.eq_ignore_ascii_case("data:")) {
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

    let bytes = decode_base64(&payload)?;
    let mime = image_mime(&bytes)?;
    let uri = match header {
        Some(header) => format!(
            "{header},{}",
            payload.trim_ascii().replace(|c: char| c.is_ascii_whitespace(), "")
        ),
        None => format!(
            "data:{mime};base64,{}",
            payload.trim_ascii().replace(|c: char| c.is_ascii_whitespace(), "")
        ),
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
    if let Ok(format) = image::guess_format(bytes) {
        return Some(format.to_mime_type());
    }
    let text = std::str::from_utf8(bytes)
        .ok()?
        .trim_start_matches('\u{feff}')
        .trim_start();
    let text = if let Some(declaration) = text.strip_prefix("<?xml") {
        declaration.split_once("?>")?.1.trim_start()
    } else {
        text
    };
    let svg = text.strip_prefix("<svg")?.chars().next()?;
    (svg.is_whitespace() || matches!(svg, '>' | '/')).then_some("image/svg+xml")
}

fn read_image(path: &Path) -> Result<(&'static str, Vec<u8>)> {
    let bytes = std::fs::read(path)
        .map_err(|error| SemanticError::Image(format!("Failed to read {}: {error}", path.display())))?;
    let mime = image_mime(&bytes).ok_or_else(|| SemanticError::Image("File is not a valid image.".into()))?;
    Ok((mime, bytes))
}

pub async fn fetch_image(source: &str) -> Result<Vec<u8>> {
    match ImageSource::detect(source) {
        ImageSource::Encoded { bytes, .. } => Ok(bytes),
        ImageSource::File(path) => Ok(read_image(path)?.1),
        ImageSource::Url(url) => {
            let client = reqwest::Client::builder()
                .timeout(Duration::from_secs(30))
                .user_agent("Sigmie/1.0")
                .build()?;
            let bytes = client.get(url).send().await?.error_for_status()?.bytes().await?;
            image_mime(&bytes).ok_or_else(|| SemanticError::Image("URL does not point to a valid image.".into()))?;
            Ok(bytes.to_vec())
        }
        ImageSource::Text(_) => Err(SemanticError::Image(
            "Expected an image URL, data URI, base64 string, or file path.".into(),
        )),
    }
}

pub fn resize_image(bytes: &[u8], max_dimension: u32) -> Result<Vec<u8>> {
    if max_dimension == 0 {
        return Err(SemanticError::Configuration("Image size must be positive.".into()));
    }
    let decode_error = |error: image::ImageError| SemanticError::Image(error.to_string());
    let image = ImageReader::with_format(Cursor::new(bytes), image::guess_format(bytes).map_err(decode_error)?)
        .decode()
        .map_err(decode_error)?;
    let mut rgb = match image {
        DynamicImage::ImageRgb8(rgb) => rgb,
        image => {
            let rgba = image.to_rgba8();
            image::RgbImage::from_fn(rgba.width(), rgba.height(), |x, y| {
                let [r, g, b, a] = rgba.get_pixel(x, y).0;
                let blend =
                    |channel: u8| ((u32::from(channel) * u32::from(a) + 255 * u32::from(255 - a) + 127) / 255) as u8;
                image::Rgb([blend(r), blend(g), blend(b)])
            })
        }
    };
    let (width, height) = rgb.dimensions();
    let long_side = width.max(height);
    if long_side > max_dimension {
        let scaled = |side: u32| ((u64::from(side) * u64::from(max_dimension) / u64::from(long_side)) as u32).max(1);
        rgb = image::imageops::resize(&rgb, scaled(width), scaled(height), FilterType::Triangle);
    }
    if rgb.width() > 65_500 || rgb.height() > 65_500 {
        return Err(SemanticError::Image("Image dimensions exceed the JPEG limit.".into()));
    }
    let mut jpeg = Vec::new();
    JpegEncoder::new_with_quality(&mut jpeg, 60)
        .encode_image(&rgb)
        .map_err(decode_error)?;
    Ok(jpeg)
}

pub async fn process_image(source: &str, max_dimension: u32) -> Result<String> {
    let bytes = fetch_image(source).await?;
    let mut encoded = general_purpose::STANDARD.encode(resize_image(&bytes, max_dimension)?);
    if encoded.len() > 100_000 {
        encoded = general_purpose::STANDARD.encode(resize_image(&bytes, 128)?);
    }
    Ok(encoded)
}
