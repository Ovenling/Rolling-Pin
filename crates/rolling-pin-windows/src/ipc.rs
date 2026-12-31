//! One local socket per Windows sign-in session, under the user's private profile.
//! The connection protocol and deadlines are shared with the Unix client.
use crate::message;
use rolling_pin_core::protocol::{Request, Response, read_frame, read_frame_timeout, write_frame};
use std::{
    env,
    fs::{self, File},
    io::{self, Read},
    os::windows::io::AsRawHandle,
    path::{Path, PathBuf},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};
use uds_windows::{UnixListener, UnixStream};
use windows_sys::Win32::{
    Foundation::HWND,
    UI::WindowsAndMessaging::{PostMessageW, WM_APP},
};

pub(crate) const INCOMING: u32 = WM_APP + 1;
const DEADLINE: Duration = Duration::from_secs(60);
pub struct RuntimePaths {
    directory: PathBuf,
    socket: PathBuf,
}

impl RuntimePaths {
    pub fn discover() -> Result<Self, String> {
        let directory =
            PathBuf::from(env::var_os("LOCALAPPDATA").ok_or("LOCALAPPDATA is unavailable")?)
                .join("ing.ovenl.rolling_pin");
        if !directory.is_absolute() {
            return Err("Local application data must be an absolute path".into());
        }
        let session = ovenling_windows::session_id().map_err(message)?;
        let socket = directory.join(format!("pins-{session}.sock"));
        Ok(Self { directory, socket })
    }
    pub fn ensure_socket_dir(&self) -> io::Result<()> {
        fs::create_dir_all(&self.directory)
    }
    pub fn socket_dir(&self) -> &Path {
        &self.directory
    }
}

pub(crate) fn log_startup_error(error: &str) {
    if let Ok(paths) = RuntimePaths::discover() {
        let _ = fs::write(paths.directory.join("daemon.log"), error);
    }
}

pub fn connect(paths: &RuntimePaths, autostart: bool) -> Result<Option<UnixStream>, String> {
    // Winsock may report WSAENETDOWN for a missing AF_UNIX endpoint.
    // Check for the socket entry first, without following its reparse point.
    match fs::symlink_metadata(&paths.socket) {
        Ok(_) => match UnixStream::connect(&paths.socket) {
            Ok(stream) => return Ok(Some(stream)),
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::NotFound
                        | io::ErrorKind::ConnectionRefused
                        | io::ErrorKind::AddrNotAvailable
                        | io::ErrorKind::NetworkDown
                ) => {}
            Err(e) => return Err(message(e)),
        },
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(message(e)),
    }
    if !autostart {
        return Ok(None);
    }
    paths.ensure_socket_dir().map_err(message)?;
    let program = env::current_exe()
        .map_err(message)?
        .with_file_name("rolling-pind.exe");
    let child = ovenling_windows::start_background(&program).map_err(message)?;
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        if let Ok(stream) = UnixStream::connect(&paths.socket) {
            return Ok(Some(stream));
        }
        let mut status = 0;
        // SAFETY: child is a live process handle and status is writable.
        if unsafe {
            windows_sys::Win32::System::Threading::GetExitCodeProcess(
                child.as_raw_handle(),
                &mut status,
            )
        } == 0
        {
            return Err(message(io::Error::last_os_error()));
        }
        if status != windows_sys::Win32::Foundation::STILL_ACTIVE as u32 && status != 0 {
            return Err(format!(
                "Rolling Pin could not start. See {}",
                paths.directory.join("daemon.log").display()
            ));
        }
        if Instant::now() >= deadline {
            return Err("Rolling Pin did not start in time".into());
        }
        thread::sleep(Duration::from_millis(35));
    }
}

