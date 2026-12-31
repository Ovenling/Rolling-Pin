//! Decode the first complete frame to unpremultiplied sRGB.

use super::{MAX_DIMENSION, MAX_INPUT_BYTES, rgba_len};
use jxl::api::{
    AlphaMode, Event, JxlColorEncoding, JxlColorProfile, JxlDecoder, JxlDecoderOptions,
    JxlOutputBuffer, JxlPixelFormat, ProfileLevel,
};
use moxcms::{ColorProfile, DataColorSpace, Layout, TransformOptions};

pub(super) fn decode<D: super::Destination>(
    input: &mut impl jxl::api::JxlBitstreamInput,
    max_pixels: u64,
    dest: &mut D,
) -> Result<D::Image, D::Error> {
    let mut options = JxlDecoderOptions::default();
    options.alpha_mode = AlphaMode::Unpremultiplied;
    options.max_profile_level = ProfileLevel::Main10;
    // The decoder counts extra channels and pads narrow rows to 16 pixels.
    let padded = max_pixels
        .min(MAX_INPUT_BYTES / 4)
        .max(16 * u64::from(MAX_DIMENSION));
    options.sample_limit = Some(usize::try_from(padded * 8 + 1).map_err(|e| e.to_string())?);
    let mut decoder = JxlDecoder::new(options);
    if decoder
        .process(input, None, None)
        .map_err(|e| e.to_string())?
        != Event::BasicInfo
    {
        return Err("Incomplete JPEG XL header".to_owned().into());
    }
    let info = decoder
        .basic_info()
        .ok_or_else(|| "Missing JPEG XL image info".to_owned())?;
    let (columns, rows) = info.size;
    let width = u32::try_from(columns).map_err(|e| e.to_string())?;
    let height = u32::try_from(rows).map_err(|e| e.to_string())?;
    rgba_len(width, height, max_pixels)?;
    dest.reserve(width, height, 0)?;
    decoder
        .set_pixel_format(JxlPixelFormat::rgba8(info.extra_channels.len()))
        .map_err(|e| e.to_string())?;
    let mut image = dest.allocate(width, height)?;
    let rgba = D::pixels(&mut image);
    let mut buffers = [JxlOutputBuffer::new(rgba, rows, columns * 4)];
    loop {
        dest.checkpoint()?;
        match decoder
            .process(input, Some(&mut buffers), None)
            .map_err(|e| e.to_string())?
        {
            Event::FrameHeader => {}
            Event::FrameComplete { .. } => break,
            _ => return Err("Incomplete JPEG XL frame".to_owned().into()),
        }
    }
    let profile = decoder
        .output_color_profile()
        .ok_or_else(|| "Missing JPEG XL color profile".to_owned())?;
    dest.checkpoint()?;
    to_srgb(rgba, profile, dest)?;
    Ok(image)
}

fn to_srgb<D: super::Destination>(
    rgba: &mut [u8],
    profile: &JxlColorProfile,
    dest: &D,
) -> Result<(), D::Error> {
    if [true, false].into_iter().any(|gray| {
        profile.same_color_encoding(&JxlColorProfile::Simple(JxlColorEncoding::srgb(gray)))
    }) {
        return Ok(());
    }
    let icc = profile
        .try_as_icc()
        .ok_or_else(|| "Unsupported JPEG XL color encoding".to_owned())?;
    let source = ColorProfile::new_from_slice(&icc).map_err(|e| e.to_string())?;
    let layout = match source.color_space {
        DataColorSpace::Rgb => Layout::Rgba,
        DataColorSpace::Gray => Layout::Gray,
        _ => return Err("Unsupported JPEG XL color profile".to_owned().into()),
    };
    let transform = source
        .create_transform_8bit(
            layout,
            &ColorProfile::new_srgb(),
            Layout::Rgb,
            TransformOptions::default(),
        )
        .map_err(|e| e.to_string())?;
    let mut gray = [0; 1024];
    let mut rgb = [0; 1024 * 3];
    for chunk in rgba.chunks_mut(1024 * 4) {
        dest.checkpoint()?;
        let pixels = chunk.len() / 4;
        let samples = if layout == Layout::Gray {
            for (sample, pixel) in gray.iter_mut().zip(chunk.chunks_exact(4)) {
                *sample = pixel[0];
            }
            &gray[..pixels]
        } else {
            &*chunk
        };
        let converted = &mut rgb[..pixels * 3];
        transform
            .transform(samples, converted)
            .map_err(|e| e.to_string())?;
        for (pixel, color) in chunk.chunks_exact_mut(4).zip(converted.chunks_exact(3)) {
            pixel[..3].copy_from_slice(color);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use crate::decode;

    #[test]
    fn jpeg_xl_first_frame_profiles_and_limits() {
        let animated =
            include_bytes!("../../rolling-pin/tests/fixtures/image-formats/red-blue.jxl");
        let gray = include_bytes!("../../rolling-pin/tests/fixtures/image-formats/gray-alpha.jxl");
        let linear =
            include_bytes!("../../rolling-pin/tests/fixtures/image-formats/linear-srgb.jxl");
        assert!(decode(animated, 64 * 48 - 1).is_err());
        for (data, expected) in [
            (animated.as_slice(), [255u8, 0, 0, 255]),
            (gray.as_slice(), [137, 137, 137, 127]),
            (linear.as_slice(), [137, 188, 225, 255]),
        ] {
            let image = decode(data, 64 * 48).unwrap();
            assert!(
                image.rgba[..4]
                    .iter()
                    .zip(expected)
                    .all(|(actual, channel)| actual.abs_diff(channel) <= 1)
            );
        }
    }
}
