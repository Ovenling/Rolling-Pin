use std::env;
use std::ffi::OsStr;
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{SystemTime, SystemTimeError, UNIX_EPOCH};

use rolling_pin_core::config::SaveConfig;
use thiserror::Error;
use uuid::Uuid;

const MAX_USER_DIRS_BYTES: u64 = 64 * 1024;
const STAGE_WRITE_CHUNK_BYTES: usize = 64 * 1024;

/// Resolved XDG roots used by the save-directory mini-language.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct XdgSaveRoots {
    pub pictures: PathBuf,
    pub documents: PathBuf,
    pub download: PathBuf,
    pub desktop: PathBuf,
}

impl XdgSaveRoots {
    /// Discovers the four supported roots without running `xdg-user-dir` or a shell.
    ///
    /// # Errors
    ///
    /// Returns [`SavePathError`] when HOME/config paths are unsafe or the
    /// optional `user-dirs.dirs` file cannot be parsed safely.
    pub fn discover() -> Result<Self, SavePathError> {
        let home = env::var_os("HOME")
            .map(PathBuf::from)
            .ok_or(SavePathError::MissingHome)?;
        if !home.is_absolute() {
            return Err(SavePathError::RelativeHome(home));
        }
        let config_home =
            env::var_os("XDG_CONFIG_HOME").map_or_else(|| home.join(".config"), PathBuf::from);
        if !config_home.is_absolute() {
            return Err(SavePathError::RelativeConfigHome(config_home));
        }

        let mut roots = Self::fallback(&home);
        let path = config_home.join("user-dirs.dirs");
        let metadata = match fs::metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(roots),
            Err(source) => return Err(SavePathError::Inspect { path, source }),
        };
        if metadata.len() > MAX_USER_DIRS_BYTES {
            return Err(SavePathError::UserDirsTooLarge {
                path,
                size: metadata.len(),
            });
        }
        let source =
            fs::read_to_string(&path).map_err(|source| SavePathError::Read { path, source })?;
        roots.apply_user_dirs(&home, &source)?;
        Ok(roots)
    }

    #[must_use]
    pub fn fallback(home: &Path) -> Self {
        Self {
            pictures: home.join("Pictures"),
            documents: home.join("Documents"),
            download: home.join("Downloads"),
            desktop: home.join("Desktop"),
        }
    }

    /// Applies the subset of `user-dirs.dirs` needed by `Rolling Pin`.
    ///
    /// # Errors
    ///
    /// Returns [`SavePathError`] when a recognized entry uses expansion,
    /// traversal, executable syntax, or a non-absolute/non-HOME root.
    pub fn apply_user_dirs(&mut self, home: &Path, source: &str) -> Result<(), SavePathError> {
        for (line_number, raw_line) in source.lines().enumerate() {
            let line = raw_line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let Some((key, encoded)) = line.split_once('=') else {
                continue;
            };
            let destination = match key.trim() {
                "XDG_PICTURES_DIR" => &mut self.pictures,
                "XDG_DOCUMENTS_DIR" => &mut self.documents,
                "XDG_DOWNLOAD_DIR" => &mut self.download,
                "XDG_DESKTOP_DIR" => &mut self.desktop,
                _ => continue,
            };
            *destination = parse_user_dir(encoded.trim(), home).map_err(|reason| {
                SavePathError::InvalidUserDir {
                    line: line_number + 1,
                    reason,
                }
            })?;
        }
        Ok(())
    }

    /// Resolves a validated `xdg-root:literal/suffix` directory.
    ///
    /// # Errors
    ///
    /// Returns [`SavePathError`] for unsupported roots or unsafe suffixes.
    pub fn resolve(&self, configured: &str) -> Result<PathBuf, SavePathError> {
        let (root, suffix) = configured
            .split_once(':')
            .ok_or(SavePathError::InvalidConfiguredDirectory)?;
        let root = match root {
            "xdg-pictures" => &self.pictures,
            "xdg-documents" => &self.documents,
            "xdg-download" => &self.download,
            "xdg-desktop" => &self.desktop,
            _ => return Err(SavePathError::InvalidConfiguredDirectory),
        };
        if !root.is_absolute() || !safe_relative_path(suffix) {
            return Err(SavePathError::InvalidConfiguredDirectory);
        }
        Ok(suffix
            .split('/')
            .fold(root.clone(), |path, part| path.join(part)))
    }
}

/// UTC timestamp used by save-directory and filename templates. Formatting is locale-free.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SaveTimestamp {
    pub year: u64,
    pub month: u64,
    pub day: u64,
    pub hour: u64,
    pub minute: u64,
    pub second: u64,
}

impl SaveTimestamp {
    /// Reads the current UTC time for deterministic locale-free filenames.
    ///
    /// # Errors
    ///
    /// Returns [`SavePathError`] if the system clock predates the Unix epoch.
    pub fn now_utc() -> Result<Self, SavePathError> {
        let seconds = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(SavePathError::Clock)?
            .as_secs();
        Ok(Self::from_unix_seconds(seconds))
    }