pub(crate) fn launch(path: Option<PathBuf>) -> Result<(), String> {
    let paths = RuntimePaths::discover()?;
    let mut stream = connect(&paths, true)?.ok_or("Rolling Pin did not start")?;
    stream.set_read_timeout(Some(DEADLINE)).map_err(message)?;
    stream
        .set_write_timeout(Some(Duration::from_secs(2)))
        .map_err(message)?;
    let request = Request::Pin {
        clipboard: path.is_none(),
        path: path.unwrap_or_default(),
        output: None,
        width: None,
        height: None,
        x: None,
        y: None,
    };
    write_frame(&mut stream, &request).map_err(message)?;
    let response: Response =
        serde_json::from_slice(&read_frame_timeout(&mut stream, DEADLINE).map_err(message)?)
            .map_err(message)?;
    if response.ok {
        Ok(())
    } else {
        Err(response.error.unwrap_or_else(|| "Pin failed".into()))
    }
}

pub(crate) enum Event {
    Incoming(Request, UnixStream),
    Released,
}
pub(crate) struct Endpoint {
    _lock: File,
    path: PathBuf,
    listener: Option<UnixListener>,
    incoming: mpsc::Receiver<Event>,
    sender: mpsc::SyncSender<Event>,
}

impl Endpoint {
    pub(crate) fn bind() -> Result<Option<Self>, String> {
        let paths = RuntimePaths::discover()?;
        paths.ensure_socket_dir().map_err(message)?;
        let lock = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(paths.socket.with_extension("lock"))
            .map_err(message)?;
        match lock.try_lock() {
            Ok(()) => {}
            Err(std::fs::TryLockError::WouldBlock) => return Ok(None),
            Err(std::fs::TryLockError::Error(e)) => return Err(message(e)),
        }
        if let Err(e) = fs::remove_file(&paths.socket)
            && e.kind() != io::ErrorKind::NotFound
        {
            return Err(message(e));
        }
        let listener = UnixListener::bind(&paths.socket).map_err(message)?;
        let (sender, incoming) = mpsc::sync_channel(32);
        Ok(Some(Self {
            _lock: lock,
            path: paths.socket,
            listener: Some(listener),
            sender,
            incoming,
        }))
    }
    pub(crate) fn listen(&mut self, hwnd: HWND) -> Result<(), String> {
        let target = hwnd as usize;
        let listener = self.listener.take().expect("only one listener");
        let sender = self.sender.clone();
        thread::Builder::new()
            .name("pin-control".into())
            .spawn(move || {
                for accepted in listener.incoming() {
                    let Ok(mut stream) = accepted else { continue };
                    if stream
                        .set_read_timeout(Some(Duration::from_secs(2)))
                        .is_err()
                        || stream
                            .set_write_timeout(Some(Duration::from_secs(2)))
                            .is_err()
                    {
                        continue;
                    }
                    let Ok(bytes) = read_frame(&mut stream) else {
                        continue;
                    };
                    let Ok(request) = serde_json::from_slice(&bytes) else {
                        continue;
                    };
                    if sender.send(Event::Incoming(request, stream)).is_err() {
                        break;
                    }
                    wake(target);
                }
            })
            .map_err(message)?;
        Ok(())
    }
    pub(crate) fn next(&self) -> Option<Event> {
        self.incoming.try_recv().ok()
    }
    pub(crate) fn watch_hold(&self, mut stream: UnixStream, hwnd: HWND) -> Result<(), String> {
        let sender = self.sender.clone();
        let target = hwnd as usize;
        stream.set_read_timeout(None).map_err(message)?;
        thread::Builder::new()
            .name("pin-capture-hold".into())
            .spawn(move || {
                let _ = stream.read(&mut [0u8]);
                if sender.send(Event::Released).is_ok() {
                    wake(target);
                }
            })
            .map_err(message)?;
        Ok(())
    }
}

impl Drop for Endpoint {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}
fn wake(target: usize) {
    // SAFETY: the handle is an opaque integer; no borrowed data crosses threads.
    unsafe {
        PostMessageW(target as HWND, INCOMING, 0, 0);
    }
}
