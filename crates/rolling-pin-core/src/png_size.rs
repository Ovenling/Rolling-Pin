use crate::CoreError;
pub const STORED_PNG_IDAT_PAYLOAD_BYTES: u64 = 1024 * 1024;

const PNG_FIXED_BYTES: u64 = 58;
const DEFLATE_STORED_BLOCK_BYTES: u64 = u16::MAX as u64;

/// Returns the exact encoded byte length of the reference stored-DEFLATE PNG.
///
/// The format has one filter byte per row, five bytes per DEFLATE stored block,
/// a six-byte zlib wrapper, fixed PNG chunks, and twelve framing bytes for each
/// IDAT chunk.
pub fn stored_png_encoded_bytes(width: u32, height: u32) -> Result<u64, CoreError> {
    let zlib = stored_png_zlib_bytes(width, height)?;
    let idat_chunks = checked_ceil_div(zlib, STORED_PNG_IDAT_PAYLOAD_BYTES)?;
    zlib.checked_add(
        idat_chunks
            .checked_mul(12)
            .ok_or_else(image_memory_overflow)?,
    )
    .and_then(|bytes| bytes.checked_add(PNG_FIXED_BYTES))
    .ok_or_else(image_memory_overflow)
}

/// Returns the exact zlib payload length inside the deterministic PNG.
pub fn stored_png_zlib_bytes(width: u32, height: u32) -> Result<u64, CoreError> {
    let pixels = u64::from(width)
        .checked_mul(u64::from(height))
        .ok_or_else(image_memory_overflow)?;
    let rgba = pixels.checked_mul(4).ok_or_else(image_memory_overflow)?;
    let filtered = rgba
        .checked_add(u64::from(height))
        .ok_or_else(image_memory_overflow)?;
    let stored_blocks = checked_ceil_div(filtered, DEFLATE_STORED_BLOCK_BYTES)?;
    filtered
        .checked_add(
            stored_blocks
                .checked_mul(5)
                .ok_or_else(image_memory_overflow)?,
        )
        .and_then(|bytes| bytes.checked_add(6))
        .ok_or_else(image_memory_overflow)
}

fn checked_ceil_div(value: u64, divisor: u64) -> Result<u64, CoreError> {
    value
        .checked_add(divisor - 1)
        .map(|adjusted| adjusted / divisor)
        .ok_or_else(image_memory_overflow)
}
fn image_memory_overflow() -> CoreError {
    CoreError::ResourceLimit {
        resource: "image_memory_bytes",
        required: u64::MAX,
        limit: u64::MAX - 1,
    }
}