    #[must_use]
    pub fn from_unix_seconds(seconds: u64) -> Self {
        let days = seconds / 86_400;
        let day_seconds = seconds % 86_400;
        let (year, month, day) = civil_date_from_unix_days(days);
        Self {
            year,
            month,
            day,
            hour: day_seconds / 3_600,
            minute: day_seconds % 3_600 / 60,
            second: day_seconds % 60,
        }
    }

    #[must_use]
    pub fn render_filename(self, template: &str) -> String {
        let date = format!("{:04}-{:02}-{:02}", self.year, self.month, self.day);
        let time = format!("{:02}-{:02}-{:02}", self.hour, self.minute, self.second);
        template.replace("{date}", &date).replace("{time}", &time)
    }
}

/// Fully resolved quick-save operation derived from validated configuration.
#[derive(Clone, PartialEq, Eq)]
pub struct SaveTarget {
    pub directory: PathBuf,
    pub filename: String,
    pub create_directory: bool,
    pub file_mode: u32,
}

impl fmt::Debug for SaveTarget {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SaveTarget")
            .field("directory", &"<redacted>")
            .field("filename", &"<redacted>")
            .field("create_directory", &self.create_directory)
            .field("file_mode", &format_args!("{:#o}", self.file_mode))
            .finish()
    }
}

impl SaveTarget {
    /// Resolves one validated application save configuration.
    ///
    /// # Errors
    ///
    /// Returns [`SavePathError`] when its directory, rendered filename, or
    /// non-executable octal mode cannot be represented safely.
    pub fn from_config(
        config: &SaveConfig,
        roots: &XdgSaveRoots,
        timestamp: SaveTimestamp,
    ) -> Result<Self, SavePathError> {
        let configured_directory = config
            .directory
            .replace("{year}", &format!("{:04}", timestamp.year))
            .replace("{month}", &format!("{:02}", timestamp.month))
            .replace("{day}", &format!("{:02}", timestamp.day));
        let directory = roots.resolve(&configured_directory)?;
        let filename = timestamp.render_filename(&config.filename);
        validate_filename(&filename).map_err(|_| SavePathError::InvalidRenderedFilename)?;
        let file_mode = configured_file_mode(config)?;
        AtomicSaver::new(file_mode).map_err(|_| SavePathError::InvalidFileMode)?;
        Ok(Self {
            directory,
            filename,
            create_directory: config.create_directory,
            file_mode,
        })
    }

    /// Builds an atomic, non-overwriting target from a native Save As choice.
    ///
    /// The selected parent directory must already exist. `Rolling Pin` never derives
    /// this path from an imported image's source path.
    ///
    /// # Errors
    ///
    /// Returns [`SavePathError::InvalidSelectedPath`] when `path` is not an
    /// absolute, single-file PNG destination.
    pub fn from_path(path: &Path, config: &SaveConfig) -> Result<Self, SavePathError> {
        if !path.is_absolute()
            || path
                .components()
                .any(|component| matches!(component, Component::CurDir | Component::ParentDir))
        {
            return Err(SavePathError::InvalidSelectedPath);
        }
        let directory = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty());
        let filename = path.file_name().and_then(OsStr::to_str);
        let (Some(directory), Some(filename)) = (directory, filename) else {
            return Err(SavePathError::InvalidSelectedPath);
        };
        validate_filename(filename).map_err(|_| SavePathError::InvalidSelectedPath)?;
        let file_mode = configured_file_mode(config)?;
        AtomicSaver::new(file_mode).map_err(|_| SavePathError::InvalidFileMode)?;
        Ok(Self {
            directory: directory.to_path_buf(),
            filename: filename.to_owned(),
            create_directory: false,
            file_mode,
        })
    }

    /// Atomically publishes already-flattened PNG bytes to this target.
    ///
    /// # Errors
    ///
    /// Returns [`AtomicSaveError`] for directory, write, durability, collision,
    /// or non-overwriting publication failures.
    pub fn save(&self, bytes: &[u8]) -> Result<SaveReceipt, AtomicSaveError> {
        self.stage(bytes)?.publish()
    }

    /// Writes and synchronizes a private same-directory partial
    /// file without making a destination filename visible.
    ///
    /// The returned value is safe to move to the daemon's owner thread. If it
    /// is dropped before [`PreparedSave::publish`], its private partial file is
    /// removed on a best-effort basis.
    ///
    /// # Errors
    ///
    /// Returns [`AtomicSaveError`] for directory validation, temporary-file,
    /// write, permission, or file-durability failures.
    pub fn stage(&self, bytes: &[u8]) -> Result<PreparedSave, AtomicSaveError> {
        self.stage_cancellable(bytes, &AtomicBool::new(false))
    }

    /// Stages bytes while observing a cooperative cancellation flag.
    ///
    /// Cancellation is checked before directory mutation, between bounded
    /// writes, and before/after durability synchronization. Returning
    /// [`AtomicSaveError::Cancelled`] removes the private partial through its
    /// guard and never publishes a destination filename.
    ///
    /// # Errors
    ///
    /// Returns the same errors as [`Self::stage`], plus
    /// [`AtomicSaveError::Cancelled`] when `cancel` is set.
    pub fn stage_cancellable(
        &self,
        bytes: &[u8],
        cancel: &AtomicBool,
    ) -> Result<PreparedSave, AtomicSaveError> {
        AtomicSaver::new(self.file_mode)?.stage_cancellable(
            &self.directory,
            &self.filename,
            bytes,
            self.create_directory,
            cancel,
        )
    }
}

