use rolling_pin_shared_memory::SharedPixels;
use std::fmt;
use std::os::fd::{AsFd, BorrowedFd};

#[cfg(target_os = "linux")]
use memmap2::Advice;
use memmap2::MmapMut;
use rolling_pin_core::protected_mapping_allocation_bytes;
use thiserror::Error;

/// Checked, tightly packed, unpremultiplied sRGB RGBA8 pixels.
///
/// Owned pixels use a protected anonymous mapping when allocation succeeds.
/// A resource-starved heap fallback is still wiped on release, but cannot be
/// marked `MADV_DONTDUMP` through safe Rust APIs. Shared capture storage is
/// permanently sealed and cannot be wiped; mutable access detaches a private copy.
pub struct Image {
    width: u32,
    height: u32,
    pixels: SensitivePixels,
    known_opaque: bool,
}

impl fmt::Debug for Image {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Image")
            .field("width", &self.width)
            .field("height", &self.height)
            .field("allocation_bytes", &self.allocation_bytes())
            .field("dump_excluded", &self.pixels.dump_excluded())
            .finish_non_exhaustive()
    }
}

impl Clone for Image {
    fn clone(&self) -> Self {
        Self {
            width: self.width,
            height: self.height,
            pixels: SensitivePixels::from_slice(self.as_rgba()),
            known_opaque: self.known_opaque,
        }
    }
}

impl PartialEq for Image {
    fn eq(&self, other: &Self) -> bool {
        self.width == other.width
            && self.height == other.height
            && self.as_rgba() == other.as_rgba()
    }
}

impl Eq for Image {}

impl Image {
    /// Retains an immutable shared RGBA frame without copying its pixels.
    ///
    /// # Errors
    /// Rejects empty/overflowing dimensions or a mismatched buffer length.
    pub fn from_shared_rgba(
        width: u32,
        height: u32,
        pixels: SharedPixels,
    ) -> Result<Self, ImageError> {
        Self::from_shared_rgba_with_opacity(width, height, pixels, false)
    }

    /// Retains immutable pixels with opacity metadata from their producer.
    /// `known_opaque` must only be true when the producer guarantees every alpha
    /// byte is 255. This constructor does not scan or change the pixel bytes.
    ///
    /// # Errors
    /// Rejects empty/overflowing dimensions or a mismatched buffer length.
    pub fn from_shared_rgba_with_opacity(
        width: u32,
        height: u32,
        pixels: SharedPixels,
        known_opaque: bool,
    ) -> Result<Self, ImageError> {
        let expected = checked_len(width, height)?;
        if pixels.as_ref().len() != expected {
            return Err(ImageError::Length {
                expected,
                actual: pixels.as_ref().len(),
            });
        }
        Ok(Self {
            width,
            height,
            pixels: SensitivePixels::Shared(pixels),
            known_opaque,
        })
    }

    /// Descriptor for the exact immutable pixels, if this image has shared storage.
    pub fn shared_frame_fd(&self) -> Option<BorrowedFd<'_>> {
        match &self.pixels {
            SensitivePixels::Shared(pixels) => Some(pixels.as_fd()),
            _ => None,
        }
    }
    /// Allocates a zero-filled, transparent image.
    ///
    /// # Errors
    ///
    /// Returns an error for empty dimensions or an overflowing allocation.
    pub fn transparent(width: u32, height: u32) -> Result<Self, ImageError> {
        let length = checked_len(width, height)?;
        Ok(Self {
            width,
            height,
            pixels: SensitivePixels::zeroed(length),
            known_opaque: false,
        })
    }

    /// Builds an image from tightly packed RGBA8 bytes.
    ///
    /// # Errors
    ///
    /// Returns an error for empty/overflowing dimensions or a byte-length mismatch.
    pub fn from_rgba(width: u32, height: u32, mut pixels: Vec<u8>) -> Result<Self, ImageError> {
        let expected = match checked_len(width, height) {
            Ok(expected) => expected,
            Err(error) => {
                best_effort_wipe(&mut pixels);
                return Err(error);
            }
        };
        if pixels.len() != expected {
            let error = ImageError::Length {
                expected,
                actual: pixels.len(),
            };
            best_effort_wipe(&mut pixels);
            return Err(error);
        }
        Ok(Self {
            width,
            height,
            pixels: SensitivePixels::from_vec(pixels),
            known_opaque: false,
        })
    }

    pub const fn width(&self) -> u32 {
        self.width
    }

    pub const fn height(&self) -> u32 {
        self.height
    }

    pub fn as_rgba(&self) -> &[u8] {
        self.pixels.as_slice()
    }

    /// Whether the immutable producer guaranteed fully opaque pixels.
    pub const fn known_opaque(&self) -> bool {
        self.known_opaque
    }

    pub fn as_rgba_mut(&mut self) -> &mut [u8] {
        self.known_opaque = false;
        self.pixels.as_mut_slice()
    }

    /// Bytes retained by the backing allocation, including unused heap-fallback capacity.
    #[must_use]
    pub fn allocation_bytes(&self) -> usize {
        self.pixels.allocation_bytes()
    }

    pub fn pixel(&self, x: u32, y: u32) -> Option<[u8; 4]> {
        let offset = self.offset(x, y)?;
        self.as_rgba()[offset..offset + 4].try_into().ok()
    }

    pub fn set_pixel(&mut self, x: u32, y: u32, rgba: [u8; 4]) -> bool {
        let Some(offset) = self.offset(x, y) else {
            return false;
        };
        self.as_rgba_mut()[offset..offset + 4].copy_from_slice(&rgba);
        true
    }

    pub fn zero_transparent_rgb(&mut self) {
        for pixel in self.as_rgba_mut().chunks_exact_mut(4) {
            if pixel[3] == 0 {
                pixel[..3].fill(0);
            }
        }
    }

    fn offset(&self, x: u32, y: u32) -> Option<usize> {
        if x >= self.width || y >= self.height {
            return None;
        }
        usize::try_from(y)
            .ok()?
            .checked_mul(usize::try_from(self.width).ok()?)?
            .checked_add(usize::try_from(x).ok()?)?
            .checked_mul(4)
    }
}

