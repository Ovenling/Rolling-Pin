//! Image codecs shared by the Linux and Windows presenters. All pixels are straight-alpha RGBA8.
#[allow(unsafe_code)] // Confine the libavif FFI to its safe wrapper.
mod avif;
mod jpeg_xl;
mod mime;
mod svg;

use image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader, Limits};
use jxl::api::{JxlSignature, check_signature};
pub use mime::supports_mime;
use std::io::{BufRead, BufReader, Cursor, Read, Seek, SeekFrom, Write};

pub const MAX_INPUT_BYTES: u64 = 512 * 1024 * 1024;
const MAX_DIMENSION: u32 = 65_535;

#[derive(Debug)]
pub struct Bitmap {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

fn rgba_len(width: u32, height: u32, max_pixels: u64) -> Result<usize, String> {
    let pixels = u64::from(width) * u64::from(height);
    if width == 0
        || height == 0
        || width > MAX_DIMENSION
        || height > MAX_DIMENSION
        || pixels > max_pixels.min(MAX_INPUT_BYTES / 4)
    {
        return Err(format!(
            "Pin image dimensions {width}×{height} exceed the allowed range"
        ));
    }
    usize::try_from(pixels * 4).map_err(|error| error.to_string())
}

fn limits() -> Limits {
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_DIMENSION);
    limits.max_image_height = Some(MAX_DIMENSION);
    limits.max_alloc = Some(MAX_INPUT_BYTES);
    limits
}

/// A presenter reserves the peak allocation before decoding. Codecs that
/// accept a destination buffer can write directly to protected Linux storage.
pub trait Destination {
    type Image;
    type Error: From<String>;

    fn checkpoint(&self) -> Result<(), Self::Error> {
        Ok(())
    }
    /// Account for codecs that retain the entire encoded file during decode.
    fn reserve_input(&mut self, _bytes: u64) -> Result<(), Self::Error> {
        Ok(())
    }
    fn reserve(&mut self, width: u32, height: u32, scratch: u64) -> Result<(), Self::Error>;
    fn allocate(&mut self, width: u32, height: u32) -> Result<Self::Image, Self::Error>;
    fn pixels(image: &mut Self::Image) -> &mut [u8];
    fn store(&mut self, image: Bitmap) -> Result<Self::Image, Self::Error>;
}

struct Heap;

impl Destination for Heap {
    type Image = Bitmap;
    type Error = String;

    fn reserve(&mut self, _: u32, _: u32, _: u64) -> Result<(), String> {
        Ok(())
    }
    fn allocate(&mut self, width: u32, height: u32) -> Result<Bitmap, String> {
        Ok(Bitmap {
            width,
            height,
            rgba: vec![0; rgba_len(width, height, u64::MAX)?],
        })
    }
    fn pixels(image: &mut Bitmap) -> &mut [u8] {
        &mut image.rgba
    }
    fn store(&mut self, image: Bitmap) -> Result<Bitmap, String> {
        Ok(image)
    }
}

enum Format {
    JpegXl,
    Avif,
    Svg,
    Raster(ImageFormat),
}

fn detect(bytes: &[u8]) -> Result<Format, String> {
    if matches!(
        check_signature(bytes),
        JxlSignature::Codestream | JxlSignature::Container
    ) {
        return Ok(Format::JpegXl);
    }
    if avif::recognizes(bytes) {
        return Ok(Format::Avif);
    }
    // Neither non-AVIF ISO containers nor cursor directories are TGA files.
    if bytes.get(4..8) == Some(b"ftyp") || matches!(bytes, [0, 0, 2, 0, 1..=255, 0, ..]) {
        return Err("Unsupported image format".into());
    }
    match image::guess_format(bytes) {
        Ok(
            format @ (ImageFormat::Png
            | ImageFormat::Jpeg
            | ImageFormat::WebP
            | ImageFormat::Gif
            | ImageFormat::Bmp
            | ImageFormat::Tiff
            | ImageFormat::Ico
            | ImageFormat::Pnm
            | ImageFormat::Tga
            | ImageFormat::Qoi),
        ) => Ok(Format::Raster(format)),
        Err(_)
            if bytes
                .strip_prefix(b"\xef\xbb\xbf")
                .unwrap_or(bytes)
                .trim_ascii_start()
                .starts_with(b"<") =>
        {
            Ok(Format::Svg)
        }
        // TGA has no fixed magic. Check palette, type and depth.
        Err(_)
            if matches!(bytes, [_, 0..=1, 1..=3 | 9..=11, ..])
                && matches!(bytes.get(16), Some(8 | 15 | 16 | 24 | 32)) =>
        {
            Ok(Format::Raster(ImageFormat::Tga))
        }
        _ => Err("Unsupported or unrecognized image".into()),
    }
}

