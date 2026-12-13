use image::{codecs::jpeg::JpegEncoder, ImageFormat, ImageReader, Limits};
use std::{borrow::Cow, io::Cursor};

pub const MAX_THUMBNAIL_SOURCE_BYTES: usize = 15_000_000;
pub const KEEP_ORIGINAL_BELOW_BYTES: usize = 1_500_000;
const MAX_COMPRESSED_THUMBNAIL_BYTES: usize = 1_000_000;
const THUMBNAIL_JPEG_QUALITY: u8 = 80;
const MAX_SOURCE_PIXELS: u64 = 24_000_000;

fn thumbnail_format(bytes: &[u8]) -> Option<ImageFormat> {
    match image::guess_format(bytes).ok()? {
        format @ (ImageFormat::Jpeg | ImageFormat::Png | ImageFormat::WebP | ImageFormat::Gif) => {
            Some(format)
        }
        _ => None,
    }
}

pub fn thumbnail_content_type(bytes: &[u8]) -> Option<&'static str> {
    thumbnail_format(bytes).map(|format| format.to_mime_type())
}

pub fn prepare_thumbnail(bytes: &[u8], size: (u32, u32)) -> Option<Cow<'_, [u8]>> {
    if bytes.len() > MAX_THUMBNAIL_SOURCE_BYTES {
        return None;
    }
    let format = thumbnail_format(bytes)?;
    let reader = || ImageReader::with_format(Cursor::new(bytes), format);
    let (width, height) = reader().into_dimensions().ok()?;
    if width == 0 || height == 0 || u64::from(width) * u64::from(height) > MAX_SOURCE_PIXELS {
        return None;
    }
    if bytes.len() < KEEP_ORIGINAL_BELOW_BYTES {
        return Some(Cow::Borrowed(bytes));
    }

    let mut decoder = reader();
    let mut limits = Limits::default();
    limits.max_image_width = Some(width);
    limits.max_image_height = Some(height);
    limits.max_alloc = Some(128 << 20);
    decoder.limits(limits);
    let thumbnail = decoder
        .decode()
        .ok()?
        .thumbnail(width.min(size.0), height.min(size.1))
        .into_rgb8();
    let mut jpeg = Vec::new();
    JpegEncoder::new_with_quality(&mut jpeg, THUMBNAIL_JPEG_QUALITY)
        .encode_image(&thumbnail)
        .ok()?;
    (jpeg.len() <= MAX_COMPRESSED_THUMBNAIL_BYTES).then_some(Cow::Owned(jpeg))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thumbnail_thresholds_preserve_originals_and_limit_jpegs() {
        let raster = image::DynamicImage::new_rgb8(800, 1200);
        let mut png = Cursor::new(Vec::new());
        raster.write_to(&mut png, ImageFormat::Png).unwrap();
        let mut source = png.into_inner();
        let size = (360, 540);

        // Add trailing bytes to exercise the exact byte boundaries with the same raster.
        source.resize(KEEP_ORIGINAL_BELOW_BYTES - 1, 0);
        assert!(
            matches!(prepare_thumbnail(&source, size), Some(Cow::Borrowed(bytes)) if bytes == source)
        );
        assert_eq!(thumbnail_content_type(&source), Some("image/png"));

        let mut expected = Vec::new();
        JpegEncoder::new_with_quality(&mut expected, 80)
            .encode_image(&raster.thumbnail(size.0, size.1).into_rgb8())
            .unwrap();
        for size_in_bytes in [KEEP_ORIGINAL_BELOW_BYTES, MAX_THUMBNAIL_SOURCE_BYTES] {
            source.resize(size_in_bytes, 0);
            let jpeg = prepare_thumbnail(&source, size).unwrap();
            assert!(matches!(jpeg, Cow::Owned(_)));
            assert!(jpeg.len() <= MAX_COMPRESSED_THUMBNAIL_BYTES);
            assert_eq!(thumbnail_content_type(&jpeg), Some("image/jpeg"));
            assert_eq!(jpeg, expected);
        }

        source.push(0);
        assert!(prepare_thumbnail(&source, size).is_none());
        assert!(prepare_thumbnail(b"<html>Not an image</html>", size).is_none());
    }
}
