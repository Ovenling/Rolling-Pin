//! One-shot desktop clipboard input for the CLI.
use crate::image_source::stage_html_image;
use rolling_pin_image::supports_mime;
use rustix::process::{Pid, Signal, kill_process_group};
use std::{
    env,
    fs::File,
    io::{self, Read, Seek, Write},
    os::unix::process::{CommandExt, ExitStatusExt},
    path::Path,
    process::{Command, ExitStatus, Stdio},
    time::{Duration, Instant},
};

const TIMEOUT: Duration = Duration::from_secs(10);
const ORIGINAL_TIMEOUT: Duration = Duration::from_secs(4);
const MAX_TYPES_BYTES: u64 = 64 * 1024;
const MAX_HTML_BYTES: u64 = 8 * 1024 * 1024;
const NO_IMAGE: &str = "the clipboard has no supported image";
const TIMED_OUT: &str = "reading the desktop clipboard image timed out";

/// Read a supported image from the active desktop clipboard.
///
/// # Errors
/// Fails on unavailable clipboard offers, timeouts and excessive image data.
pub fn write_image(destination: &mut File, limit: u64, path: &Path) -> Result<(), String> {
    let deadline = Instant::now() + TIMEOUT;
    let x11 = if ovenling_hotkeys::x11_session() {
        Some(ovenling_x11::selection::Reader::clipboard().map_err(|e| e.to_string())?)
    } else {
        None
    };
    let types = if let Some(reader) = &x11 {
        reader.formats().map_err(|e| e.to_string())?.join("\n")
    } else {
        let mut raw = Vec::new();
        let (status, _) = paste(&["--list-types"], &mut raw, MAX_TYPES_BYTES, deadline)?;
        if !status.success() {
            return Err(
                "could not list clipboard image types; the clipboard is empty or unavailable"
                    .into(),
            );
        }
        String::from_utf8_lossy(&raw).into_owned()
    };
    let (source, fallback) = image_source(&types).ok_or(NO_IMAGE)?;
    let original_deadline = if fallback.is_some() {
        deadline.min(Instant::now() + ORIGINAL_TIMEOUT)
    } else {
        deadline
    };
    let result = match source {
        ImageSource::Native(mime) => {
            read_mime(x11.as_ref(), mime, destination, limit, original_deadline)
        }
        ImageSource::BrowserHtml(mime) => {
            let mut html = Vec::new();
            read_mime(
                x11.as_ref(),
                mime,
                &mut html,
                MAX_HTML_BYTES,
                original_deadline,
            )
            .and_then(|()| {
                stage_html_image(&html, destination, limit, original_deadline).map_err(String::from)
            })
        }
    };
    let Some(fallback) = fallback else {
        return result;
    };
    if result.is_ok() && can_decode(path, original_deadline) {
        return Ok(());
    }
    destination
        .set_len(0)
        .and_then(|()| destination.rewind())
        .map_err(|error| format!("could not restage clipboard input: {error}"))?;
    read_mime(x11.as_ref(), fallback, destination, limit, deadline)
}

fn read_mime(
    x11: Option<&ovenling_x11::selection::Reader>,
    mime: &str,
    destination: &mut impl Write,
    limit: u64,
    deadline: Instant,
) -> Result<(), String> {
    if let Some(reader) = x11 {
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .ok_or(TIMED_OUT)?;
        let bytes = reader
            .read(
                mime,
                usize::try_from(limit).unwrap_or(usize::MAX),
                remaining,
            )
            .map_err(|e| e.to_string())?;
        if bytes.is_empty() {
            return Err(NO_IMAGE.into());
        }
        return destination.write_all(&bytes).map_err(|e| e.to_string());
    }
    let (status, size) = paste(
        &["--no-newline", "--type", mime],
        destination,
        limit,
        deadline,
    )?;
    if !status.success() || size == 0 {
        return Err("could not read the clipboard image; copy it again and retry".into());
    }
    Ok(())
}