#[derive(Error)]
pub enum SavePathError {
    #[error("HOME is not available for XDG save-directory discovery")]
    MissingHome,
    #[error("HOME must be absolute")]
    RelativeHome(PathBuf),
    #[error("XDG_CONFIG_HOME must be absolute")]
    RelativeConfigHome(PathBuf),
    #[error("could not inspect the XDG user-directory configuration")]
    Inspect { path: PathBuf, source: io::Error },
    #[error("could not read the XDG user-directory configuration")]
    Read { path: PathBuf, source: io::Error },
    #[error("XDG user-directory configuration is too large ({size} bytes)")]
    UserDirsTooLarge { path: PathBuf, size: u64 },
    #[error("invalid XDG user-directory entry on line {line}: {reason}")]
    InvalidUserDir { line: usize, reason: &'static str },
    #[error("save.directory is not a supported safe XDG path")]
    InvalidConfiguredDirectory,
    #[error("the rendered save filename is not a safe PNG basename")]
    InvalidRenderedFilename,
    #[error("the selected save path is not a safe absolute PNG filename")]
    InvalidSelectedPath,
    #[error("save.file_mode is not a non-executable octal mode")]
    InvalidFileMode,
    #[error("the system clock predates the Unix epoch")]
    Clock(SystemTimeError),
}

fn configured_file_mode(config: &SaveConfig) -> Result<u32, SavePathError> {
    u32::from_str_radix(
        config
            .file_mode
            .strip_prefix('0')
            .ok_or(SavePathError::InvalidFileMode)?,
        8,
    )
    .map_err(|_| SavePathError::InvalidFileMode)
}

impl fmt::Debug for SavePathError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, formatter)
    }
}

/// Atomic, non-overwriting publication of already-flattened PNG bytes.
#[derive(Debug, Clone)]
pub struct AtomicSaver {
    file_mode: u32,
    maximum_collisions: u32,
    #[cfg(test)]
    commit_faults: CommitFaults,
}

impl AtomicSaver {
    /// Creates a saver restricted to non-executable Unix modes.
    ///
    /// # Errors
    ///
    /// Returns [`AtomicSaveError::InvalidMode`] for modes outside `0000..0777`
    /// or with any executable bit.
    pub fn new(file_mode: u32) -> Result<Self, AtomicSaveError> {
        if file_mode > 0o777 || file_mode & 0o111 != 0 {
            return Err(AtomicSaveError::InvalidMode(file_mode));
        }
        Ok(Self {
            file_mode,
            maximum_collisions: 10_000,
            #[cfg(test)]
            commit_faults: CommitFaults::default(),
        })
    }

    /// Writes a private same-directory partial inode and publishes it by a
    /// non-overwriting hard link, adding numeric collision suffixes as needed.
    ///
    /// # Errors
    ///
    /// Returns [`AtomicSaveError`] when the name/directory is unsafe, any I/O
    /// or durability step fails, or the collision limit is exhausted.
    pub fn save(
        &self,
        directory: &Path,
        filename: &str,
        bytes: &[u8],
        create_directory: bool,
    ) -> Result<SaveReceipt, AtomicSaveError> {
        self.stage(directory, filename, bytes, create_directory)?
            .publish()
    }

    /// Writes a private same-directory partial inode without publishing it.
    ///
    /// This is the potentially blocking phase intended for a worker thread.
    /// Publication remains an explicit, short owner-thread decision through
    /// [`PreparedSave::publish`].
    ///
    /// # Errors
    ///
    /// Returns [`AtomicSaveError`] when the name/directory is unsafe or any
    /// temporary-file write, permission, or file-sync step fails.
    pub fn stage(
        &self,
        directory: &Path,
        filename: &str,
        bytes: &[u8],
        create_directory: bool,
    ) -> Result<PreparedSave, AtomicSaveError> {
        self.stage_cancellable(
            directory,
            filename,
            bytes,
            create_directory,
            &AtomicBool::new(false),
        )
    }

