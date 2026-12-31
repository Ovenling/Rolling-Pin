use super::{Bitmap, MAX_INPUT_BYTES, decode, write_png};
use std::{io, mem, ptr, slice};
use windows_sys::{
    Win32::{
        Foundation::{GlobalFree, HGLOBAL, HWND},
        System::{
            DataExchange::{
                CloseClipboard, EmptyClipboard, GetClipboardData, OpenClipboard,
                RegisterClipboardFormatW, SetClipboardData,
            },
            Memory::{
                GMEM_MOVEABLE, GMEM_ZEROINIT, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock,
            },
            Ole::{CF_DIB, CF_DIBV5},
        },
    },
    core::w,
};

struct Clipboard;

impl Clipboard {
    fn open(owner: HWND) -> Result<Self, String> {
        // SAFETY: the caller supplies a window handle or null for read access.
        if unsafe { OpenClipboard(owner) } == 0 {
            return Err(format!(
                "Cannot open clipboard: {}",
                io::Error::last_os_error()
            ));
        }
        Ok(Self)
    }

    fn read(&self, format: u32, limit: u64) -> Result<Option<Vec<u8>>, String> {
        // SAFETY: the clipboard remains open throughout this call. The only
        // formats requested here are HGLOBAL-backed byte buffers.
        let handle = unsafe { GetClipboardData(format) };
        if handle.is_null() {
            return Ok(None);
        }
        // SAFETY: clipboard owns this handle until we close it.
        let size = unsafe { GlobalSize(handle) };
        if size == 0 || size as u64 > MAX_INPUT_BYTES.min(limit) {
            return Err("Empty or oversized clipboard image".into());
        }
        let mut bytes = Vec::new();
        bytes.try_reserve_exact(size).map_err(|e| e.to_string())?;
        // SAFETY: GlobalLock returns a readable area of GlobalSize bytes.
        // Copy it before unlocking so decoding need not hold the clipboard.
        unsafe {
            let data = GlobalLock(handle).cast::<u8>();
            if data.is_null() {
                return Err(io::Error::last_os_error().to_string());
            }
            bytes.extend_from_slice(slice::from_raw_parts(data, size));
            GlobalUnlock(handle);
        }
        Ok(Some(bytes))
    }
}

impl Drop for Clipboard {
    fn drop(&mut self) {
        // SAFETY: paired with successful OpenClipboard on this thread.
        unsafe { CloseClipboard() };
    }
}

pub(crate) fn clipboard(owner: HWND, max_pixels: u64, limit: u64) -> Result<Bitmap, String> {
    // SAFETY: all names are static nul-terminated UTF-16 strings.
    let formats = unsafe {
        [
            RegisterClipboardFormatW(w!("PNG")),
            RegisterClipboardFormatW(w!("image/png")),
            RegisterClipboardFormatW(w!("image/avif")),
            RegisterClipboardFormatW(w!("JPEG")),
            RegisterClipboardFormatW(w!("image/jpeg")),
            u32::from(CF_DIBV5),
            u32::from(CF_DIB),
        ]
    };
    let mut error = "No supported image on the clipboard".to_owned();
    for format in formats.into_iter().filter(|&id| id != 0) {
        let mut bytes = match Clipboard::open(owner)?.read(format, limit) {
            Ok(None) => continue,
            Ok(Some(bytes)) => bytes,
            Err(reason) => {
                error = reason;
                continue;
            }
        };
        let max_pixels = max_pixels.min(limit.saturating_sub(bytes.len() as u64) / 4);
        let result = if format == u32::from(CF_DIBV5) || format == u32::from(CF_DIB) {
            decode_dib(&mut bytes, max_pixels)
        } else {
            decode(&bytes, max_pixels)
        };
        match result {
            Ok(bitmap) => return Ok(bitmap),
            Err(reason) => error = reason,
        }
    }
    Err(error)
}

fn decode_dib(bytes: &mut [u8], max_pixels: u64) -> Result<Bitmap, String> {
    // image 0.25.10 skips three external bit masks even for packed V4/V5
    // headers that contain their own masks. Present the common 56-byte V3
    // prefix immediately before the pixels without copying the image data.
    let bytes = match &*bytes {
        [len @ (108 | 124), 0, 0, 0, ..]
            if bytes.len() >= usize::from(*len) && bytes[16..20] == 3u32.to_le_bytes() =>
        {
            let start = usize::from(*len) - 56;
            bytes.copy_within(..56, start);
            bytes[start] = 56;
            &bytes[start..]
        }
        _ => &bytes[..],
    };
    rolling_pin_image::decode_dib(bytes, max_pixels)
}

// PNG is copied once into a clipboard HGLOBAL. Its first backing buffer
// is released before allocating the second format (DIBV5).
struct LimitedPng<'a> {
    output: &'a mut Vec<u8>,
    limit: u64,
}
impl io::Write for LimitedPng<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if (self.output.len() + buf.len()) as u64 > self.limit {
            return Err(io::Error::other(
                "Clipboard image exceeds the configured memory limit",
            ));
        }
        self.output.write(buf)
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

struct Block(HGLOBAL);

