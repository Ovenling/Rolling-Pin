use std::env;
use std::fs::{self, Metadata, Permissions};
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};

use thiserror::Error;

/// Private application directory below `XDG_RUNTIME_DIR`.
pub const APP_RUNTIME_DIR: &str = "ing.ovenl.rolling_pin";
/// Daemon control-socket filename.
pub const CONTROL_SOCKET_NAME: &str = "control.sock";
/// Runtime singleton-lock filename.
pub const LOCK_FILE_NAME: &str = "daemon.lock";
const PRIVATE_DIR_MODE: u32 = 0o700;
const PRIVATE_SOCKET_MODE: u32 = 0o600;
// Linux sockaddr_un::sun_path has 108 bytes including the trailing NUL.
const MAX_LINUX_SOCKET_PATH_LEN: usize = 107;

/// Canonical runtime paths derived from one trusted XDG runtime root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimePaths {
    runtime_root: PathBuf,
    socket_dir: PathBuf,
    control_socket: PathBuf,
    lock_file: PathBuf,
}

impl RuntimePaths {
    /// Derives runtime paths from the process's `XDG_RUNTIME_DIR`.
    ///
    /// # Errors
    ///
    /// Returns [`RuntimePathError`] when the environment variable is absent or
    /// does not produce a safe absolute control-socket path.
    pub fn discover() -> Result<Self, RuntimePathError> {
        let runtime_root =
            env::var_os("XDG_RUNTIME_DIR").ok_or(RuntimePathError::MissingXdgRuntimeDir)?;
        Self::from_xdg_runtime_dir(runtime_root)
    }

    /// Derives fixed child paths without touching the filesystem.
    ///
    /// # Errors
    ///
    /// Returns [`RuntimePathError`] for relative, traversing, or overlong paths.
    pub fn from_xdg_runtime_dir(runtime_root: impl AsRef<Path>) -> Result<Self, RuntimePathError> {
        let runtime_root = runtime_root.as_ref();
        if !runtime_root.is_absolute() {
            return Err(RuntimePathError::RuntimeRootNotAbsolute {
                path: runtime_root.to_path_buf(),
            });
        }
        if runtime_root
            .components()
            .any(|component| matches!(component, Component::CurDir | Component::ParentDir))
        {
            return Err(RuntimePathError::UnsafeRuntimeRoot {
                path: runtime_root.to_path_buf(),
            });
        }

        let runtime_root = runtime_root.to_path_buf();
        let socket_dir = runtime_root.join(APP_RUNTIME_DIR);
        let control_socket = socket_dir.join(CONTROL_SOCKET_NAME);
        if control_socket.as_os_str().as_bytes().len() > MAX_LINUX_SOCKET_PATH_LEN {
            return Err(RuntimePathError::SocketPathTooLong {
                path: control_socket,
                max: MAX_LINUX_SOCKET_PATH_LEN,
            });
        }
        let control_socket = socket_dir.join(CONTROL_SOCKET_NAME);
        let lock_file = socket_dir.join(LOCK_FILE_NAME);

        Ok(Self {
            runtime_root,
            socket_dir,
            control_socket,
            lock_file,
        })
    }

    pub fn runtime_root(&self) -> &Path {
        &self.runtime_root
    }

    pub fn socket_dir(&self) -> &Path {
        &self.socket_dir
    }

    pub fn control_socket(&self) -> &Path {
        &self.control_socket
    }

    pub fn lock_file(&self) -> &Path {
        &self.lock_file
    }

    /// Validates that `XDG_RUNTIME_DIR` is a private directory owned by the
    /// effective user. Symlinks are never followed by this check.
    ///
    /// # Errors
    ///
    /// Returns [`RuntimePathError`] when metadata, ownership, type, or mode is
    /// not the required private runtime-directory shape.
    pub fn validate_runtime_root(&self) -> Result<(), RuntimePathError> {
        let metadata = symlink_metadata(&self.runtime_root, "inspect runtime root")?;
        validate_directory(&self.runtime_root, &metadata, PRIVATE_DIR_MODE)
    }

