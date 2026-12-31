use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;

use crate::paths::{RuntimePathError, RuntimePaths};
use rustix::fs::{FlockOperation, flock};
use thiserror::Error;

/// Live singleton lock plus the canonical control listener.
#[derive(Debug)]
pub struct DaemonEndpoint {
    listener: UnixListener,
    _lock: File,
    socket_path: PathBuf,
    socket_identity: (u64, u64),
}

impl DaemonEndpoint {
    /// Acquires the singleton lock and binds the private control socket.
    ///
    /// # Errors
    ///
    /// Returns [`EndpointError`] when another daemon owns the lock, runtime
    /// paths fail validation, or socket creation and permission checks fail.
    pub fn bind(paths: &RuntimePaths) -> Result<Self, EndpointError> {
        paths.ensure_socket_dir()?;
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(paths.lock_file())
            .map_err(EndpointError::LockFile)?;
        flock(&lock, FlockOperation::NonBlockingLockExclusive).map_err(|error| {
            if error == rustix::io::Errno::WOULDBLOCK {
                EndpointError::AlreadyRunning
            } else {
                EndpointError::Lock(error)
            }
        })?;

        match paths.validate_bind_target() {
            Ok(()) => {}
            Err(RuntimePathError::SocketAlreadyExists { .. }) => {
                remove_proven_stale_socket(paths)?;
            }
            Err(error) => return Err(EndpointError::Runtime(error)),
        }

        let listener = UnixListener::bind(paths.control_socket()).map_err(EndpointError::Bind)?;
        if let Err(error) =
            fs::set_permissions(paths.control_socket(), fs::Permissions::from_mode(0o600))
        {
            let _ = fs::remove_file(paths.control_socket());
            return Err(EndpointError::Permissions(error));
        }
        if let Err(error) = paths.validate_control_socket() {
            let _ = fs::remove_file(paths.control_socket());
            return Err(EndpointError::Runtime(error));
        }
        let metadata =
            fs::symlink_metadata(paths.control_socket()).map_err(EndpointError::Metadata)?;
        Ok(Self {
            listener,
            _lock: lock,
            socket_path: paths.control_socket().to_path_buf(),
            socket_identity: (metadata.dev(), metadata.ino()),
        })
    }

    pub const fn listener(&self) -> &UnixListener {
        &self.listener
    }

    /// Duplicates the listener handle for the control acceptor thread.
    ///
    /// # Errors
    ///
    /// Returns the operating-system duplication error.
    pub fn try_clone_listener(&self) -> io::Result<UnixListener> {
        self.listener.try_clone()
    }
}

impl Drop for DaemonEndpoint {
    fn drop(&mut self) {
        let Ok(metadata) = fs::symlink_metadata(&self.socket_path) else {
            return;
        };
        if (metadata.dev(), metadata.ino()) == self.socket_identity {
            let _ = fs::remove_file(&self.socket_path);
        }
    }
}

#[derive(Debug, Error)]
pub enum EndpointError {
    #[error(transparent)]
    Runtime(#[from] RuntimePathError),
    #[error("another rolling-pind process owns the runtime singleton")]
    AlreadyRunning,
    #[error("could not open the daemon lock file: {0}")]
    LockFile(io::Error),
    #[error("could not lock the daemon singleton: {0}")]
    Lock(rustix::io::Errno),
    #[error("could not bind the control socket: {0}")]
    Bind(io::Error),
    #[error("could not restrict control-socket permissions: {0}")]
    Permissions(io::Error),
    #[error("could not inspect the bound control socket: {0}")]
    Metadata(io::Error),
    #[error("an existing validated socket did not accept a probe, but could not be removed: {0}")]
    RemoveStale(io::Error),
    #[error("could not probe an existing control socket safely: {0}")]
    Probe(io::Error),
}

fn remove_proven_stale_socket(paths: &RuntimePaths) -> Result<(), EndpointError> {
    match UnixStream::connect(paths.control_socket()) {
        Ok(_) => return Err(EndpointError::AlreadyRunning),
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::ConnectionRefused | io::ErrorKind::NotFound
            ) => {}
        Err(error) => return Err(EndpointError::Probe(error)),
    }

    // Revalidate immediately before removal. The singleton lock prevents a
    // cooperating daemon from racing this cleanup; type/owner/mode checks keep
    // an unrelated entry out of scope.
    paths.validate_control_socket()?;
    fs::remove_file(paths.control_socket()).map_err(EndpointError::RemoveStale)
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use uuid::Uuid;

    use super::*;

    fn runtime_root() -> PathBuf {
        let root = std::env::temp_dir().join(format!("rolling-pin-runtime-{}", Uuid::new_v4()));
        fs::create_dir(&root).unwrap();
        fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
        root
    }

    #[test]
    fn singleton_owns_and_cleans_only_its_socket() {
        let root = runtime_root();
        let paths = RuntimePaths::from_xdg_runtime_dir(&root).unwrap();
        let endpoint = DaemonEndpoint::bind(&paths).unwrap();
        assert!(paths.control_socket().exists());
        assert!(matches!(
            DaemonEndpoint::bind(&paths),
            Err(EndpointError::AlreadyRunning)
        ));
        drop(endpoint);
        assert!(!paths.control_socket().exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn refuses_to_remove_a_non_socket_bind_target() {
        let root = runtime_root();
        let paths = RuntimePaths::from_xdg_runtime_dir(&root).unwrap();
        paths.ensure_socket_dir().unwrap();
        fs::write(paths.control_socket(), b"do not remove").unwrap();
        fs::set_permissions(paths.control_socket(), fs::Permissions::from_mode(0o600)).unwrap();

        assert!(DaemonEndpoint::bind(&paths).is_err());
        assert_eq!(fs::read(paths.control_socket()).unwrap(), b"do not remove");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn removes_a_validated_stale_socket_after_failed_probe() {
        let root = runtime_root();
        let paths = RuntimePaths::from_xdg_runtime_dir(&root).unwrap();
        paths.ensure_socket_dir().unwrap();
        let stale = UnixListener::bind(paths.control_socket()).unwrap();
        fs::set_permissions(paths.control_socket(), fs::Permissions::from_mode(0o600)).unwrap();
        drop(stale);

        let endpoint = DaemonEndpoint::bind(&paths).unwrap();
        assert!(paths.control_socket().exists());
        drop(endpoint);
        fs::remove_dir_all(root).unwrap();
    }
}
