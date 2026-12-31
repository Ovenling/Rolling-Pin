//! AVIF still images, including an alpha auxiliary item and grid images.
use super::{Bitmap, MAX_DIMENSION, MAX_INPUT_BYTES, rgba_len};
use image::{DynamicImage, RgbaImage, metadata::Orientation};
use std::{
    ffi::{c_int, c_void},
    ptr::NonNull,
};

#[repr(C)]
#[derive(Default)]
struct ImageInfo {
    width: u32,
    height: u32,
    crop_x: u32,
    crop_y: u32,
    crop_width: u32,
    crop_height: u32,
    rotation: u8,
    mirror: u8,
}

unsafe extern "C" {
    fn rolling_pin_avif_matches(bytes: *const u8, size: usize) -> c_int;
    fn rolling_pin_avif_open(
        bytes: *const u8,
        size: usize,
        max_pixels: u32,
        max_dimension: u32,
        info: *mut ImageInfo,
    ) -> *mut c_void;
    fn rolling_pin_avif_rgba(decoder: *mut c_void, pixels: *mut u8, size: usize) -> c_int;
    fn avifDecoderDestroy(decoder: *mut c_void);
}

struct Decoder(NonNull<c_void>);

impl Drop for Decoder {
    fn drop(&mut self) {
        // SAFETY: The handle is owned by this guard and is destroyed once.
        unsafe { avifDecoderDestroy(self.0.as_ptr()) };
    }
}

pub(super) fn recognizes(bytes: &[u8]) -> bool {
    // SAFETY: The probe reads only the supplied slice during the call.
    unsafe { rolling_pin_avif_matches(bytes.as_ptr(), bytes.len()) != 0 }
}

pub(super) fn decode<D: super::Destination>(
    bytes: &[u8],
    max_pixels: u64,
    dest: &mut D,
) -> Result<D::Image, D::Error> {
    let max_pixels = max_pixels.min(MAX_INPUT_BYTES / 4);
    if max_pixels == 0 || bytes.len() as u64 > MAX_INPUT_BYTES {
        return Err("AVIF exceeds the image budget".to_owned().into());
    }
    let mut info = ImageInfo::default();
    // SAFETY: The decoder borrows bytes until its guard drops within this
    // function. The shim writes one ImageInfo on success.
    let decoder = unsafe {
        rolling_pin_avif_open(
            bytes.as_ptr(),
            bytes.len(),
            max_pixels as u32,
            MAX_DIMENSION,
            &mut info,
        )
    };
    let decoder = Decoder(NonNull::new(decoder).ok_or_else(|| "Invalid AVIF".to_owned())?);
    let scratch = rgba_len(info.width, info.height, max_pixels)?;
    dest.reserve(info.width, info.height, scratch as u64)?;
    let mut rgba = vec![0; scratch];
    // SAFETY: The decoder is live and the shim checks the writable slice
    // length against the decoded dimensions before writing RGBA pixels.
    if unsafe { rolling_pin_avif_rgba(decoder.0.as_ptr(), rgba.as_mut_ptr(), rgba.len()) } == 0 {
        return Err("Invalid AVIF".to_owned().into());
    }
    drop(decoder);
    let rgba = RgbaImage::from_raw(info.width, info.height, rgba)
        .ok_or_else(|| "Invalid AVIF pixel buffer".to_owned())?;
    let mut image = DynamicImage::ImageRgba8(rgba);
    if (info.width, info.height) != (info.crop_width, info.crop_height) {
        image = image.crop_imm(info.crop_x, info.crop_y, info.crop_width, info.crop_height);
    }
    // The container specifies crop, counterclockwise rotation, then mirroring.
    let orientation = match (info.rotation, info.mirror) {
        (0, 0) => Orientation::NoTransforms,
        (1, 0) => Orientation::Rotate270,
        (2, 0) => Orientation::Rotate180,
        (3, 0) => Orientation::Rotate90,
        (0, 1) | (2, 2) => Orientation::FlipVertical,
        (0, 2) | (2, 1) => Orientation::FlipHorizontal,
        (1, 1) | (3, 2) => Orientation::Rotate90FlipH,
        (1, 2) | (3, 1) => Orientation::Rotate270FlipH,
        _ => return Err("Invalid AVIF".to_owned().into()),
    };
    image.apply_orientation(orientation);
    dest.store(Bitmap {
        width: image.width(),
        height: image.height(),
        rgba: image.into_rgba8().into_raw(),
    })
}

#[cfg(test)]
mod tests {
    use super::super::decode;
    use super::recognizes;
    const RED: &[u8] = include_bytes!("../../rolling-pin/tests/fixtures/image-formats/red.avif");
    const ALPHA: &[u8] =
        include_bytes!("../../rolling-pin/tests/fixtures/image-formats/alpha-10bit.avif");

    #[test]
    fn avif_is_sniffed_and_bounded() {
        assert!(recognizes(RED));
        let bitmap = decode(RED, 64 * 48).unwrap();
        assert_eq!((bitmap.width, bitmap.height), (64, 48));
        let pixel = &bitmap.rgba[..4];
        assert!(
            pixel[0] >= 245 && pixel[1] < 10 && pixel[2] < 10 && pixel[3] == 255,
            "{pixel:?}"
        );
        for bytes in [RED, ALPHA] {
            assert!(decode(bytes, 64 * 48 - 1).is_err());
            assert!(decode(bytes, 0).is_err());
            assert!(decode(&bytes[..24], 64 * 48).is_err());
        }
        assert!(recognizes(b"\0\0\0\x14ftypmif1\0\0\0\0avif"));
        assert!(recognizes(b"\0\0\0\x10ftypavis\0\0\0\0"));
        assert!(!recognizes(b"\0\0\0\x10ftypheic\0\0\0\0avif"));
    }

    #[test]
    fn high_bit_depth_avif_preserves_straight_alpha_and_colors() {
        let image = decode(ALPHA, 64 * 48).unwrap();
        assert_eq!((image.width, image.height), (64, 48));
        for (x, expected) in [(5, [39, 101, 230, 128]), (46, [230, 98, 37, 255])] {
            let i = (64 * 10 + x) * 4;
            let pixel = &image.rgba[i..i + 4];
            assert!(
                pixel.iter().zip(expected).all(|(a, b)| a.abs_diff(b) <= 5),
                "{pixel:?}"
            );
        }
    }
}