    /// Creates the application socket directory if absent and then validates
    /// it. Existing entries are never replaced or removed.
    ///
    /// # Errors
    ///
    /// Returns [`RuntimePathError`] when creation fails or either directory is
    /// not private, owned by the effective user, and free of symlinks.
    pub fn ensure_socket_dir(&self) -> Result<(), RuntimePathError> {
        self.validate_runtime_root()?;
        let mut builder = fs::DirBuilder::new();
        builder.mode(PRIVATE_DIR_MODE);
        match builder.create(&self.socket_dir) {
            Ok(()) => {
                fs::set_permissions(&self.socket_dir, Permissions::from_mode(PRIVATE_DIR_MODE))
                    .map_err(|source| RuntimePathError::Io {
                        operation: "set socket-directory permissions",
                        path: self.socket_dir.clone(),
                        source,
                    })?;
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(source) => {
                return Err(RuntimePathError::Io {
                    operation: "create socket directory",
                    path: self.socket_dir.clone(),
                    source,
                });
            }
        }
        self.validate_socket_dir()
    }

    /// Validates the existing private socket directory without following a
    /// symlink.
    ///
    /// # Errors
    ///
    /// Returns [`RuntimePathError`] when the runtime or application directory
    /// fails its type, ownership, symlink, or mode checks.
    pub fn validate_socket_dir(&self) -> Result<(), RuntimePathError> {
        self.validate_runtime_root()?;
        let metadata = symlink_metadata(&self.socket_dir, "inspect socket directory")?;
        validate_directory(&self.socket_dir, &metadata, PRIVATE_DIR_MODE)
    }

    /// Validates that the fixed bind target is absent.
    ///
    /// A valid existing socket produces [`RuntimePathError::SocketAlreadyExists`]
    /// so the daemon can perform a live-socket probe. This function never
    /// deletes or replaces any entry.
    ///
    /// # Errors
    ///
    /// Returns [`RuntimePathError`] when the parent directory is unsafe, the
    /// target exists, or the target cannot be inspected safely.
    pub fn validate_bind_target(&self) -> Result<(), RuntimePathError> {
        self.validate_socket_dir()?;
        match fs::symlink_metadata(&self.control_socket) {
            Ok(metadata) => {
                validate_socket(&self.control_socket, &metadata)?;
                Err(RuntimePathError::SocketAlreadyExists {
                    path: self.control_socket.clone(),
                })
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(source) => Err(RuntimePathError::Io {
                operation: "inspect control-socket bind target",
                path: self.control_socket.clone(),
                source,
            }),
        }
    }

    /// Validates an existing control socket before a client connects to it.
    ///
    /// # Errors
    ///
    /// Returns [`RuntimePathError`] unless the socket and its parent directory
    /// have the required type, owner, and private modes.
    pub fn validate_control_socket(&self) -> Result<(), RuntimePathError> {
        self.validate_socket_dir()?;
        let metadata = symlink_metadata(&self.control_socket, "inspect control socket")?;
        validate_socket(&self.control_socket, &metadata)
    }
}

/// Runtime path or metadata validation failure.
#[derive(Debug, Error)]
pub enum RuntimePathError {
    #[error("XDG_RUNTIME_DIR is not set")]
    MissingXdgRuntimeDir,
    #[error("XDG_RUNTIME_DIR must be absolute: {path}", path = .path.display())]
    RuntimeRootNotAbsolute { path: PathBuf },
    #[error("XDG_RUNTIME_DIR contains a '.' or '..' component: {path}", path = .path.display())]
    UnsafeRuntimeRoot { path: PathBuf },
    #[error("control socket path exceeds the Linux limit of {max} bytes: {path}", path = .path.display())]
    SocketPathTooLong { path: PathBuf, max: usize },
    #[error("{path} must be {expected}, found {actual}", path = .path.display())]
    WrongFileType {
        path: PathBuf,
        expected: &'static str,
        actual: &'static str,
    },
    #[error("{path} is owned by uid {actual_uid}, expected uid {expected_uid}", path = .path.display())]
    WrongOwner {
        path: PathBuf,
        expected_uid: u32,
        actual_uid: u32,
    },
    #[error("{path} has mode {actual:#05o}, expected {expected:#05o}", path = .path.display())]
    WrongMode {
        path: PathBuf,
        expected: u32,
        actual: u32,
    },
    #[error("a validated control socket already exists at {path}; probe it before any cleanup", path = .path.display())]
    SocketAlreadyExists { path: PathBuf },
    #[error("could not {operation} at {path}", path = .path.display())]
    Io {
        operation: &'static str,
        path: PathBuf,
        #[source]
        source: io::Error,
    },
}

fn symlink_metadata(path: &Path, operation: &'static str) -> Result<Metadata, RuntimePathError> {
    fs::symlink_metadata(path).map_err(|source| RuntimePathError::Io {
        operation,
        path: path.to_path_buf(),
        source,
    })
}

fn validate_directory(
    path: &Path,
    metadata: &Metadata,
    expected_mode: u32,
) -> Result<(), RuntimePathError> {
    if !metadata.file_type().is_dir() {
        return Err(RuntimePathError::WrongFileType {
            path: path.to_path_buf(),
            expected: "a directory",
            actual: file_type_name(metadata),
        });
    }
    validate_owner_and_mode(path, metadata, expected_mode)
}

fn validate_socket(path: &Path, metadata: &Metadata) -> Result<(), RuntimePathError> {
    if !metadata.file_type().is_socket() {
        return Err(RuntimePathError::WrongFileType {
            path: path.to_path_buf(),
            expected: "a Unix-domain socket",
            actual: file_type_name(metadata),
        });
    }
    validate_owner_and_mode(path, metadata, PRIVATE_SOCKET_MODE)
}

fn validate_owner_and_mode(
    path: &Path,
    metadata: &Metadata,
    expected_mode: u32,
) -> Result<(), RuntimePathError> {
    let expected_uid = rustix::process::geteuid().as_raw();
    if metadata.uid() != expected_uid {
        return Err(RuntimePathError::WrongOwner {
            path: path.to_path_buf(),
            expected_uid,
            actual_uid: metadata.uid(),
        });
    }

    let actual_mode = metadata.mode() & 0o777;
    if actual_mode != expected_mode {
        return Err(RuntimePathError::WrongMode {
            path: path.to_path_buf(),
            expected: expected_mode,
            actual: actual_mode,
        });
    }
    Ok(())
}

fn file_type_name(metadata: &Metadata) -> &'static str {
    let file_type = metadata.file_type();
    if file_type.is_symlink() {
        "a symbolic link"
    } else if file_type.is_file() {
        "a regular file"
    } else if file_type.is_dir() {
        "a directory"
    } else if file_type.is_socket() {
        "a Unix-domain socket"
    } else if file_type.is_fifo() {
        "a FIFO"
    } else if file_type.is_block_device() {
        "a block device"
    } else if file_type.is_char_device() {
        "a character device"
    } else {
        "an unknown file type"
    }
}

#[cfg(test)]
mod tests {
    use std::fs::File;
    use std::os::unix::fs::symlink;
    use std::os::unix::net::UnixListener;

