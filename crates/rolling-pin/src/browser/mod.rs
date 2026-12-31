//! Firefox and Chrome native messaging for pinning displayed images.
mod image_transfer;
mod registration;

use rolling_pin::image_source::{MAX_DOWNLOAD_BYTES, download_http_image, is_http_image_url};
use serde::{Deserialize, Serialize};
use std::{
    env,
    fs::File,
    io::{self, Read, Seek, Write},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

#[cfg(windows)]
const CLI: &str = "rolling-pin.exe";
#[cfg(not(windows))]
const CLI: &str = "rolling-pin";

const USAGE: &str =
    "rolling-pin-browser-host install [--chrome-id ID]\nrolling-pin-browser-host uninstall";
const MAX_MESSAGE_BYTES: usize = 64 * 1024;

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case", deny_unknown_fields)]
enum Request {
    PinImage { url: String },
    PinImageBytes { size: usize },
}

#[derive(Serialize)]
struct Reply {
    ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pin_id: Option<uuid::Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<&'static str>,
}

impl From<Result<uuid::Uuid, &'static str>> for Reply {
    fn from(result: Result<uuid::Uuid, &'static str>) -> Self {
        match result {
            Ok(pin_id) => Self {
                ok: true,
                pin_id: Some(pin_id),
                error: None,
            },
            Err(error) => Self {
                ok: false,
                pin_id: None,
                error: Some(error),
            },
        }
    }
}

pub fn main() {
    if let Err(error) = run() {
        eprintln!("rolling-pin-browser-host: {error}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    match args.as_slice() {
        [command, options @ ..] if command == "install" => registration::install(options)?,
        [command] if command == "uninstall" => registration::uninstall()?,
        [command] if command == "--help" || command == "-h" => println!("{USAGE}"),
        [] => exchange(&mut io::stdin().lock(), &mut io::stdout().lock())?,
        _ if registration::is_browser_launch(&args)? => {
            exchange(&mut io::stdin().lock(), &mut io::stdout().lock())?;
        }
        _ => return Err(USAGE.into()),
    }
    Ok(())
}

fn exchange(reader: &mut impl Read, writer: &mut impl Write) -> io::Result<()> {
    let mut header = [0; 4];
    reader.read_exact(&mut header)?;
    let length = u32::from_ne_bytes(header) as usize;
    if length == 0 || length > MAX_MESSAGE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid native message length",
        ));
    }
    let mut bytes = vec![0; length];
    reader.read_exact(&mut bytes)?;

    let result = match serde_json::from_slice(&bytes) {
        Ok(Request::PinImage { url }) => pin_image(&url),
        Ok(Request::PinImageBytes { size }) => {
            let mut image = tempfile::tempfile()?;
            image_transfer::receive(reader, &mut *writer, size, &mut image)
                .and_then(|()| image.rewind())
                .map_err(|_| "Invalid or incomplete image transfer.")
                .and_then(|()| pin_file(image))
        }
        Err(_) => Err("Invalid image request."),
    };
    let reply = serde_json::to_vec(&Reply::from(result))?;
    let length = u32::try_from(reply.len()).map_err(io::Error::other)?;
    writer.write_all(&length.to_ne_bytes())?;
    writer.write_all(&reply)?;
    writer.flush()
}

fn pin_image(url: &str) -> Result<uuid::Uuid, &'static str> {
    if !is_http_image_url(url) {
        return Err("Use a directly accessible HTTP or HTTPS image.");
    }
    pin_file(download_image(url)?)
}

fn pin_file(image: File) -> Result<uuid::Uuid, &'static str> {
    let executable = env::current_exe()
        .map_err(|_| "Could not locate Rolling Pin.")?
        .with_file_name(CLI);
    if !executable.is_file() {
        return Err("Install rolling-pin and rolling-pin-browser-host together.");
    }

    let mut command = Command::new(executable);
    command
        .stdin(image)
        .stderr(Stdio::inherit())
        .stdout(Stdio::piped());
    let output = start_cli(&mut command)
        .and_then(std::process::Child::wait_with_output)
        .map_err(|_| "Could not start Rolling Pin.")?;
    if !output.status.success() {
        return Err(
            "Rolling Pin could not pin the downloaded image. Check the format and the desktop session.",
        );
    }
    let pin_id = std::str::from_utf8(&output.stdout).map_err(|_| "Could not confirm the pin.")?;
    uuid::Uuid::parse_str(pin_id.trim()).map_err(|_| "Could not confirm the pin.")
}

fn start_cli(command: &mut Command) -> io::Result<std::process::Child> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        use windows_sys::Win32::System::Threading::{CREATE_BREAKAWAY_FROM_JOB, CREATE_NO_WINDOW};

        // Firefox ends the native host's job after the reply. A daemon started
        // by the CLI must outlive it, including on the first pin of the session.
        command.creation_flags(CREATE_NO_WINDOW | CREATE_BREAKAWAY_FROM_JOB);
        match command.spawn() {
            // A restrictive job can prohibit breakaway. The CLI can still
            // deliver the image to an already-running daemon in that case.
            Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
                command.creation_flags(CREATE_NO_WINDOW);
            }
            result => return result,
        }
    }
    command.spawn()
}

fn download_image(url: &str) -> Result<File, &'static str> {
    // Finish and validate the transfer before invoking the CLI to avoid pinning
    // partial images. The anonymous file is released when the last handle closes.
    let mut image = tempfile::tempfile().map_err(|_| "Could not stage the image.")?;
    download_http_image(
        url,
        &mut image,
        MAX_DOWNLOAD_BYTES,
        Instant::now() + Duration::from_secs(20),
    )?;
    image.rewind().map_err(|_| "Could not read the image.")?;
    Ok(image)
}
