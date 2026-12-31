use crc32fast::Hasher;
use rolling_pin_core::{
    STORED_PNG_IDAT_PAYLOAD_BYTES, stored_png_encoded_bytes, stored_png_zlib_bytes,
};
use thiserror::Error;

use std::sync::atomic::{AtomicBool, Ordering};

use crate::Image;

const PNG_SIGNATURE: &[u8; 8] = b"\x89PNG\r\n\x1a\n";
const DEFLATE_STORED_BLOCK_BYTES: usize = u16::MAX as usize;
const ADLER_MODULUS: u32 = 65_521;
const ADLER_CHUNK_BYTES: usize = 5_552;

/// Encodes an image as deterministic RGBA8 PNG with an explicit sRGB chunk.
///
/// The encoder writes stored DEFLATE blocks directly into one exact-sized PNG
/// allocation. This makes the finalization peak predictable: there is no
/// input-sized filter buffer, compressed staging vector, or output reallocation.
///
/// # Errors
///
/// Returns an error if the checked encoded size cannot fit this address space
/// or if an internal format invariant is violated.
pub fn encode_png(image: &Image) -> Result<Vec<u8>, PngError> {
    encode_png_inner(image, None)
}

/// Encodes a deterministic PNG while periodically observing a cancellation
/// token during the bounded stored-DEFLATE stream.
///
/// # Errors
///
/// Returns [`PngError::Cancelled`] when `cancel` is set before the encoded
/// payload has completed, or the same checked format errors as [`encode_png`].
pub fn encode_png_cancellable(image: &Image, cancel: &AtomicBool) -> Result<Vec<u8>, PngError> {
    encode_png_inner(image, Some(cancel))
}

fn encode_png_inner(image: &Image, cancel: Option<&AtomicBool>) -> Result<Vec<u8>, PngError> {
    check_cancel(cancel)?;
    let encoded_bytes = stored_png_encoded_bytes(image.width(), image.height())?;
    let zlib_bytes = stored_png_zlib_bytes(image.width(), image.height())?;
    let encoded_length =
        usize::try_from(encoded_bytes).map_err(|_| PngError::AddressSpace { encoded_bytes })?;
    let mut output = FixedOutput::new(encoded_length);
    check_cancel(cancel)?;

    output.write(PNG_SIGNATURE)?;
    let mut ihdr = [0_u8; 13];
    ihdr[..4].copy_from_slice(&image.width().to_be_bytes());
    ihdr[4..8].copy_from_slice(&image.height().to_be_bytes());
    ihdr[8] = 8;
    ihdr[9] = 6;
    write_chunk(&mut output, *b"IHDR", &ihdr)?;
    write_chunk(&mut output, *b"sRGB", &[0])?;

    {
        let mut idat = IdatChunks::new(&mut output, zlib_bytes)?;
        write_stored_zlib(image, &mut idat, cancel)?;
        idat.finish()?;
    }
    check_cancel(cancel)?;
    write_chunk(&mut output, *b"IEND", &[])?;
    output.finish()
}

fn write_stored_zlib(
    image: &Image,
    output: &mut IdatChunks<'_>,
    cancel: Option<&AtomicBool>,
) -> Result<(), PngError> {
    // CMF/FLG for a 32 KiB DEFLATE window, fastest/no-compression profile.
    output.write(&[0x78, 0x01])?;
    let row_bytes = usize::try_from(image.width())
        .ok()
        .and_then(|width| width.checked_mul(4))
        .ok_or(PngError::FormatInvariant("PNG row length overflow"))?;
    let filtered_bytes = image
        .as_rgba()
        .len()
        .checked_add(
            usize::try_from(image.height())
                .map_err(|_| PngError::FormatInvariant("PNG height does not fit address space"))?,
        )
        .ok_or(PngError::FormatInvariant("filtered PNG length overflow"))?;
    let mut filtered = FilteredRgba::new(image.as_rgba(), row_bytes);
    let mut adler = Adler32::default();
    let mut remaining = filtered_bytes;
    while remaining != 0 {
        check_cancel(cancel)?;
        let block_length = remaining.min(DEFLATE_STORED_BLOCK_BYTES);
        let final_block = block_length == remaining;
        let length = u16::try_from(block_length)
            .map_err(|_| PngError::FormatInvariant("stored block exceeds u16"))?;
        output.write(&[u8::from(final_block)])?;
        output.write(&length.to_le_bytes())?;
        output.write(&(!length).to_le_bytes())?;
        filtered.write_next(block_length, output, &mut adler)?;
        remaining -= block_length;
    }
    output.write(&adler.finish().to_be_bytes())
}

fn check_cancel(cancel: Option<&AtomicBool>) -> Result<(), PngError> {
    if cancel.is_some_and(|cancel| cancel.load(Ordering::Acquire)) {
        Err(PngError::Cancelled)
    } else {
        Ok(())
    }
}