enum SensitivePixels {
    Shared(SharedPixels),
    Mapped {
        bytes: MmapMut,
        logical_len: usize,
        dump_excluded: bool,
    },
    Heap(Vec<u8>),
}

impl SensitivePixels {
    fn zeroed(length: usize) -> Self {
        match protected_mapping(length) {
            Some((bytes, dump_excluded)) => Self::Mapped {
                bytes,
                logical_len: length,
                dump_excluded,
            },
            None => Self::Heap(vec![0; length]),
        }
    }

    fn from_vec(mut source: Vec<u8>) -> Self {
        let Some((mut bytes, dump_excluded)) = protected_mapping(source.len()) else {
            return Self::Heap(source);
        };
        bytes[..source.len()].copy_from_slice(&source);
        best_effort_wipe(&mut source);
        Self::Mapped {
            bytes,
            logical_len: source.len(),
            dump_excluded,
        }
    }

    fn from_slice(source: &[u8]) -> Self {
        let Some((mut bytes, dump_excluded)) = protected_mapping(source.len()) else {
            return Self::Heap(source.to_vec());
        };
        bytes[..source.len()].copy_from_slice(source);
        Self::Mapped {
            bytes,
            logical_len: source.len(),
            dump_excluded,
        }
    }

    fn as_slice(&self) -> &[u8] {
        match self {
            Self::Shared(bytes) => bytes.as_ref(),
            Self::Mapped {
                bytes, logical_len, ..
            } => &bytes[..*logical_len],
            Self::Heap(bytes) => bytes,
        }
    }

    fn as_mut_slice(&mut self) -> &mut [u8] {
        // Mutable work gets its own ordinary allocation; already-exported frame
        // descriptors keep referring to the original sealed pixels.
        if let Self::Shared(bytes) = self {
            *self = Self::from_slice(bytes.as_ref());
        }
        match self {
            Self::Shared(_) => unreachable!("shared pixels detached before mutation"),
            Self::Mapped {
                bytes, logical_len, ..
            } => &mut bytes[..*logical_len],
            Self::Heap(bytes) => bytes,
        }
    }

    fn allocation_bytes(&self) -> usize {
        match self {
            Self::Shared(bytes) => usize::try_from(
                protected_mapping_allocation_bytes(bytes.as_ref().len() as u64)
                    .expect("valid image allocation"),
            )
            .expect("image allocation fits usize"),
            Self::Mapped { bytes, .. } => bytes.len(),
            Self::Heap(bytes) => bytes.capacity(),
        }
    }

    fn dump_excluded(&self) -> bool {
        if let Self::Shared(bytes) = self {
            return bytes.dump_excluded();
        }
        matches!(
            self,
            Self::Mapped {
                dump_excluded: true,
                ..
            }
        )
    }
}

impl Drop for SensitivePixels {
    fn drop(&mut self) {
        // Sealed mappings cannot be wiped. Never detach/copy merely to drop one.
        if !matches!(self, Self::Shared(_)) {
            best_effort_wipe(self.as_mut_slice());
        }
    }
}

fn protected_mapping(length: usize) -> Option<(MmapMut, bool)> {
    let payload_bytes = u64::try_from(length).ok()?;
    let allocation_bytes = protected_mapping_allocation_bytes(payload_bytes)?;
    let allocation_bytes = usize::try_from(allocation_bytes).ok()?;
    let bytes = MmapMut::map_anon(allocation_bytes).ok()?;
    let dump_excluded = exclude_from_core_dumps(&bytes);
    Some((bytes, dump_excluded))
}

#[cfg(target_os = "linux")]
fn exclude_from_core_dumps(bytes: &MmapMut) -> bool {
    // Prevent transparent huge-page promotion so the shared 64 KiB mapping
    // charge remains conservative for the supported base-page sizes.
    let _ = bytes.advise(Advice::NoHugePage);
    bytes.advise(Advice::DontDump).is_ok()
}

#[cfg(not(target_os = "linux"))]
fn exclude_from_core_dumps(_bytes: &MmapMut) -> bool {
    false
}