enum ImageSource<'a> {
    Native(&'a str),
    BrowserHtml(&'a str),
}

fn image_source(types: &str) -> Option<(ImageSource<'_>, Option<&str>)> {
    // Match the media type but pass the exact offered string back to wl-paste.
    fn media_type(offer: &str) -> &str {
        offer
            .split_once(';')
            .map_or(offer, |(name, _)| name)
            .trim_ascii()
    }
    fn is_png(offer: &str) -> bool {
        let name = media_type(offer);
        name.eq_ignore_ascii_case("image/png") || name.eq_ignore_ascii_case("image/x-png")
    }
    let offered = |name: &str| {
        types
            .lines()
            .find(|mime| media_type(mime).eq_ignore_ascii_case(name))
    };
    let png = types.lines().find(|mime| is_png(mime));
    let gecko = offered("text/_moz_htmlcontext").is_some()
        || offered("application/x-moz-nativeimage").is_some();
    let browser_html = offered("text/html")
        .filter(|_| png.is_some() || gecko || offered("chromium/x-source-url").is_some());
    let native = if gecko && png.is_some() {
        // Firefox and Zen advertise encodings generated from the same pixels.
        // Use their source URL when possible and use PNG for the pixels.
        None
    } else {
        types
            .lines()
            .find(|mime| !is_png(mime) && supports_mime(media_type(mime)))
    };
    if let Some(html) = browser_html
        && (gecko || native.is_none())
    {
        return Some((ImageSource::BrowserHtml(html), png.or(native)));
    }
    let mime = native.or(png)?;
    Some((ImageSource::Native(mime), png.filter(|png| *png != mime)))
}

// The probe shares the original transfer's time allowance. A stalled decoder
// must leave enough time to request the browser's PNG copy.
fn can_decode(path: &Path, deadline: Instant) -> bool {
    let (Ok(exe), Ok(mut probe)) = (env::current_exe(), with_deadline(deadline)) else {
        return false;
    };
    probe
        .arg(exe.with_file_name("rolling-pind"))
        .arg("--check-image")
        .arg(path)
        .status()
        .is_ok_and(|status| status.success())
}

// GNU timeout keeps the watchdog alive even if the CLI is interrupted.
fn with_deadline(deadline: Instant) -> Result<Command, String> {
    let remaining = deadline
        .checked_duration_since(Instant::now())
        .filter(|remaining| !remaining.is_zero())
        .ok_or(TIMED_OUT)?;
    let duration = format!("{:.3}s", remaining.as_secs_f64().max(0.001));
    let mut command = Command::new("timeout");
    command
        .args(["--signal=KILL", &duration])
        .process_group(0)
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    Ok(command)
}

fn paste(
    args: &[&str],
    destination: &mut impl Write,
    limit: u64,
    deadline: Instant,
) -> Result<(ExitStatus, u64), String> {
    let mut child = with_deadline(deadline)?
        .arg("wl-paste")
        .args(args)
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|error| {
            if error.kind() == io::ErrorKind::NotFound {
                "clipboard import requires GNU timeout from coreutils".into()
            } else {
                format!("could not start clipboard import: {error}")
            }
        })?;
    let source = child.stdout.take().expect("wl-paste stdout is piped");
    let size = io::copy(&mut source.take(limit + 1), destination);
    if !matches!(size, Ok(bytes) if bytes <= limit) {
        let _ = kill_process_group(Pid::from_child(&child), Signal::KILL);
    }
    let status = child.wait().map_err(|error| error.to_string())?;
    let bytes = size.map_err(|error| format!("could not stage clipboard input: {error}"))?;
    if bytes > limit {
        return Err("clipboard content exceeds the configured byte limit".into());
    }
    if status.signal() == Some(Signal::KILL.as_raw()) || status.code() == Some(137) {
        return Err(TIMED_OUT.into());
    }
    if status.code() == Some(127) {
        return Err("clipboard import requires wl-paste from wl-clipboard".into());
    }
    Ok((status, bytes))
}

#[cfg(test)]
mod tests {
    use super::{ImageSource, TIMED_OUT, image_source, with_deadline};
    use std::time::Instant;

    #[test]
    fn expired_original_deadline_prevents_a_fresh_probe() {
        assert_eq!(with_deadline(Instant::now()).unwrap_err(), TIMED_OUT);
    }

    #[test]
    fn selects_original_and_preserves_the_exact_clipboard_offer() {
        assert!(matches!(
            image_source("Image/PNG\nimage/heic\nImage/SVG+XML;charset=utf-8\n"),
            Some((
                ImageSource::Native("Image/SVG+XML;charset=utf-8"),
                Some("Image/PNG")
            ))
        ));
        assert!(matches!(
            image_source("image/avif\nimage/png\n"),
            Some((ImageSource::Native("image/avif"), Some("image/png")))
        ));
    }

    #[test]
    fn unsupported_encodings_leave_png_as_the_only_image() {
        assert!(matches!(
            image_source("image/heif\nimage/x-xpixmap\nimage/png\n"),
            Some((ImageSource::Native("image/png"), None))
        ));
        assert!(image_source("image/heic\nimage/x-icns\ntext/plain\n").is_none());
    }

    #[test]
    fn browser_html_precedes_generated_encodings_but_keeps_png_fallback() {
        assert!(matches!(
            image_source("image/jpeg\ntext/_moz_htmlcontext\ntext/html\nimage/png\n"),
            Some((ImageSource::BrowserHtml("text/html"), Some("image/png")))
        ));
        assert!(matches!(
            image_source("image/png\ntext/html\nimage/jxl\n"),
            Some((ImageSource::Native("image/jxl"), Some("image/png")))
        ));
    }
}