#[derive(Debug)]
struct FilteredRgba<'a> {
    rgba: &'a [u8],
    row_bytes: usize,
    row: usize,
    row_offset: usize,
}

impl<'a> FilteredRgba<'a> {
    const fn new(rgba: &'a [u8], row_bytes: usize) -> Self {
        Self {
            rgba,
            row_bytes,
            row: 0,
            row_offset: 0,
        }
    }

    fn write_next(
        &mut self,
        mut length: usize,
        output: &mut IdatChunks<'_>,
        adler: &mut Adler32,
    ) -> Result<(), PngError> {
        while length != 0 {
            if self.row_offset == 0 {
                output.write(&[0])?;
                adler.update(&[0]);
                self.row_offset = 1;
                length -= 1;
                continue;
            }

            let pixel_offset_in_row = self.row_offset - 1;
            let available = self.row_bytes - pixel_offset_in_row;
            let take = available.min(length);
            let start = self
                .row
                .checked_mul(self.row_bytes)
                .and_then(|offset| offset.checked_add(pixel_offset_in_row))
                .ok_or(PngError::FormatInvariant("PNG source offset overflow"))?;
            let end = start
                .checked_add(take)
                .ok_or(PngError::FormatInvariant("PNG source end overflow"))?;
            let source = self
                .rgba
                .get(start..end)
                .ok_or(PngError::FormatInvariant("PNG source exhausted early"))?;
            output.write(source)?;
            adler.update(source);
            self.row_offset += take;
            length -= take;
            if self.row_offset == self.row_bytes + 1 {
                self.row += 1;
                self.row_offset = 0;
            }
        }
        Ok(())
    }
}

#[derive(Debug)]
struct IdatChunks<'a> {
    output: &'a mut FixedOutput,
    total_remaining: u64,
    current_remaining: usize,
    current_crc: Option<Hasher>,
}

impl<'a> IdatChunks<'a> {
    fn new(output: &'a mut FixedOutput, total_bytes: u64) -> Result<Self, PngError> {
        let mut chunks = Self {
            output,
            total_remaining: total_bytes,
            current_remaining: 0,
            current_crc: None,
        };
        chunks.start_chunk()?;
        Ok(chunks)
    }

    fn start_chunk(&mut self) -> Result<(), PngError> {
        if self.total_remaining == 0 {
            return Ok(());
        }
        let length = self.total_remaining.min(STORED_PNG_IDAT_PAYLOAD_BYTES);
        let length_u32 = u32::try_from(length)
            .map_err(|_| PngError::FormatInvariant("IDAT chunk length exceeds u32"))?;
        self.output.write(&length_u32.to_be_bytes())?;
        self.output.write(b"IDAT")?;
        let mut crc = Hasher::new();
        crc.update(b"IDAT");
        self.current_crc = Some(crc);
        self.current_remaining = usize::try_from(length)
            .map_err(|_| PngError::FormatInvariant("IDAT chunk length exceeds usize"))?;
        Ok(())
    }

    fn write(&mut self, mut bytes: &[u8]) -> Result<(), PngError> {
        while !bytes.is_empty() {
            if self.current_remaining == 0 {
                self.finish_chunk()?;
                self.start_chunk()?;
            }
            let take = bytes.len().min(self.current_remaining);
            let (head, tail) = bytes.split_at(take);
            self.output.write(head)?;
            self.current_crc
                .as_mut()
                .ok_or(PngError::FormatInvariant("IDAT CRC state is absent"))?
                .update(head);
            self.current_remaining -= take;
            self.total_remaining -= u64::try_from(take)
                .map_err(|_| PngError::FormatInvariant("IDAT write length exceeds u64"))?;
            bytes = tail;
        }
        Ok(())
    }

    fn finish_chunk(&mut self) -> Result<(), PngError> {
        let Some(crc) = self.current_crc.take() else {
            return Ok(());
        };
        if self.current_remaining != 0 {
            return Err(PngError::FormatInvariant("IDAT chunk ended early"));
        }
        self.output.write(&crc.finalize().to_be_bytes())
    }

    fn finish(mut self) -> Result<(), PngError> {
        if self.total_remaining != 0 || self.current_remaining != 0 {
            return Err(PngError::FormatInvariant("zlib payload ended early"));
        }
        self.finish_chunk()
    }
}

#[derive(Debug)]
struct FixedOutput {
    bytes: Vec<u8>,
    cursor: usize,
}

impl FixedOutput {
    fn new(length: usize) -> Self {
        Self {
            bytes: vec![0; length],
            cursor: 0,
        }
    }

    fn write(&mut self, bytes: &[u8]) -> Result<(), PngError> {
        let end = self
            .cursor
            .checked_add(bytes.len())
            .ok_or(PngError::FormatInvariant("PNG output offset overflow"))?;
        let destination = self
            .bytes
            .get_mut(self.cursor..end)
            .ok_or(PngError::FormatInvariant("PNG exceeded its checked length"))?;
        destination.copy_from_slice(bytes);
        self.cursor = end;
        Ok(())
    }

