//! Anonymous, immutable screenshot buffers. No named files or disk writes.

use memmap2::{Advice, Mmap, MmapMut, MmapOptions};
use rustix::fs::{
    MemfdFlags, SealFlags, fcntl_add_seals, fcntl_get_seals, ftruncate, memfd_create,
};
use std::{
    fs::File,
    io::{self, Write},
    os::fd::{AsFd, BorrowedFd, OwnedFd},
};

const REQUIRED_SEALS: SealFlags = SealFlags::WRITE
    .union(SealFlags::GROW)
    .union(SealFlags::SHRINK);

/// Copies pixels once into anonymous memory and permanently seals the buffer.
///
/// # Errors
/// Returns an error if anonymous allocation, writing, or sealing fails.
pub fn seal_pixels(pixels: &[u8]) -> io::Result<OwnedFd> {
    if pixels.is_empty() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "empty frame"));
    }
    let mut file = File::from(memfd_create(
        "rolling-pin-frame",
        MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING,
    )?);
    file.write_all(pixels)?;
    fcntl_add_seals(&file, REQUIRED_SEALS | SealFlags::SEAL)?;
    Ok(file.into())
}

/// A read-only mapping which owns its pages until the last consumer releases it.
/// Does not expose the pixels through Debug.
pub struct SharedPixels {
    mapping: Mmap,
    file: File,
    dump_excluded: bool,
}

/// Private writable frame storage. No descriptor is exposed until permanently sealed.
#[derive(Debug)]
pub struct FrameBuilder {
    file: File,
    mapping: Option<MmapMut>,
}

impl FrameBuilder {
    /// Allocates an anonymous frame which can be filled without an intermediate copy.
    ///
    /// # Errors
    /// Returns an error for empty/oversized buffers or allocation/mapping failure.
    #[allow(
        unsafe_code,
        reason = "the fresh private file has no other handles or mappings"
    )]
    pub fn new(length: usize) -> io::Result<Self> {
        if length == 0 || length > isize::MAX as usize {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid frame length",
            ));
        }
        let file = File::from(memfd_create(
            "rolling-pin-frame",
            MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING,
        )?);
        ftruncate(&file, u64::try_from(length).map_err(io::Error::other)?)?;
        // SAFETY: this freshly allocated file is private to the builder. No fd
        // or mapping escapes, and its size stays fixed while the mapping exists.
        let mapping = unsafe { MmapOptions::new().len(length).map_mut(&file)? };
        let _ = mapping.advise(Advice::NoHugePage);
        let _ = mapping.advise(Advice::DontDump);
        Ok(Self {
            file,
            mapping: Some(mapping),
        })
    }

    #[allow(
        clippy::missing_panics_doc,
        reason = "only consuming finish removes the private mapping"
    )]
    pub fn as_mut_slice(&mut self) -> &mut [u8] {
        self.mapping.as_mut().expect("unfinished frame").as_mut()
    }

    /// Removes write access, seals the file, and maps the same pages read-only.
    ///
    /// # Errors
    /// Returns sealing, descriptor duplication, or read-only mapping errors.
    #[allow(
        clippy::missing_panics_doc,
        reason = "finish consumes the builder and cannot be called twice"
    )]
    pub fn finish(mut self) -> io::Result<SharedPixels> {
        let mapping = self.mapping.take().expect("unfinished frame");
        let length = mapping.len();
        drop(mapping); // F_SEAL_WRITE requires every writable mapping to be gone.
        fcntl_add_seals(&self.file, REQUIRED_SEALS | SealFlags::SEAL)?;
        SharedPixels::from_fd(rustix::io::dup(&self.file)?, length, length)
    }
}

impl Drop for FrameBuilder {
    fn drop(&mut self) {
        if let Some(mapping) = &mut self.mapping {
            mapping.fill(0);
            std::hint::black_box(mapping.as_ref());
        }
    }
}

impl std::fmt::Debug for SharedPixels {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SharedPixels")
            .field("byte_len", &self.mapping.len())
            .finish_non_exhaustive()
    }
}

impl AsRef<[u8]> for SharedPixels {
    fn as_ref(&self) -> &[u8] {
        &self.mapping
    }
}

