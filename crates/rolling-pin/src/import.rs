//! Bounded image import into the pin's RGBA storage.
use rolling_pin_core::{
    Config, CoreError, ImageMemoryBudget, ImageMemoryReservation,
    protected_mapping_allocation_bytes,
};
use rolling_pin_image::{Bitmap, Destination};
use rolling_pin_render::{Image, ImageError};
use std::{
    fs::File,
    io::{self, BufReader, Read, Seek, SeekFrom},
    os::unix::fs::OpenOptionsExt,
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
};
use thiserror::Error;

const INPUT_CHUNK_SIZE: usize = 16 * 1024;

#[derive(Debug, Error)]
pub enum ImportError {
    #[error("could not {operation} image: {source}")]
    ImportIo {
        operation: &'static str,
        source: io::Error,
    },
    #[error("could not decode image: {reason}")]
    ImportDecode { reason: String },
    #[error("image import cancelled")]
    Cancelled,
    #[error(transparent)]
    Core(#[from] CoreError),
    #[error(transparent)]
    Image(#[from] ImageError),
}
impl From<rolling_pin_core::MemoryError> for ImportError {
    fn from(error: rolling_pin_core::MemoryError) -> Self {
        Self::Core(error.into())
    }
}
impl From<String> for ImportError {
    fn from(reason: String) -> Self {
        Self::ImportDecode { reason }
    }
}

/// Decodes a local image and reserves its share of the image memory budget.
///
/// # Errors
/// Returns an error if reading or decoding fails or a configured limit is exceeded.
pub fn load_image(
    path: &Path,
    config: &Config,
    budget: &ImageMemoryBudget,
) -> Result<(Image, ImageMemoryReservation), ImportError> {
    load_image_cancellable(path, config, budget, &AtomicBool::new(false))
}

/// Loads an image while observing cancellation during reading and decoding.
///
/// # Errors
/// Returns the same errors as [`load_image`] and fails if cancellation is requested.
pub fn load_image_cancellable(
    path: &Path,
    config: &Config,
    budget: &ImageMemoryBudget,
    cancel: &AtomicBool,
) -> Result<(Image, ImageMemoryReservation), ImportError> {
    let mut output = PinOutput {
        cancel,
        config,
        reservation: budget.try_reserve(0)?,
    };
    output.checkpoint()?;
    let source = Source::open(path, config, cancel)?;
    let reader = BufReader::with_capacity(INPUT_CHUNK_SIZE, source);
    let result =
        rolling_pin_image::decode_reader(reader, config.limits.maximum_image_pixels(), &mut output);
    // Codec libraries may wrap a cancelled file read in a format-specific error.
    output.checkpoint()?;
    let image = result?;
    output
        .reservation
        .try_resize(image.allocation_bytes() as u64)?;
    Ok((image, output.reservation))
}

/// A seekable view over the original file extent. Decoders can rewind for
/// metadata without reading past the limit if the file grows during import.
struct Source<'a> {
    file: File,
    position: u64,
    length: u64,
    cancel: &'a AtomicBool,
}

impl<'a> Source<'a> {
    fn open(path: &Path, config: &Config, cancel: &'a AtomicBool) -> Result<Self, ImportError> {
        let file = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(rustix::fs::OFlags::NONBLOCK.bits().cast_signed())
            .open(path)
            .map_err(|source| ImportError::ImportIo {
                operation: "open",
                source,
            })?;
        let metadata = file.metadata().map_err(|source| ImportError::ImportIo {
            operation: "inspect",
            source,
        })?;
        if !metadata.is_file() {
            return Err(ImportError::ImportDecode {
                reason: "input is not a regular file".to_owned(),
            });
        }
        let length = metadata.len();
        if length == 0 {
            return Err(ImportError::ImportDecode {
                reason: "input is empty".to_owned(),
            });
        }
        let limit = config.limits.maximum_image_memory_bytes();
        if length > limit {
            return Err(CoreError::ResourceLimit {
                resource: "imported_image_bytes",
                required: length,
                limit,
            }
            .into());
        }
        Ok(Self {
            file,
            position: 0,
            length,
            cancel,
        })
    }
}

impl Read for Source<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.cancel.load(Ordering::Acquire) {
            return Err(io::Error::other("image import cancelled"));
        }
        let remaining = self.length.saturating_sub(self.position);
        let size = buf
            .len()
            .min(INPUT_CHUNK_SIZE)
            .min(usize::try_from(remaining).unwrap_or(usize::MAX));
        let n = self.file.read(&mut buf[..size])?;
        self.position += n as u64;
        Ok(n)
    }
}

impl Seek for Source<'_> {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        let pos = match pos {
            SeekFrom::End(delta) => {
                SeekFrom::Start(self.length.checked_add_signed(delta).ok_or_else(|| {
                    io::Error::new(io::ErrorKind::InvalidInput, "invalid image offset")
                })?)
            }
            other => other,
        };
        self.position = self.file.seek(pos)?;
        Ok(self.position)
    }
}

struct PinOutput<'a> {
    config: &'a Config,
    cancel: &'a AtomicBool,
    reservation: ImageMemoryReservation,
}