    /// Cancellable form of [`Self::stage`].
    ///
    /// # Errors
    ///
    /// Returns [`AtomicSaveError::Cancelled`] without publication when the
    /// cooperative flag is observed, or any regular staging error.
    pub fn stage_cancellable(
        &self,
        directory: &Path,
        filename: &str,
        bytes: &[u8],
        create_directory: bool,
        cancel: &AtomicBool,
    ) -> Result<PreparedSave, AtomicSaveError> {
        if cancel.load(Ordering::Acquire) {
            return Err(AtomicSaveError::Cancelled);
        }
        validate_filename(filename)?;
        if create_directory {
            fs::create_dir_all(directory).map_err(|source| AtomicSaveError::CreateDirectory {
                path: directory.to_path_buf(),
                source,
            })?;
        }

        let metadata =
            fs::symlink_metadata(directory).map_err(|source| AtomicSaveError::OpenDirectory {
                path: directory.to_path_buf(),
                source,
            })?;
        if !metadata.is_dir() || metadata.file_type().is_symlink() {
            return Err(AtomicSaveError::UnsafeDirectory(directory.to_path_buf()));
        }
        let directory_identity = DirectoryIdentity::from_metadata(&metadata);

        let temporary_path = directory.join(format!(".rolling-pin-{}.partial", Uuid::new_v4()));
        let mut temporary = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(self.file_mode)
            .open(&temporary_path)
            .map_err(|source| AtomicSaveError::CreateTemporary {
                path: temporary_path.clone(),
                source,
            })?;

        let prepared = PreparedSave {
            directory: directory.to_path_buf(),
            directory_identity,
            filename: filename.to_owned(),
            temporary_path: Some(temporary_path),
            bytes_written: bytes.len(),
            maximum_collisions: self.maximum_collisions,
            #[cfg(test)]
            commit_faults: self.commit_faults,
        };

        for chunk in bytes.chunks(STAGE_WRITE_CHUNK_BYTES) {
            if cancel.load(Ordering::Acquire) {
                return cancel_staged(prepared, temporary);
            }
            temporary.write_all(chunk).map_err(AtomicSaveError::Write)?;
        }
        if cancel.load(Ordering::Acquire) {
            return cancel_staged(prepared, temporary);
        }
        temporary
            .set_permissions(fs::Permissions::from_mode(self.file_mode))
            .map_err(AtomicSaveError::SetPermissions)?;
        #[cfg(test)]
        let sync_result = if self.commit_faults.sync_file {
            Err(io::Error::other("injected file sync failure"))
        } else {
            temporary.sync_all()
        };
        #[cfg(not(test))]
        let sync_result = temporary.sync_all();
        sync_result.map_err(AtomicSaveError::Sync)?;
        if cancel.load(Ordering::Acquire) {
            return cancel_staged(prepared, temporary);
        }
        drop(temporary);

        // Keep the guard live through every staging operation above. It owns
        // cleanup if an early `?` returns and becomes the successful result
        // only after the complete staged inode is closed.
        Ok(prepared)
    }

    #[cfg(test)]
    fn with_commit_faults(mut self, commit_faults: CommitFaults) -> Self {
        self.commit_faults = commit_faults;
        self
    }
}

/// A complete private file awaiting the owner's explicit publication decision.
///
/// This type is `Send`; dropping it without publishing removes its partial file
/// on a best-effort basis and never creates the destination filename.
pub struct PreparedSave {
    directory: PathBuf,
    directory_identity: DirectoryIdentity,
    filename: String,
    temporary_path: Option<PathBuf>,
    bytes_written: usize,
    maximum_collisions: u32,
    #[cfg(test)]
    commit_faults: CommitFaults,
}

impl fmt::Debug for PreparedSave {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("PreparedSave")
            .field("destination", &"<redacted>")
            .field("has_private_partial", &self.temporary_path.is_some())
            .field("bytes_written", &self.bytes_written)
            .field("maximum_collisions", &self.maximum_collisions)
            .finish_non_exhaustive()
    }
}

impl PreparedSave {
    /// Removes the private partial without publishing it.
    ///
    /// # Errors
    ///
    /// Returns [`AtomicSaveError::RemoveTemporary`] if the partial could not
    /// be removed. The drop guard makes one final best-effort retry.
    pub fn discard(mut self) -> Result<(), AtomicSaveError> {
        let Some(path) = self.temporary_path.take() else {
            return Ok(());
        };
        match fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(source) => {
                self.temporary_path = Some(path);
                Err(AtomicSaveError::RemoveTemporary(source))
            }
        }
    }

    /// Atomically publishes the staged inode under the first available
    /// collision-safe filename.
    ///
    /// Before the hard-link publication point, failures are returned as
    /// [`AtomicSaveError`] and no destination filename has been created. Once
    /// the link succeeds, this method always returns [`SaveReceipt`]; cleanup
    /// and directory-durability problems are reported as warnings on that
    /// committed receipt and must not be retried as though publication failed.
    ///
    /// # Errors
    ///
    /// Returns [`AtomicSaveError`] only before a destination link exists: when
    /// the destination directory changed, publication failed, or every
    /// collision-safe name was exhausted.
    pub fn publish(mut self) -> Result<SaveReceipt, AtomicSaveError> {
        self.revalidate_directory()?;
        let temporary_path = self.temporary_path.clone().ok_or_else(|| {
            AtomicSaveError::Publish(io::Error::other(
                "prepared save no longer owns its partial file",
            ))
        })?;

        for collision in 0..=self.maximum_collisions {
            let candidate = candidate_name(&self.directory, &self.filename, collision)?;
            match fs::hard_link(&temporary_path, &candidate) {
                Ok(()) => {
                    // The destination is committed at this point. Disarm Drop
                    // before fallible cleanup so no later result can imply the
                    // caller should retry the already-published save.
                    self.temporary_path = None;
                    let mut warnings = Vec::new();

                    #[cfg(test)]
                    let remove_result = if self.commit_faults.remove_temporary {
                        Err(io::Error::other("injected partial cleanup failure"))
                    } else {
                        fs::remove_file(&temporary_path)
                    };
                    #[cfg(not(test))]
                    let remove_result = fs::remove_file(&temporary_path);

                    if let Err(source) = remove_result {
                        warnings.push(SaveCommitWarning {
                            kind: SaveCommitWarningKind::RemoveTemporary,
                            path: temporary_path,
                            message: source.to_string(),
                        });
                    }

                    #[cfg(test)]
                    let sync_result = if self.commit_faults.sync_directory {
                        Err(io::Error::other("injected directory sync failure"))
                    } else {
                        sync_directory(&self.directory)
                    };
                    #[cfg(not(test))]
                    let sync_result = sync_directory(&self.directory);

                    if let Err(source) = sync_result {
                        warnings.push(SaveCommitWarning {
                            kind: SaveCommitWarningKind::SyncDirectory,
                            path: self.directory.clone(),
                            message: source.to_string(),
                        });
                    }

                    return Ok(SaveReceipt {
                        path: candidate,
                        bytes_written: self.bytes_written,
                        warnings,
                    });
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(source) => return Err(AtomicSaveError::Publish(source)),
            }
        }
        Err(AtomicSaveError::CollisionLimit)
    }

    fn revalidate_directory(&self) -> Result<(), AtomicSaveError> {
        let metadata = fs::symlink_metadata(&self.directory).map_err(|source| {
            AtomicSaveError::OpenDirectory {
                path: self.directory.clone(),
                source,
            }
        })?;
        if !metadata.is_dir()
            || metadata.file_type().is_symlink()
            || DirectoryIdentity::from_metadata(&metadata) != self.directory_identity
        {
            return Err(AtomicSaveError::UnsafeDirectory(self.directory.clone()));
        }
        Ok(())
    }
}