impl Block {
    fn new(size: usize, fill: impl FnOnce(&mut [u8])) -> Result<Self, String> {
        // SAFETY: use movable, initialized memory as required by SetClipboardData.
        let handle = unsafe { GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, size) };
        if handle.is_null() {
            return Err(io::Error::last_os_error().to_string());
        }
        let block = Self(handle);
        // SAFETY: this block exclusively owns the size-byte allocation until
        // publication. The writable slice does not outlive the lock.
        unsafe {
            let data = GlobalLock(handle).cast::<u8>();
            if data.is_null() {
                return Err(io::Error::last_os_error().to_string());
            }
            fill(slice::from_raw_parts_mut(data, size));
            GlobalUnlock(handle);
        }
        Ok(block)
    }

    fn publish(mut self, _clipboard: &Clipboard, format: u32) -> Result<(), String> {
        // SAFETY: the current thread owns the open clipboard and this unlocked
        // HGLOBAL. On success Windows takes ownership, even after we exit.
        if unsafe { SetClipboardData(format, self.0) }.is_null() {
            return Err(io::Error::last_os_error().to_string());
        }
        self.0 = ptr::null_mut();
        Ok(())
    }
}

impl Drop for Block {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: only blocks not transferred to the clipboard remain.
            unsafe { GlobalFree(self.0) };
        }
    }
}

pub(crate) fn copy(owner: HWND, image: &Bitmap, limit: u64) -> Result<(), String> {
    if owner.is_null() {
        return Err("A window is required to own the clipboard".into());
    }
    // SAFETY: static nul-terminated UTF-16 string.
    let format = unsafe { RegisterClipboardFormatW(w!("PNG")) };
    if format == 0 {
        return Err(io::Error::last_os_error().to_string());
    }
    // Allocate both representations before clearing any previous clipboard.
    let dib_len = DIB_HEADER + image.rgba.len();
    let png_limit = (limit / 2).min(limit.saturating_sub(dib_len as u64));
    if png_limit == 0 {
        return Err("Not enough room to copy the original image".into());
    }
    let png = {
        let mut bytes = Vec::new();
        let mut writer = LimitedPng {
            output: &mut bytes,
            limit: png_limit,
        };
        write_png(&mut writer, image)?;
        Block::new(bytes.len(), |target| target.copy_from_slice(&bytes))?
    };
    let dib = Block::new(dib_len, |target| write_dib(target, image))?;
    let clipboard = Clipboard::open(owner)?;
    // SAFETY: only called after OpenClipboard succeeded for this owner.
    if unsafe { EmptyClipboard() } == 0 {
        return Err(io::Error::last_os_error().to_string());
    }
    png.publish(&clipboard, format)?;
    dib.publish(&clipboard, u32::from(CF_DIBV5))
}

// Top-down BITMAPV5HEADER with explicit BGRA masks and sRGB color space.
// Windows can synthesize CF_DIB and CF_BITMAP for older consumers.
const DIB_HEADER: usize = 124;

fn write_dib(target: &mut [u8], image: &Bitmap) {
    let (header, pixels) = target.split_at_mut(DIB_HEADER);
    for (offset, value) in [
        (0, 124u32),
        (4, image.width),
        (8, image.height.wrapping_neg()),
        (12, (32 << 16) | 1), // 32 bits per pixel, one plane
        (16, 3),              // BI_BITFIELDS
        (
            20,
            u32::try_from(pixels.len()).expect("bounded RGBA buffer"),
        ),
        (40, 0x00ff_0000),
        (44, 0x0000_ff00),
        (48, 0x0000_00ff),
        (52, 0xff00_0000),
        (56, 0x7352_4742), // LCS_sRGB
        (108, 4),          // LCS_GM_IMAGES
    ] {
        header[offset..offset + mem::size_of::<u32>()].copy_from_slice(&value.to_le_bytes());
    }
    for (bgra, rgba) in pixels.chunks_exact_mut(4).zip(image.rgba.chunks_exact(4)) {
        bgra.copy_from_slice(&[rgba[2], rgba[1], rgba[0], rgba[3]]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dib_v5_preserves_rows_channels_and_alpha() {
        let image = Bitmap {
            width: 1,
            height: 2,
            rgba: vec![200, 7, 0, 128, 5, 0, 255, 40],
        };
        let mut dib = vec![0; DIB_HEADER + image.rgba.len()];
        write_dib(&mut dib, &image);
        assert_eq!(decode_dib(&mut dib.clone(), 2).unwrap().rgba, image.rgba);
        assert!(decode_dib(&mut dib.clone(), 1).is_err());
        assert!(decode_dib(&mut dib[..DIB_HEADER], 2).is_err());
    }

    #[test]
    fn dib_24bit_rows_are_bottom_up_and_padded() {
        let mut dib = [0u8; 48];
        dib[0] = 40;
        dib[4] = 1;
        dib[8] = 2;
        dib[12] = 1;
        dib[14] = 24;
        dib[40..].copy_from_slice(&[255, 0, 0, 0, 0, 0, 255, 0]);
        assert_eq!(
            decode_dib(&mut dib, 2).unwrap().rgba,
            [255, 0, 0, 255, 0, 0, 255, 255]
        );
    }
}