impl SharedPixels {
    pub fn dump_excluded(&self) -> bool {
        self.dump_excluded
    }
    /// Validates immutable ownership and exact length before mapping a received fd.
    ///
    /// # Errors
    /// Rejects empty, oversized, unsealed, or incorrectly sized descriptors.
    pub fn from_fd(fd: OwnedFd, expected_len: usize, maximum_len: usize) -> io::Result<Self> {
        if expected_len == 0 || expected_len > maximum_len {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid frame length",
            ));
        }
        let file = File::from(fd);
        if !fcntl_get_seals(&file)?.contains(REQUIRED_SEALS) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "frame is not immutable",
            ));
        }
        if file.metadata()?.len() != u64::try_from(expected_len).map_err(io::Error::other)? {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "frame length mismatch",
            ));
        }
        let mapping = map_sealed(&file)?;
        // Conservative page accounting assumes no transparent huge pages.
        let _ = mapping.advise(Advice::NoHugePage);
        let dump_excluded = mapping.advise(Advice::DontDump).is_ok();
        Ok(Self {
            mapping,
            file,
            dump_excluded,
        })
    }
}

impl AsFd for SharedPixels {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.file.as_fd()
    }
}

#[allow(
    unsafe_code,
    reason = "the only file mapping boundary; caller proves permanent write/size seals"
)]
fn map_sealed(file: &File) -> io::Result<Mmap> {
    // SAFETY: This private function is called only after WRITE, SHRINK, and
    // GROW seals and the exact file length are checked. These seals cannot be
    // removed, and WRITE cannot be added while a writable shared mapping exists.
    // Neither this process nor another fd holder can mutate or truncate pages.
    // Mmap owns the read-only mapping independently of the original descriptor.
    unsafe { MmapOptions::new().map(file) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustix::fs::ftruncate;

    #[test]
    fn builder_publishes_the_original_file_with_immutable_pixels() {
        let mut builder = FrameBuilder::new(8).unwrap();
        let before = rustix::fs::fstat(&builder.file).unwrap();
        builder
            .as_mut_slice()
            .copy_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8]);
        let pixels = builder.finish().unwrap();
        let after = rustix::fs::fstat(&pixels).unwrap();
        assert_eq!((before.st_dev, before.st_ino), (after.st_dev, after.st_ino));
        let mut other = File::from(rustix::io::dup(&pixels).unwrap());
        assert!(other.write_all(&[0]).is_err());
        assert!(ftruncate(&other, 4).is_err());
        drop(other);
        assert_eq!(pixels.as_ref(), &[1, 2, 3, 4, 5, 6, 7, 8]);
    }

    #[test]
    fn cancelled_builder_wipes_its_unpublished_pages() {
        let mut builder = FrameBuilder::new(4).unwrap();
        builder.as_mut_slice().fill(99);
        let mut observer = File::from(rustix::io::dup(&builder.file).unwrap());
        drop(builder);
        let mut bytes = Vec::new();
        std::io::Read::read_to_end(&mut observer, &mut bytes).unwrap();
        assert_eq!(bytes, [0; 4]);
        assert!(FrameBuilder::new(0).is_err());
        assert!(FrameBuilder::new(usize::MAX).is_err());
    }

    #[test]
    fn mapped_pixels_survive_fd_closure_and_cannot_be_changed() {
        fn send_sync<T: Send + Sync>() {}
        let fd = seal_pixels(&[1, 2, 3, 4]).unwrap();
        let mut other = File::from(rustix::io::dup(&fd).unwrap());
        let pixels = SharedPixels::from_fd(fd, 4, 4).unwrap();
        assert!(other.write_all(&[9]).is_err());
        assert!(ftruncate(&other, 0).is_err());
        assert!(ftruncate(&other, 8).is_err());
        drop(other);
        assert_eq!(pixels.as_ref(), &[1, 2, 3, 4]);
        send_sync::<SharedPixels>();
    }

    #[test]
    fn rejects_unsealed_truncated_oversized_and_empty_frames() {
        let fd = memfd_create("test", MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING).unwrap();
        ftruncate(&fd, 4).unwrap();
        assert!(SharedPixels::from_fd(fd, 4, 4).is_err());
        for (expected, limit) in [(8, 8), (2, 2), (4, 3), (0, 4)] {
            assert!(
                SharedPixels::from_fd(seal_pixels(&[1, 2, 3, 4]).unwrap(), expected, limit)
                    .is_err()
            );
        }
        assert!(seal_pixels(&[]).is_err());
    }
}