    fn finish(self) -> Result<Vec<u8>, PngError> {
        if self.cursor != self.bytes.len() {
            return Err(PngError::FormatInvariant(
                "PNG ended before its checked length",
            ));
        }
        Ok(self.bytes)
    }
}

fn write_chunk(output: &mut FixedOutput, kind: [u8; 4], data: &[u8]) -> Result<(), PngError> {
    let length = u32::try_from(data.len())
        .map_err(|_| PngError::FormatInvariant("PNG chunk length exceeds u32"))?;
    output.write(&length.to_be_bytes())?;
    output.write(&kind)?;
    output.write(data)?;
    let mut crc = Hasher::new();
    crc.update(&kind);
    crc.update(data);
    output.write(&crc.finalize().to_be_bytes())
}

#[derive(Debug, Default)]
struct Adler32 {
    a: u32,
    b: u32,
}

impl Adler32 {
    fn update(&mut self, bytes: &[u8]) {
        if self.a == 0 {
            self.a = 1;
        }
        for chunk in bytes.chunks(ADLER_CHUNK_BYTES) {
            for byte in chunk {
                self.a += u32::from(*byte);
                self.b += self.a;
            }
            self.a %= ADLER_MODULUS;
            self.b %= ADLER_MODULUS;
        }
    }

    const fn finish(self) -> u32 {
        (self.b << 16) | self.a
    }
}

#[derive(Debug, Error)]
pub enum PngError {
    #[error(transparent)]
    Core(#[from] rolling_pin_core::CoreError),
    #[error("encoded PNG length {encoded_bytes} does not fit this address space")]
    AddressSpace { encoded_bytes: u64 },
    #[error("PNG format invariant failed: {0}")]
    FormatInvariant(&'static str),
    #[error("PNG encoding was cancelled")]
    Cancelled,
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;

    #[test]
    fn writes_deterministic_rgba8_png_with_explicit_srgb() {
        let image = Image::from_rgba(2, 1, vec![1, 2, 3, 4, 250, 240, 230, 220]).unwrap();
        let encoded = encode_png(&image).unwrap();
        assert_eq!(&encoded[..8], PNG_SIGNATURE);
        assert_eq!(encoded, encode_png(&image).unwrap());
        assert_eq!(
            u64::try_from(encoded.len()).unwrap(),
            stored_png_encoded_bytes(image.width(), image.height()).unwrap()
        );

        let chunks = png_chunks(&encoded);
        let ihdr = chunks
            .iter()
            .find(|(kind, _)| *kind == b"IHDR")
            .map(|(_, data)| *data)
            .unwrap();
        assert_eq!(ihdr[8], 8, "PNG bit depth");
        assert_eq!(ihdr[9], 6, "PNG RGBA color type");
        assert_eq!(
            chunks
                .iter()
                .find(|(kind, _)| *kind == b"sRGB")
                .map(|(_, data)| *data),
            Some(&[0][..]),
            "perceptual sRGB chunk"
        );
    }

    #[test]
    fn pre_cancelled_encoding_allocates_no_output() {
        let image = Image::from_rgba(1, 1, vec![1, 2, 3, 4]).unwrap();
        let cancel = AtomicBool::new(true);
        assert!(matches!(
            encode_png_cancellable(&image, &cancel),
            Err(PngError::Cancelled)
        ));
    }

    #[test]
    fn stored_stream_round_trips_pixels_across_deflate_and_idat_boundaries() {
        let width = 513;
        let height = 600;
        let rgba = (0..usize::try_from(width * height * 4).unwrap())
            .map(|index| u8::try_from(index % 256).unwrap().wrapping_mul(131))
            .collect::<Vec<_>>();
        let image = Image::from_rgba(width, height, rgba.clone()).unwrap();
        let encoded = encode_png(&image).unwrap();
        let decoder = png::Decoder::new(Cursor::new(encoded));
        let mut reader = decoder.read_info().unwrap();
        let mut frame_bytes = vec![0; reader.output_buffer_size().unwrap()];
        let info = reader.next_frame(&mut frame_bytes).unwrap();
        assert_eq!((info.width, info.height), (width, height));
        assert_eq!(&frame_bytes[..info.buffer_size()], rgba);
    }

    fn png_chunks(bytes: &[u8]) -> Vec<(&[u8], &[u8])> {
        let mut chunks = Vec::new();
        let mut offset = 8;
        while offset + 12 <= bytes.len() {
            let length = u32::from_be_bytes(bytes[offset..offset + 4].try_into().unwrap()) as usize;
            let kind = &bytes[offset + 4..offset + 8];
            let data_start = offset + 8;
            let data_end = data_start + length;
            assert!(data_end + 4 <= bytes.len());
            chunks.push((kind, &bytes[data_start..data_end]));
            offset = data_end + 4;
        }
        chunks
    }
}