/// Decode an in-memory source, borrowing the input even for whole-file codecs.
pub fn decode(mut bytes: &[u8], max_pixels: u64) -> Result<Bitmap, String> {
    if bytes.is_empty() || bytes.len() as u64 > MAX_INPUT_BYTES {
        return Err("Empty or oversized image input".into());
    }
    match detect(bytes)? {
        Format::Avif => avif::decode(bytes, max_pixels, &mut Heap),
        Format::Svg => svg::decode(bytes, max_pixels, &mut Heap),
        Format::JpegXl => jpeg_xl::decode(&mut bytes, max_pixels, &mut Heap),
        Format::Raster(format) => read_raster(Cursor::new(bytes), format, max_pixels, &mut Heap),
    }
}

/// Stream from a bounded file. Only SVG and AVIF require a contiguous source.
pub fn decode_reader<R: Read + Seek, D: Destination>(
    mut input: BufReader<R>,
    max_pixels: u64,
    dest: &mut D,
) -> Result<D::Image, D::Error> {
    dest.checkpoint()?;
    let format = detect(input.fill_buf().map_err(|e| e.to_string())?)?;
    // The JPEG decoder buffers its input internally. AVIF and SVG take slices.
    let mut length = 0;
    if matches!(
        format,
        Format::Avif | Format::Svg | Format::Raster(ImageFormat::Jpeg)
    ) {
        let size = input.seek(SeekFrom::End(0)).map_err(|e| e.to_string())?;
        let limit = if matches!(format, Format::Svg) {
            svg::MAX_SVG_BYTES as u64
        } else {
            MAX_INPUT_BYTES
        };
        if size > limit {
            return Err("Encoded image exceeds the byte limit".to_owned().into());
        }
        dest.reserve_input(size)?;
        length = usize::try_from(size).map_err(|e| e.to_string())?;
        input.rewind().map_err(|e| e.to_string())?;
    }
    match format {
        Format::JpegXl => jpeg_xl::decode(&mut input, max_pixels, dest),
        Format::Raster(format) => read_raster(input, format, max_pixels, dest),
        Format::Avif | Format::Svg => {
            let mut bytes = vec![0; length];
            input.read_exact(&mut bytes).map_err(|e| e.to_string())?;
            dest.checkpoint()?;
            if matches!(format, Format::Avif) {
                avif::decode(&bytes, max_pixels, dest)
            } else {
                svg::decode(&bytes, max_pixels, dest)
            }
        }
    }
}

fn read_raster<R: BufRead + Seek, D: Destination>(
    input: R,
    format: ImageFormat,
    max_pixels: u64,
    dest: &mut D,
) -> Result<D::Image, D::Error> {
    let mut reader = ImageReader::with_format(input, format);
    reader.limits(limits());
    let decoder = reader.into_decoder().map_err(|error| error.to_string())?;
    raster(decoder, max_pixels, dest)
}

fn raster<D: Destination>(
    mut decoder: impl ImageDecoder,
    max_pixels: u64,
    dest: &mut D,
) -> Result<D::Image, D::Error> {
    let (width, height) = decoder.dimensions();
    let bytes = rgba_len(width, height, max_pixels)? as u64;
    if decoder.total_bytes() > MAX_INPUT_BYTES {
        return Err("Decoded image exceeds the byte limit".to_owned().into());
    }
    let orientation = decoder.orientation().map_err(|error| error.to_string())?;
    let color = decoder.color_type();
    if matches!(
        color,
        image::ColorType::Rgba8
            | image::ColorType::Rgb8
            | image::ColorType::L8
            | image::ColorType::La8
    ) && orientation == image::metadata::Orientation::NoTransforms
    {
        dest.reserve(width, height, 0)?;
        let mut out = dest.allocate(width, height)?;
        let rgba = D::pixels(&mut out);
        let channels = usize::from(color.channel_count());
        let count = rgba.len() / 4;
        decoder
            .read_image(&mut rgba[..count * channels])
            .map_err(|e| e.to_string())?;
        dest.checkpoint()?;
        // Decode packed samples into the beginning of the final allocation.
        // Expand backwards so no write overlaps an unread pixel.
        if channels < 4 {
            for i in (0..count).rev() {
                let src = &rgba[i * channels..][..channels];
                let pixel = match *src {
                    [r, g, b] => [r, g, b, 255],
                    [l, a] => [l, l, l, a],
                    [l] => [l, l, l, 255],
                    _ => unreachable!(),
                };
                rgba[i * 4..][..4].copy_from_slice(&pixel);
            }
            dest.checkpoint()?;
        }
        return Ok(out);
    }
    dest.reserve(width, height, bytes.max(decoder.total_bytes()))?;
    let mut image = DynamicImage::from_decoder(decoder).map_err(|error| error.to_string())?;
    dest.checkpoint()?;
    image.apply_orientation(orientation);
    dest.store(Bitmap {
        width: image.width(),
        height: image.height(),
        rgba: image.into_rgba8().into_raw(),
    })
}