fn cancel_staged(prepared: PreparedSave, temporary: File) -> Result<PreparedSave, AtomicSaveError> {
    drop(temporary);
    prepared.discard()?;
    Err(AtomicSaveError::Cancelled)
}

impl Drop for PreparedSave {
    fn drop(&mut self) {
        if let Some(path) = self.temporary_path.take() {
            let _ = fs::remove_file(path);
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct DirectoryIdentity {
    device: u64,
    inode: u64,
}

impl DirectoryIdentity {
    fn from_metadata(metadata: &fs::Metadata) -> Self {
        Self {
            device: metadata.dev(),
            inode: metadata.ino(),
        }
    }
}

fn sync_directory(directory: &Path) -> io::Result<()> {
    File::open(directory).and_then(|directory| directory.sync_all())
}

#[derive(Clone, PartialEq, Eq)]
pub struct SaveReceipt {
    pub path: PathBuf,
    pub bytes_written: usize,
    pub warnings: Vec<SaveCommitWarning>,
}

impl fmt::Debug for SaveReceipt {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SaveReceipt")
            .field("path", &"<redacted>")
            .field("bytes_written", &self.bytes_written)
            .field(
                "warning_kinds",
                &self
                    .warnings
                    .iter()
                    .map(|warning| warning.kind)
                    .collect::<Vec<_>>(),
            )
            .finish()
    }
}

/// A post-publication problem which does not make the committed save retryable.
#[derive(Clone, PartialEq, Eq)]
pub struct SaveCommitWarning {
    pub kind: SaveCommitWarningKind,
    pub path: PathBuf,
    pub message: String,
}

impl fmt::Debug for SaveCommitWarning {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SaveCommitWarning")
            .field("kind", &self.kind)
            .field("path", &"<redacted>")
            .field("message", &"<redacted>")
            .finish()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SaveCommitWarningKind {
    RemoveTemporary,
    SyncDirectory,
}

#[cfg(test)]
#[derive(Debug, Clone, Copy, Default)]
struct CommitFaults {
    sync_file: bool,
    remove_temporary: bool,
    sync_directory: bool,
}

#[derive(Error)]
pub enum AtomicSaveError {
    #[error("save staging was cancelled before publication")]
    Cancelled,
    #[error("invalid save mode {0:#o}; screenshot files cannot be executable")]
    InvalidMode(u32),
    #[error("save filename must be a single non-hidden PNG path component")]
    InvalidFilename,
    #[error("could not create the save directory")]
    CreateDirectory { path: PathBuf, source: io::Error },
    #[error("could not inspect the save directory")]
    OpenDirectory { path: PathBuf, source: io::Error },
    #[error("save destination is not a safe directory")]
    UnsafeDirectory(PathBuf),
    #[error("could not create the private partial save file")]
    CreateTemporary { path: PathBuf, source: io::Error },
    #[error("could not write the complete PNG")]
    Write(io::Error),
    #[error("could not flush PNG data")]
    Sync(io::Error),
    #[error("could not publish PNG without overwriting")]
    Publish(io::Error),
    #[error("could not set final file permissions before publication")]
    SetPermissions(io::Error),
    #[error("could not remove the private partial file after publication")]
    RemoveTemporary(io::Error),
    #[error("could not flush the destination directory")]
    SyncDirectory(io::Error),
    #[error("too many filename collisions")]
    CollisionLimit,
}

impl fmt::Debug for AtomicSaveError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, formatter)
    }
}

