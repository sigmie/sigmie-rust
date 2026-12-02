use std::ffi::{c_int, c_void};
use std::io::Cursor;
use std::ptr::{self, NonNull};

use image::{ImageFormat, ImageReader};

use super::{Result, SemanticError, animated_webp, gif_frame_offset, invalid_image, resized_dimensions, wbmp_bitmap};

const MAX_INPUT_BYTES: usize = 64 * 1024 * 1024;
// Source and destination plus decoder buffers can occupy several bytes per pixel.
const MAX_PIXELS: u32 = 32 * 1024 * 1024;

type Decoder = unsafe extern "C" fn(c_int, *mut c_void) -> *mut c_void;

unsafe extern "C" {
    fn gdImageCreateFromAvifPtr(length: c_int, data: *mut c_void) -> *mut c_void;
    fn gdImageCreateFromBmpPtr(length: c_int, data: *mut c_void) -> *mut c_void;
    fn gdImageCreateFromGifPtr(length: c_int, data: *mut c_void) -> *mut c_void;
    fn gdImageCreateFromJpegPtr(length: c_int, data: *mut c_void) -> *mut c_void;
    fn gdImageCreateFromPngPtr(length: c_int, data: *mut c_void) -> *mut c_void;
    fn gdImageCreateFromWBMPPtr(length: c_int, data: *mut c_void) -> *mut c_void;
    fn gdImageCreateFromWebpPtr(length: c_int, data: *mut c_void) -> *mut c_void;
    fn gdFree(data: *mut c_void);

    fn sigmie_avif_is_compatible(data: *const u8, length: usize) -> c_int;
    fn sigmie_avif_dimensions(
        data: *const u8,
        length: usize,
        max_pixels: u32,
        width: *mut u32,
        height: *mut u32,
    ) -> c_int;
    fn sigmie_gd_resize(
        decode: Decoder,
        data: *const u8,
        length: c_int,
        source_width: c_int,
        source_height: c_int,
        width: c_int,
        height: c_int,
        jpeg: *mut *mut c_void,
    ) -> c_int;
}

struct Jpeg(NonNull<c_void>);

impl Drop for Jpeg {
    fn drop(&mut self) {
        // SAFETY: gdImageJpegPtr transferred ownership of the buffer to us.
        unsafe { gdFree(self.0.as_ptr()) };
    }
}

pub(super) fn is_avif(bytes: &[u8]) -> bool {
    // SAFETY: libavif reads the buffer only during this call.
    bytes.get(4..8) == Some(b"ftyp") && unsafe { sigmie_avif_is_compatible(bytes.as_ptr(), bytes.len()) != 0 }
}

pub(super) fn resize(bytes: &[u8], max_dimension: u32) -> Result<Vec<u8>> {
    if bytes.len() < 12 {
        return Err(invalid_image());
    }
    if bytes.len() > MAX_INPUT_BYTES {
        return Err(SemanticError::Image("Image input exceeds 64 MiB.".into()));
    }

    // Check dimensions before GD allocates pixel buffers. GD2 is disabled on the reference build.
    let (decode, (source_width, source_height)) = decoder(bytes).ok_or_else(invalid_image)?;
    if source_width == 0 || source_height == 0 {
        return Err(invalid_image());
    }
    if u64::from(source_width) * u64::from(source_height) > u64::from(MAX_PIXELS) {
        return Err(SemanticError::Image("Image exceeds the GD pixel limit.".into()));
    }
    let (width, height) = resized_dimensions(source_width, source_height, max_dimension)?;
    let mut output = ptr::null_mut();
    // SAFETY: The input and output slot are valid for the call. The selected decoder
    // borrows the input. All sizes fit in c_int after the input, pixel, and JPEG checks.
    let size = unsafe {
        sigmie_gd_resize(
            decode,
            bytes.as_ptr(),
            bytes.len() as c_int,
            source_width as c_int,
            source_height as c_int,
            width as c_int,
            height as c_int,
            &mut output,
        )
    };
    let output = Jpeg(NonNull::new(output).ok_or_else(invalid_image)?);
    let size = usize::try_from(size)
        .ok()
        .filter(|&size| size > 0)
        .ok_or_else(invalid_image)?;
    let mut jpeg = Vec::new();
    jpeg.try_reserve_exact(size)
        .map_err(|error| SemanticError::Image(error.to_string()))?;
    // SAFETY: The GD buffer contains size initialized bytes and lives until output is dropped.
    jpeg.extend_from_slice(unsafe { std::slice::from_raw_parts(output.0.as_ptr().cast::<u8>(), size) });
    Ok(jpeg)
}

fn decoder(bytes: &[u8]) -> Option<(Decoder, (u32, u32))> {
    let format = image::guess_format(bytes).ok();
    let decode: Decoder = match format {
        Some(ImageFormat::Bmp) => gdImageCreateFromBmpPtr,
        Some(ImageFormat::Jpeg) => gdImageCreateFromJpegPtr,
        Some(ImageFormat::Png) => gdImageCreateFromPngPtr,
        Some(ImageFormat::WebP) if !animated_webp(bytes) => gdImageCreateFromWebpPtr,
        Some(ImageFormat::Gif) => {
            let offset = gif_frame_offset(bytes)?;
            let [w0, w1, h0, h1] = *bytes.get(offset + 5..offset + 9)? else {
                return None;
            };
            let width = u16::from_le_bytes([w0, w1]).into();
            let height = u16::from_le_bytes([h0, h1]).into();
            return Some((gdImageCreateFromGifPtr, (width, height)));
        }
        _ if is_avif(bytes) => {
            let (mut width, mut height) = (0, 0);
            // SAFETY: The input and both dimension outputs are valid for the call.
            let ok =
                unsafe { sigmie_avif_dimensions(bytes.as_ptr(), bytes.len(), MAX_PIXELS, &mut width, &mut height) };
            return (ok != 0).then_some((gdImageCreateFromAvifPtr, (width, height)));
        }
        _ if bytes.first() == Some(&0) => {
            let (width, height, _) = wbmp_bitmap(bytes)?;
            return Some((gdImageCreateFromWBMPPtr, (width, height)));
        }
        _ => return None,
    };
    let dimensions = ImageReader::with_format(Cursor::new(bytes), format?)
        .into_dimensions()
        .ok()?;
    Some((decode, dimensions))
}