    use uuid::Uuid;

    use super::*;

    #[derive(Debug)]
    struct TestDir(PathBuf);

    impl TestDir {
        fn new() -> Self {
            let path = env::temp_dir().join(format!("rolling-pin-ipc-test-{}", Uuid::new_v4()));
            fs::create_dir(&path).unwrap();
            fs::set_permissions(&path, Permissions::from_mode(PRIVATE_DIR_MODE)).unwrap();
            Self(path)
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn fixed_paths_are_derived_from_an_absolute_root() {
        let root = TestDir::new();
        let paths = RuntimePaths::from_xdg_runtime_dir(&root.0).unwrap();

        assert_eq!(paths.runtime_root(), root.0);
        assert_eq!(paths.socket_dir(), root.0.join(APP_RUNTIME_DIR));
        assert_eq!(
            paths.control_socket(),
            root.0.join(APP_RUNTIME_DIR).join(CONTROL_SOCKET_NAME)
        );
        assert_eq!(
            paths.lock_file(),
            root.0.join(APP_RUNTIME_DIR).join(LOCK_FILE_NAME)
        );
    }

    #[test]
    fn relative_and_parent_traversal_roots_are_rejected() {
        assert!(matches!(
            RuntimePaths::from_xdg_runtime_dir("relative"),
            Err(RuntimePathError::RuntimeRootNotAbsolute { .. })
        ));
        assert!(matches!(
            RuntimePaths::from_xdg_runtime_dir("/tmp/../run/user"),
            Err(RuntimePathError::UnsafeRuntimeRoot { .. })
        ));
    }

    #[test]
    fn socket_path_length_is_checked_before_filesystem_access() {
        let root = PathBuf::from("/").join("x".repeat(MAX_LINUX_SOCKET_PATH_LEN));
        assert!(matches!(
            RuntimePaths::from_xdg_runtime_dir(root),
            Err(RuntimePathError::SocketPathTooLong { .. })
        ));
    }

    #[test]
    fn socket_directory_is_created_private_and_revalidated() {
        let root = TestDir::new();
        let paths = RuntimePaths::from_xdg_runtime_dir(&root.0).unwrap();
        paths.ensure_socket_dir().unwrap();
        paths.ensure_socket_dir().unwrap();

        let metadata = fs::symlink_metadata(paths.socket_dir()).unwrap();
        assert_eq!(metadata.mode() & 0o777, PRIVATE_DIR_MODE);
    }

    #[test]
    fn insecure_directory_mode_is_rejected() {
        let root = TestDir::new();
        let paths = RuntimePaths::from_xdg_runtime_dir(&root.0).unwrap();
        fs::create_dir(paths.socket_dir()).unwrap();
        fs::set_permissions(paths.socket_dir(), Permissions::from_mode(0o755)).unwrap();

        assert!(matches!(
            paths.validate_socket_dir(),
            Err(RuntimePathError::WrongMode {
                expected: PRIVATE_DIR_MODE,
                actual: 0o755,
                ..
            })
        ));
    }

    #[test]
    fn socket_directory_symlink_is_never_followed() {
        let root = TestDir::new();
        let outside = TestDir::new();
        let paths = RuntimePaths::from_xdg_runtime_dir(&root.0).unwrap();
        symlink(&outside.0, paths.socket_dir()).unwrap();

        assert!(matches!(
            paths.validate_socket_dir(),
            Err(RuntimePathError::WrongFileType {
                actual: "a symbolic link",
                ..
            })
        ));
    }

    #[test]
    fn bind_target_validation_never_deletes_an_existing_entry() {
        let root = TestDir::new();
        let paths = RuntimePaths::from_xdg_runtime_dir(&root.0).unwrap();
        paths.ensure_socket_dir().unwrap();
        File::create(paths.control_socket()).unwrap();

        assert!(matches!(
            paths.validate_bind_target(),
            Err(RuntimePathError::WrongFileType {
                actual: "a regular file",
                ..
            })
        ));
        assert!(paths.control_socket().exists());
    }

    #[test]
    fn private_owned_socket_passes_client_validation_but_blocks_binding() {
        let root = TestDir::new();
        let paths = RuntimePaths::from_xdg_runtime_dir(&root.0).unwrap();
        paths.ensure_socket_dir().unwrap();
        let _listener = UnixListener::bind(paths.control_socket()).unwrap();
        fs::set_permissions(
            paths.control_socket(),
            Permissions::from_mode(PRIVATE_SOCKET_MODE),
        )
        .unwrap();

        paths.validate_control_socket().unwrap();
        assert!(matches!(
            paths.validate_bind_target(),
            Err(RuntimePathError::SocketAlreadyExists { .. })
        ));
        assert!(paths.control_socket().exists());
    }

    #[test]
    fn absent_bind_target_is_accepted() {
        let root = TestDir::new();
        let paths = RuntimePaths::from_xdg_runtime_dir(&root.0).unwrap();
        paths.ensure_socket_dir().unwrap();
        paths.validate_bind_target().unwrap();
    }
}