fn best_effort_wipe(bytes: &mut [u8]) {
    bytes.fill(0);
    // Keep the final zeroed contents observable to the optimizer. This is a
    // best-effort release barrier, not a formal erasure guarantee for swap,
    // allocator copies, kernel buffers, or device memory.
    std::hint::black_box(&*bytes);
}

fn checked_len(width: u32, height: u32) -> Result<usize, ImageError> {
    if width == 0 || height == 0 {
        return Err(ImageError::Empty);
    }
    let bytes = u64::from(width)
        .checked_mul(u64::from(height))
        .and_then(|pixels| pixels.checked_mul(4))
        .ok_or(ImageError::Overflow)?;
    usize::try_from(bytes).map_err(|_| ImageError::Overflow)
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ImageError {
    #[error("image dimensions must be non-zero")]
    Empty,
    #[error("image byte length overflows the address space")]
    Overflow,
    #[error("RGBA byte length is {actual}; expected {expected}")]
    Length { expected: usize, actual: usize },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opacity_metadata_survives_clone_but_not_mutable_access() {
        let mut builder = rolling_pin_shared_memory::FrameBuilder::new(4).unwrap();
        builder.as_mut_slice().copy_from_slice(&[1, 2, 3, 255]);
        let pixels = builder.finish().unwrap();
        let mut image = Image::from_shared_rgba_with_opacity(1, 1, pixels, true).unwrap();
        assert!(image.known_opaque());
        let copy = image.clone();
        assert!(copy.known_opaque());
        image.as_rgba_mut()[3] = 80;
        assert!(!image.known_opaque());
        assert!(copy.known_opaque());
        assert!(
            !Image::from_rgba(1, 1, vec![1, 2, 3, 255])
                .unwrap()
                .known_opaque()
        );
        assert!(!Image::transparent(1, 1).unwrap().known_opaque());
    }

    #[test]
    fn mutating_a_shared_image_does_not_change_published_pixels() {
        let mut builder = rolling_pin_shared_memory::FrameBuilder::new(4).unwrap();
        builder.as_mut_slice().copy_from_slice(&[1, 2, 3, 4]);
        let shared = builder.finish().unwrap();
        // A second image represents an independent reader of the exported fd.
        let reader =
            SharedPixels::from_fd(shared.as_fd().try_clone_to_owned().unwrap(), 4, 4).unwrap();
        let mut image = Image::from_shared_rgba(1, 1, shared).unwrap();
        assert_eq!(image.allocation_bytes(), 65_536);
        assert!(image.shared_frame_fd().is_some());
        assert!(image.clone().shared_frame_fd().is_none());
        image.set_pixel(0, 0, [9; 4]);
        assert!(image.shared_frame_fd().is_none());
        assert_eq!(image.as_rgba(), &[9; 4]);
        drop(image);
        assert_eq!(reader.as_ref(), &[1, 2, 3, 4]);
    }

    #[test]
    fn checked_image_access_never_wraps() {
        let mut image = Image::transparent(2, 2).unwrap();
        assert!(image.set_pixel(1, 1, [1, 2, 3, 4]));
        assert_eq!(image.pixel(1, 1), Some([1, 2, 3, 4]));
        assert!(!image.set_pixel(2, 0, [0; 4]));
        assert_eq!(image.pixel(0, 2), None);
    }

    #[test]
    fn transparent_pixels_cannot_retain_hidden_rgb() {
        let mut image = Image::from_rgba(2, 1, vec![4, 5, 6, 0, 7, 8, 9, 1]).unwrap();
        image.zero_transparent_rgb();
        assert_eq!(image.as_rgba(), &[0, 0, 0, 0, 7, 8, 9, 1]);
    }

    #[test]
    fn release_wipe_overwrites_the_complete_initialized_payload() {
        let mut pixels = SensitivePixels::from_vec(vec![1, 2, 3, 4, 5, 6, 7, 8]);
        best_effort_wipe(pixels.as_mut_slice());
        assert_eq!(pixels.as_slice(), &[0; 8]);
    }

    #[test]
    fn heap_fallback_is_wiped_but_cannot_report_dump_exclusion() {
        let mut pixels = SensitivePixels::Heap(vec![9, 8, 7, 6]);
        assert!(!pixels.dump_excluded());
        best_effort_wipe(pixels.as_mut_slice());
        assert_eq!(pixels.as_slice(), &[0; 4]);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn owned_pixels_use_a_dontdump_mapping_on_linux() {
        let image = Image::from_rgba(1, 1, vec![1, 2, 3, 4]).unwrap();
        assert!(image.pixels.dump_excluded());
        assert_eq!(image.as_rgba(), &[1, 2, 3, 4]);
        assert_eq!(image.allocation_bytes(), 65_536);
    }

    #[test]
    fn cloning_keeps_pixels_protected_without_exposing_them_in_debug_output() {
        let image = Image::from_rgba(1, 1, vec![11, 22, 33, 44]).unwrap();
        let clone = image.clone();
        assert_eq!(clone, image);
        assert!(!format!("{image:?}").contains("11"));
    }
}