fn parse_user_dir(encoded: &str, home: &Path) -> Result<PathBuf, &'static str> {
    let Some(inner) = encoded
        .strip_prefix('"')
        .and_then(|value| value.strip_suffix('"'))
    else {
        return Err("value must be double quoted");
    };
    if inner.contains(['\0', '`']) || inner.contains("$(") {
        return Err("value contains an executable or NUL construct");
    }

    let path = if inner == "$HOME" {
        home.to_path_buf()
    } else if let Some(relative) = inner.strip_prefix("$HOME/") {
        if !safe_relative_path_allow_empty(relative) {
            return Err("$HOME suffix is not a safe relative path");
        }
        relative
            .split('/')
            .filter(|part| !part.is_empty())
            .fold(home.to_path_buf(), |path, part| path.join(part))
    } else {
        if inner.contains(['$', '~', '\\']) {
            return Err("absolute value contains unsupported expansion syntax");
        }
        let absolute = PathBuf::from(inner);
        if !absolute.is_absolute()
            || absolute
                .components()
                .any(|component| matches!(component, Component::ParentDir))
        {
            return Err("value must be $HOME-relative or an absolute path without '..'");
        }
        absolute
    };
    Ok(path)
}

fn safe_relative_path(value: &str) -> bool {
    !value.is_empty()
        && !value.starts_with('/')
        && !value.contains(['\\', '\0', '$', '`', '~'])
        && value
            .split('/')
            .all(|part| !part.is_empty() && part != "." && part != "..")
}

fn safe_relative_path_allow_empty(value: &str) -> bool {
    value.is_empty() || safe_relative_path(value)
}

fn civil_date_from_unix_days(days: u64) -> (u64, u64, u64) {
    // Howard Hinnant's proleptic-Gregorian civil-from-days transform, with
    // the Unix epoch shifted to the algorithm's March-based origin.
    let shifted = days + 719_468;
    let era = shifted / 146_097;
    let day_of_era = shifted - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let mut year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let march_month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * march_month + 2) / 5 + 1;
    let month = if march_month < 10 {
        march_month + 3
    } else {
        march_month - 9
    };
    if month <= 2 {
        year += 1;
    }
    (year, month, day)
}

fn validate_filename(filename: &str) -> Result<(), AtomicSaveError> {
    let path = Path::new(filename);
    let one_component = path
        .parent()
        .is_some_and(|parent| parent.as_os_str().is_empty())
        && path.file_name().is_some();
    if !one_component
        || filename.starts_with('.')
        || !filename.to_ascii_lowercase().ends_with(".png")
        || filename.contains('\0')
    {
        return Err(AtomicSaveError::InvalidFilename);
    }
    Ok(())
}