/// Read a packed Windows clipboard bitmap without a BMP file header.
pub fn decode_dib(bytes: &[u8], max_pixels: u64) -> Result<Bitmap, String> {
    let mut decoder = image::codecs::bmp::BmpDecoder::new_without_file_header(Cursor::new(bytes))
        .map_err(|e| e.to_string())?;
    decoder.set_limits(limits()).map_err(|e| e.to_string())?;
    raster(decoder, max_pixels, &mut Heap)
}

pub fn write_png(output: impl Write, image: &Bitmap) -> Result<(), String> {
    if rgba_len(image.width, image.height, u64::MAX)? != image.rgba.len() {
        return Err("Pin has an invalid pixel buffer".into());
    }
    let mut encoder = png::Encoder::new(output, image.width, image.height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.set_compression(png::Compression::Fast);
    let mut writer = encoder.write_header().map_err(|error| error.to_string())?;
    writer
        .write_image_data(&image.rgba)
        .map_err(|error| error.to_string())?;
    writer.finish().map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn removed_formats_are_not_mistaken_for_rasters() {
        for bytes in [
            &include_bytes!("../../rolling-pin/tests/fixtures/image-formats/red.heic")[..],
            b"icns\0\0\0\x08",
            b"\0\0\x02\0\x01\0\x10\x10\0\0\0\0\0\0\0\0\x10\0",
            b"#define test_width 1\n#define test_height 1\nstatic char test_bits[] = {0x00};",
            b"/* XPM */\nstatic char *p[] = {\"1 1 1 1\",\"X c red\",\"X\"};",
            b"\0\0\0\x10idsc\0\0\0\x08idat",
        ] {
            assert!(detect(bytes).is_err());
        }
    }

    #[test]
    fn memory_and_streaming_paths_agree_for_all_raster_codecs() {
        let source =
            DynamicImage::ImageRgb8(image::RgbImage::from_pixel(8, 6, image::Rgb([220, 60, 10])));
        for format in [
            ImageFormat::Png,
            ImageFormat::Jpeg,
            ImageFormat::WebP,
            ImageFormat::Gif,
            ImageFormat::Bmp,
            ImageFormat::Tiff,
            ImageFormat::Ico,
            ImageFormat::Pnm,
            ImageFormat::Tga,
            ImageFormat::Qoi,
        ] {
            let mut encoded = Cursor::new(Vec::new());
            // ICO's embedded PNG requires an alpha channel.
            let sample = if format == ImageFormat::Ico {
                DynamicImage::ImageRgba8(source.to_rgba8())
            } else {
                source.clone()
            };
            sample
                .write_to(&mut encoded, format)
                .unwrap_or_else(|e| panic!("{format:?}: {e}"));
            let bytes = encoded.into_inner();
            let bitmap = decode(&bytes, 48).unwrap_or_else(|e| panic!("{format:?}: {e}"));
            let stream = decode_reader(BufReader::new(Cursor::new(&bytes)), 48, &mut Heap)
                .unwrap_or_else(|e| panic!("{format:?}: {e}"));
            assert_eq!((bitmap.width, bitmap.height), (8, 6), "{format:?}");
            assert_eq!(stream.rgba, bitmap.rgba, "{format:?}");
            assert!(bitmap.rgba[0] > 200 && bitmap.rgba[2] < 30, "{format:?}");
            assert!(decode(&bytes, 47).is_err(), "{format:?}");
        }
    }

    #[test]
    fn uncompressed_truecolor_tga_still_decodes() {
        let data = [
            0, 0, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 1, 0, 24, 32, 3, 2, 1,
        ];
        assert_eq!(decode(&data, 1).unwrap().rgba, [1, 2, 3, 255]);
    }

    #[test]
    fn png_preserves_original_alpha_and_enforces_pixel_limit() {
        let image = Bitmap {
            width: 2,
            height: 1,
            rgba: vec![200, 10, 33, 12, 12, 20, 30, 0],
        };
        let mut png = Vec::new();
        write_png(&mut png, &image).unwrap();
        assert_eq!(decode(&png, 2).unwrap().rgba, image.rgba);
        assert!(decode(&png, 1).is_err());
        assert!(decode(&png[..12], 2).is_err());
        assert!(decode(&[], 2).is_err());
        assert!(rgba_len(u32::MAX, u32::MAX, u64::MAX).is_err());
    }

    #[test]
    fn svg_unpremultiplies_alpha_and_checks_size_before_rendering() {
        let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" width="4" height="2"><rect width="4" height="2" fill="red" opacity="0.5"/></svg>"#;
        assert!(decode(svg, 7).is_err());
        let bitmap = decode(svg, 8).unwrap();
        assert_eq!((bitmap.width, bitmap.height), (4, 2));
        assert_eq!(bitmap.rgba[..3], [255, 0, 0]);
        assert!((127..=128).contains(&bitmap.rgba[3]));
    }
}