impl Destination for PinOutput<'_> {
    type Image = Image;
    type Error = ImportError;

    fn checkpoint(&self) -> Result<(), ImportError> {
        if self.cancel.load(Ordering::Acquire) {
            Err(ImportError::Cancelled)
        } else {
            Ok(())
        }
    }

    fn reserve_input(&mut self, bytes: u64) -> Result<(), ImportError> {
        self.reservation.try_resize(bytes)?;
        Ok(())
    }

    fn reserve(&mut self, width: u32, height: u32, scratch: u64) -> Result<(), ImportError> {
        self.checkpoint()?;
        let pixels = u64::from(width) * u64::from(height);
        let limits = &self.config.limits;
        if width.max(height) > limits.maximum_image_dimension
            || pixels > limits.maximum_image_pixels()
        {
            return Err(CoreError::ResourceLimit {
                resource: "imported_image_pixels",
                required: pixels,
                limit: limits.maximum_image_pixels(),
            }
            .into());
        }
        let bytes = pixels
            .checked_mul(4)
            .and_then(protected_mapping_allocation_bytes)
            .and_then(|bytes| bytes.checked_add(scratch))
            .and_then(|bytes| bytes.checked_add(self.reservation.bytes()))
            .ok_or(CoreError::ResourceLimit {
                resource: "image_memory_bytes",
                required: u64::MAX,
                limit: limits.maximum_image_memory_bytes(),
            })?;
        self.reservation.try_resize(bytes)?;
        Ok(())
    }

    fn allocate(&mut self, width: u32, height: u32) -> Result<Image, ImportError> {
        Ok(Image::transparent(width, height)?)
    }

    fn pixels(image: &mut Image) -> &mut [u8] {
        image.as_rgba_mut()
    }

    fn store(&mut self, bitmap: Bitmap) -> Result<Image, ImportError> {
        self.checkpoint()?;
        Ok(Image::from_rgba(bitmap.width, bitmap.height, bitmap.rgba)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packed_png_expands_in_place_with_only_the_final_mapping_budgeted() {
        let width = 257;
        let height = 113;
        let length = width * height * 4;
        let limit = protected_mapping_allocation_bytes(u64::from(length)).unwrap();
        for (color, channels) in [
            (png::ColorType::Grayscale, 1),
            (png::ColorType::GrayscaleAlpha, 2),
            (png::ColorType::Rgb, 3),
            (png::ColorType::Rgba, 4),
        ] {
            let mut file = tempfile::NamedTempFile::new().unwrap();
            let samples: Vec<u8> = (0..=255)
                .cycle()
                .take((width * height) as usize * channels)
                .collect();
            let mut encoder = png::Encoder::new(file.as_file_mut(), width, height);
            encoder.set_color(color);
            encoder.set_depth(png::BitDepth::Eight);
            let mut writer = encoder.write_header().unwrap();
            writer.write_image_data(&samples).unwrap();
            writer.finish().unwrap();

            let budget = ImageMemoryBudget::new(limit);
            let (image, _reservation) =
                load_image(file.path(), &Config::default(), &budget).unwrap();
            assert_eq!(budget.high_water(), limit);
            assert_eq!(image.as_rgba().len(), length as usize);
            for (src, pixel) in samples
                .chunks_exact(channels)
                .zip(image.as_rgba().chunks_exact(4))
            {
                let mut expected = [src[0], src[0], src[0], 255];
                if channels == 2 {
                    expected[3] = src[1];
                } else {
                    expected[..channels].copy_from_slice(src);
                }
                assert_eq!(pixel, expected);
            }
        }
    }

    #[test]
    fn cancelled_input_and_failed_staging_release_the_budget() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let bytes = include_bytes!("../tests/fixtures/image-formats/red.avif");
        std::fs::write(file.path(), bytes).unwrap();
        let config = Config::default();
        let budget = ImageMemoryBudget::new(bytes.len() as u64 - 1);
        let cancel = AtomicBool::new(true);
        assert!(matches!(
            load_image_cancellable(file.path(), &config, &budget, &cancel),
            Err(ImportError::Cancelled)
        ));
        cancel.store(false, Ordering::Release);
        assert!(matches!(
            load_image(file.path(), &config, &budget),
            Err(ImportError::Core(CoreError::ResourceLimit { .. }))
        ));
        assert_eq!(budget.in_use(), 0);
        assert_eq!(budget.high_water(), 0);
    }

    #[test]
    fn file_growth_cannot_extend_the_decoder_view() {
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), b"abc").unwrap();
        let cancel = AtomicBool::new(false);
        let mut source = Source::open(file.path(), &Config::default(), &cancel).unwrap();
        std::fs::write(file.path(), b"abcdef").unwrap();
        assert_eq!(source.seek(SeekFrom::End(-1)).unwrap(), 2);
        let mut tail = Vec::new();
        source.read_to_end(&mut tail).unwrap();
        assert_eq!(tail, b"c");
        cancel.store(true, Ordering::Release);
        source.rewind().unwrap();
        assert!(source.read_to_end(&mut tail).is_err());
    }
}