fn candidate_name(
    directory: &Path,
    filename: &str,
    collision: u32,
) -> Result<PathBuf, AtomicSaveError> {
    if collision == 0 {
        return Ok(directory.join(filename));
    }
    let extension_start = filename
        .len()
        .checked_sub(4)
        .filter(|start| filename[*start..].eq_ignore_ascii_case(".png"))
        .ok_or(AtomicSaveError::InvalidFilename)?;
    let stem = &filename[..extension_start];
    Ok(directory.join(format!("{stem}-{}.png", collision + 1)))
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use rolling_pin_core::Config;

    use super::*;

    fn fixture_dir(name: &str) -> PathBuf {
        let directory =
            env::temp_dir().join(format!("rolling-pin-atomic-save-{name}-{}", Uuid::new_v4()));
        fs::create_dir(&directory).unwrap();
        directory
    }

    #[test]
    fn normal_formatting_redacts_complete_save_destinations_and_dynamic_messages() {
        const SECRET: &str = "PRIVATE_ANNOTATION_OR_PIXEL_TEXT_918273";
        const FULL_PATH: &str = "/private/screenshots/PRIVATE_ANNOTATION_OR_PIXEL_TEXT_918273.png";
        let target = SaveTarget {
            directory: PathBuf::from("/private/screenshots"),
            filename: format!("{SECRET}.png"),
            create_directory: true,
            file_mode: 0o600,
        };
        let mut prepared = PreparedSave {
            directory: PathBuf::from("/private/screenshots"),
            directory_identity: DirectoryIdentity {
                device: 7,
                inode: 11,
            },
            filename: format!("{SECRET}.png"),
            temporary_path: Some(PathBuf::from(format!("{FULL_PATH}.partial"))),
            bytes_written: 4,
            maximum_collisions: 10,
            commit_faults: CommitFaults::default(),
        };
        let warning = SaveCommitWarning {
            kind: SaveCommitWarningKind::SyncDirectory,
            path: PathBuf::from(FULL_PATH),
            message: SECRET.to_owned(),
        };
        let receipt = SaveReceipt {
            path: PathBuf::from(FULL_PATH),
            bytes_written: 4,
            warnings: vec![warning.clone()],
        };
        let path_error = SavePathError::Read {
            path: PathBuf::from(FULL_PATH),
            source: io::Error::other(SECRET),
        };
        let save_error = AtomicSaveError::CreateTemporary {
            path: PathBuf::from(FULL_PATH),
            source: io::Error::other(SECRET),
        };

        let formatted = [
            format!("{target:?}"),
            format!("{prepared:?}"),
            format!("{warning:?}"),
            format!("{receipt:?}"),
            format!("{path_error}"),
            format!("{path_error:?}"),
            format!("{save_error}"),
            format!("{save_error:?}"),
        ]
        .join("\n");

        assert!(formatted.len() < 1_024);
        assert!(formatted.contains("<redacted>"));
        assert!(formatted.contains("could not create the private partial save file"));
        assert!(!formatted.contains(SECRET));
        assert!(!formatted.contains(FULL_PATH));
        assert!(!formatted.contains("/private/screenshots"));
        prepared.temporary_path = None;
        drop(prepared);
    }

    #[test]
    fn publishes_complete_bytes_with_private_mode() {
        let directory = fixture_dir("private");
        let receipt = AtomicSaver::new(0o600)
            .unwrap()
            .save(&directory, "Screenshot.png", b"complete", false)
            .unwrap();

        assert_eq!(fs::read(&receipt.path).unwrap(), b"complete");
        assert_eq!(
            fs::metadata(&receipt.path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert!(receipt.warnings.is_empty());
        assert!(fs::read_dir(&directory).unwrap().all(|entry| {
            !entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .ends_with(".partial")
        }));
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn dropping_staged_save_removes_partial_without_publishing() {
        fn assert_send<T: Send>() {}
        assert_send::<PreparedSave>();

        let directory = fixture_dir("drop-before-publish");
        let prepared = AtomicSaver::new(0o600)
            .unwrap()
            .stage(&directory, "Screenshot.png", b"complete", false)
            .unwrap();
        let temporary_path = prepared.temporary_path.as_ref().unwrap().clone();

        assert!(temporary_path.exists());
        assert!(!directory.join("Screenshot.png").exists());
        drop(prepared);

        assert!(!temporary_path.exists());
        assert!(!directory.join("Screenshot.png").exists());
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn pre_cancelled_stage_creates_neither_directory_nor_partial() {
        let parent = fixture_dir("pre-cancelled");
        let directory = parent.join("Screenshots");
        let cancelled = AtomicBool::new(true);

        let error = AtomicSaver::new(0o600)
            .unwrap()
            .stage_cancellable(&directory, "Screenshot.png", b"private", true, &cancelled)
            .unwrap_err();

        assert!(matches!(error, AtomicSaveError::Cancelled));
        assert!(!directory.exists());
        fs::remove_dir_all(parent).unwrap();
    }

    #[test]
    fn staged_publication_never_overwrites_existing_files() {
        let directory = fixture_dir("staged-collision");
        fs::write(directory.join("Screenshot.png"), b"original").unwrap();
        let prepared = AtomicSaver::new(0o600)
            .unwrap()
            .stage(&directory, "Screenshot.png", b"new", false)
            .unwrap();

        assert_eq!(
            fs::read(directory.join("Screenshot.png")).unwrap(),
            b"original"
        );
        let receipt = prepared.publish().unwrap();

        assert_eq!(receipt.path.file_name().unwrap(), "Screenshot-2.png");
        assert_eq!(
            fs::read(directory.join("Screenshot.png")).unwrap(),
            b"original"
        );
        assert_eq!(fs::read(receipt.path).unwrap(), b"new");
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn file_sync_failure_prevents_publication_and_removes_the_partial() {
        let directory = fixture_dir("file-sync-failure");
        let saver = AtomicSaver::new(0o600)
            .unwrap()
            .with_commit_faults(CommitFaults {
                sync_file: true,
                ..Default::default()
            });
        let error = saver
            .stage(&directory, "Screenshot.png", b"complete", false)
            .unwrap_err();
        assert!(matches!(error, AtomicSaveError::Sync(_)));
        assert!(fs::read_dir(&directory).unwrap().next().is_none());
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn committed_save_reports_cleanup_and_durability_warnings_as_success() {
        let directory = fixture_dir("commit-warnings");
        let saver = AtomicSaver::new(0o600)
            .unwrap()
            .with_commit_faults(CommitFaults {
                remove_temporary: true,
                sync_directory: true,
                ..Default::default()
            });
        let prepared = saver
            .stage(&directory, "Screenshot.png", b"committed", false)
            .unwrap();
        let temporary_path = prepared.temporary_path.as_ref().unwrap().clone();

        let receipt = prepared.publish().unwrap();

        assert_eq!(fs::read(&receipt.path).unwrap(), b"committed");
        assert_eq!(
            receipt
                .warnings
                .iter()
                .map(|warning| warning.kind)
                .collect::<Vec<_>>(),
            vec![
                SaveCommitWarningKind::RemoveTemporary,
                SaveCommitWarningKind::SyncDirectory,
            ]
        );
        assert!(temporary_path.exists());
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn collisions_never_overwrite_existing_files() {
        let directory = fixture_dir("collision");
        fs::write(directory.join("Screenshot.png"), b"original").unwrap();
        let receipt = AtomicSaver::new(0o600)
            .unwrap()
            .save(&directory, "Screenshot.png", b"new", false)
            .unwrap();

        assert_eq!(
            fs::read(directory.join("Screenshot.png")).unwrap(),
            b"original"
        );
        assert_eq!(receipt.path.file_name().unwrap(), "Screenshot-2.png");
        assert_eq!(fs::read(receipt.path).unwrap(), b"new");
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn collision_suffix_preserves_mixed_case_png_inputs_safely() {
        let directory = fixture_dir("mixed-case-collision");
        fs::write(directory.join("Screenshot.PnG"), b"original").unwrap();

        let receipt = AtomicSaver::new(0o600)
            .unwrap()
            .save(&directory, "Screenshot.PnG", b"new", false)
            .unwrap();

        assert_eq!(receipt.path.file_name().unwrap(), "Screenshot-2.png");
        assert_eq!(
            fs::read(directory.join("Screenshot.PnG")).unwrap(),
            b"original"
        );
        assert_eq!(fs::read(receipt.path).unwrap(), b"new");
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn refuses_path_traversal_and_hidden_names() {
        let saver = AtomicSaver::new(0o600).unwrap();
        let directory = Path::new("/tmp");
        for filename in [
            "../secret.png",
            "/tmp/secret.png",
            ".secret.png",
            "image.jpg",
        ] {
            assert!(matches!(
                saver.save(directory, filename, b"x", false),
                Err(AtomicSaveError::InvalidFilename)
            ));
        }
    }

    #[test]
    fn xdg_user_dirs_are_parsed_without_shell_expansion() {
        let home = Path::new("/home/tester");
        let mut roots = XdgSaveRoots::fallback(home);
        roots
            .apply_user_dirs(
                home,
                r#"
                    # Generated by xdg-user-dirs-update
                    XDG_PICTURES_DIR="$HOME/Media/Pictures"
                    XDG_DOCUMENTS_DIR="/srv/tester/Documents"
                    XDG_MUSIC_DIR="$HOME/Music"
                "#,
            )
            .unwrap();

        assert_eq!(roots.pictures, Path::new("/home/tester/Media/Pictures"));
        assert_eq!(roots.documents, Path::new("/srv/tester/Documents"));
        assert_eq!(
            roots.resolve("xdg-pictures:Screenshots/Work").unwrap(),
            Path::new("/home/tester/Media/Pictures/Screenshots/Work")
        );
        assert!(roots.resolve("xdg-pictures:../private").is_err());
        assert!(
            roots
                .apply_user_dirs(home, "XDG_DESKTOP_DIR=\"$(touch /tmp/no)\"\n")
                .is_err()
        );
    }

    #[test]
    fn utc_filename_rendering_is_deterministic_and_calendar_correct() {
        let epoch = SaveTimestamp::from_unix_seconds(0);
        assert_eq!(
            epoch.render_filename("Screenshot_{date}_{time}.png"),
            "Screenshot_1970-01-01_00-00-00.png"
        );

        let leap_day = SaveTimestamp::from_unix_seconds(951_782_400);
        assert_eq!(
            leap_day.render_filename("{date}_{time}.png"),
            "2000-02-29_00-00-00.png"
        );
    }

    #[test]
    fn save_target_resolves_validated_config_and_publishes() {
        let directory = fixture_dir("resolved-target");
        let roots = XdgSaveRoots {
            pictures: directory.clone(),
            documents: directory.clone(),
            download: directory.clone(),
            desktop: directory.clone(),
        };
        let config = Config::default();
        let target =
            SaveTarget::from_config(&config.save, &roots, SaveTimestamp::from_unix_seconds(0))
                .unwrap();
        let receipt = target.save(b"png").unwrap();

        assert_eq!(
            receipt.path,
            directory.join("Rolling Pin/1970/01/01/Pin_1970-01-01_00-00-00.png")
        );
        assert_eq!(
            receipt.path.file_name().unwrap(),
            "Pin_1970-01-01_00-00-00.png"
        );
        assert_eq!(fs::read(receipt.path).unwrap(), b"png");
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn save_directories_follow_each_save_date_and_preserve_custom_paths() {
        let roots = XdgSaveRoots::fallback(Path::new("/home/tester"));
        let mut config = Config::default().save;
        for (seconds, expected) in [
            (951_782_400, "/home/tester/Pictures/Rolling Pin/2000/02/29"),
            (951_868_800, "/home/tester/Pictures/Rolling Pin/2000/03/01"),
            (978_307_200, "/home/tester/Pictures/Rolling Pin/2001/01/01"),
        ] {
            let target =
                SaveTarget::from_config(&config, &roots, SaveTimestamp::from_unix_seconds(seconds))
                    .unwrap();
            assert_eq!(target.directory, Path::new(expected));
        }
        config.directory = "xdg-documents:Captures/Work".to_owned();
        let target =
            SaveTarget::from_config(&config, &roots, SaveTimestamp::from_unix_seconds(0)).unwrap();
        assert_eq!(
            target.directory,
            Path::new("/home/tester/Documents/Captures/Work")
        );
    }

    #[test]
    fn save_as_target_never_overwrites_the_selected_or_imported_file() {
        let directory = fixture_dir("save-as-target");
        let selected = directory.join("Imported.png");
        fs::write(&selected, b"original").unwrap();
        let config = Config::default();
        let target = SaveTarget::from_path(&selected, &config.save).unwrap();
        let receipt = target.save(b"edited").unwrap();

        assert_eq!(fs::read(&selected).unwrap(), b"original");
        assert_eq!(receipt.path.file_name().unwrap(), "Imported-2.png");
        assert_eq!(fs::read(&receipt.path).unwrap(), b"edited");
        assert!(matches!(
            SaveTarget::from_path(Path::new("relative.png"), &config.save),
            Err(SavePathError::InvalidSelectedPath)
        ));
        fs::remove_dir_all(directory).unwrap();
    }
}
