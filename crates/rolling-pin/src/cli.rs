use rolling_pin::{
    config::ConfigLoader,
    placement::PinPlacement,
    protocol::{Request, Response, read_frame_timeout, write_frame},
};
use std::{
    env, fs,
    io::{self, IsTerminal, Read, Write},
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

#[cfg(windows)]
use rolling_pin_windows::{RuntimePaths, connect};
#[cfg(not(windows))]
use {
    rolling_pin::paths::RuntimePaths,
    std::{
        fs::OpenOptions,
        os::unix::{fs::OpenOptionsExt, net::UnixStream, process::CommandExt},
        process::Stdio,
        thread,
        time::Instant,
    },
};

#[cfg(not(windows))]
use rolling_pin::clipboard;

const HELP: &str = "Rolling Pin — independent image pins for X11 and Wayland

Usage: rolling-pin IMAGE [OPTIONS]
       cat IMAGE | rolling-pin [OPTIONS]
       rolling-pin --clipboard [OPTIONS]
       rolling-pin COMMAND

Image options:
  --clipboard         Import the current desktop clipboard image
  --output NAME        Select the output for fitting and centering
  --width WIDTH        Initial width in logical pixels
  --height HEIGHT      Initial height in logical pixels
  --x X / --y Y        Global top-left coordinates in logical pixels
  --json               Print structured command results

Sizes preserve aspect ratio; both dimensions define a bounding box.
An omitted coordinate is centered on the selected output. Dimensions must
be positive; coordinates may be negative. All geometry must be finite.

Commands:
  settings              Open Rolling Pin Settings
  status [--json]       Show pins and daemon health
  close PIN_ID         Close one pin
  close-all            Close every pin
  pins interactive     Restore all click-through pins
  hide / show          Hide or restore all pins
  reload               Apply the current configuration
  quit                 Stop the daemon and close its pins
  config check [--file PATH] [--print]

The first image starts rolling-pind automatically. Configuration lives in
$XDG_CONFIG_HOME/ing.ovenl.rolling_pin/config.toml. --help and --version work offline.
Pinning prints only the pin ID. Add --json for structured command results.
";

pub fn main() {
    if let Err(error) = run() {
        eprintln!("rolling-pin: {error}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), String> {
    let mut args: Vec<_> = env::args_os().skip(1).collect();
    let json_output = args.iter().any(|arg| arg == "--json");
    args.retain(|s| s != "--json");
    if args.len() == 1 && args[0] == "--help" {
        #[cfg(not(windows))]
        print!("{HELP}");
        #[cfg(windows)]
        print!(
            "{}",
            HELP.replace("X11 and Wayland", "Windows")
                .replace("$XDG_CONFIG_HOME", "%APPDATA%")
        );
        return Ok(());
    }
    if args.len() == 1 && args[0] == "--version" {
        println!("rolling-pin {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    if args.first().is_some_and(|s| s == "config") {
        return config_command(&args[1..], json_output);
    }
    if args == ["settings"] {
        let binary = if cfg!(windows) {
            "rolling-pind.exe"
        } else {
            "rolling-pind"
        };
        let status = Command::new(env::current_exe().map_err(message)?.with_file_name(binary))
            .arg("--settings")
            .status()
            .map_err(message)?;
        return if status.success() {
            Ok(())
        } else {
            Err("Could not open Settings".into())
        };
    }
    let single = args.len() == 1;
    let control = match args.first().and_then(|s| s.to_str()) {
        Some("status") if single => Some(Request::Status {}),
        Some("close-all") if single => Some(Request::CloseAll {}),
        Some("hide") if single => Some(Request::Hide {}),
        Some("show") if single => Some(Request::Show {}),
        Some("reload" | "--apply-settings") if single => Some(Request::Reload {}),
        Some("quit") if single => Some(Request::Quit {}),
        Some("pins") if args.len() == 2 && args[1] == "interactive" => {
            Some(Request::Interactive {})
        }
        Some("close") if args.len() == 2 => Some(Request::Close {
            id: args[1]
                .to_str()
                .ok_or("invalid pin ID")?
                .parse()
                .map_err(message)?,
        }),
        Some("status" | "close-all" | "hide" | "show" | "reload" | "quit" | "pins" | "close") => {
            return Err("invalid command arguments; see --help".into());
        }
        _ => None,
    };
    let paths = RuntimePaths::discover().map_err(message)?;
    let mut staged = None;
    let request = if let Some(request) = control {
        request
    } else {
        let mut path = None;
        let mut from_clipboard = false;
        let mut output = None;
        let mut placement = PinPlacement::default();
        let mut index = 0;
        while index < args.len() {
            match args[index].to_str() {
                Some("--clipboard") => {
                    from_clipboard = true;
                }
                Some("--output") => {
                    index += 1;
                    output = Some(
                        args.get(index)
                            .and_then(|s| s.to_str())
                            .ok_or("--output requires a name")?
                            .to_owned(),
                    );
                }
                Some(option @ ("--width" | "--height" | "--x" | "--y")) => {
                    index += 1;
                    let value = args
                        .get(index)
                        .and_then(|s| s.to_str())
                        .and_then(|s| s.parse::<f64>().ok())
                        .ok_or_else(|| format!("{option} requires a number in logical pixels"))?;
                    match option {
                        "--width" => placement.width = Some(value),
                        "--height" => placement.height = Some(value),
                        "--x" => placement.x = Some(value),
                        "--y" => placement.y = Some(value),
                        _ => unreachable!("matched geometry option"),
                    }
                }
                Some(value) if value.starts_with('-') => {
                    return Err(format!("unknown option {value}"));
                }
                _ => {
                    if path.is_some() {
                        return Err("only one image may be supplied".into());
                    }
                    path = Some(PathBuf::from(&args[index]));
                }
            }
            index += 1;
        }
        placement.validate()?;
        if from_clipboard && path.is_some() {
            return Err("cannot combine --clipboard with an image path".into());
        }
        let path = if let Some(path) = path {
            #[cfg(not(windows))]
            let path = fs::canonicalize(path).map_err(message)?;
            // Some shared drives support file I/O but not GetFinalPathNameByHandle.
            #[cfg(windows)]
            let path = std::path::absolute(path).map_err(message)?;
            if !fs::metadata(&path).map_err(message)?.is_file() {
                return Err("input must be a regular image file".into());
            }
            path
        } else if cfg!(windows) && from_clipboard {
            PathBuf::new()
        } else {
            let file = stage_input(&paths, from_clipboard)?;
            let path = file.0.clone();
            staged = Some(file);
            path
        };
        Request::Pin {
            path,
            #[cfg(windows)]
            clipboard: from_clipboard,
            output,
            width: placement.width,
            height: placement.height,
            x: placement.x,
            y: placement.y,
        }
    };
    let response = send_request(&paths, &request, args == ["--apply-settings"])?;
    drop(staged);
    if !response.ok {
        return Err(response
            .error
            .unwrap_or_else(|| "daemon request failed".into()));
    }
    let output = if json_output {
        serde_json::to_string_pretty(&response.result).map_err(message)?
    } else {
        text_result(&request, &response.result)?
    };
    println!("{output}");
    Ok(())
}

pub(crate) fn settings_request(request: &Request) -> Result<(), String> {
    let paths = RuntimePaths::discover().map_err(message)?;
    let response = send_request(&paths, request, true)?;
    if response.ok {
        Ok(())
    } else {
        Err(response
            .error
            .unwrap_or_else(|| "daemon request failed".into()))
    }
}

fn send_request(paths: &RuntimePaths, request: &Request, start: bool) -> Result<Response, String> {
    let autostart = start || matches!(request, Request::Pin { .. });
    #[cfg(not(windows))]
    let mut stream = connect(paths, autostart)?;
    #[cfg(windows)]
    let Some(mut stream) = connect(paths, autostart)? else {
        return match request {
            Request::Status {} | Request::Quit {} => {
                Ok(Response::from_result(Ok(serde_json::json!({
                    "running":false, "pin_count":0, "pins":[], "hidden":false, "inactive":false
                }))))
            }
            _ => Err("Rolling Pin is not running".into()),
        };
    };
    stream
        .set_read_timeout(Some(Duration::from_mins(1)))
        .map_err(message)?;
    stream
        .set_write_timeout(Some(Duration::from_secs(2)))
        .map_err(message)?;
    write_frame(&mut stream, request).map_err(message)?;
    let response: Response = serde_json::from_slice(
        &read_frame_timeout(&mut stream, Duration::from_mins(1)).map_err(message)?,
    )
    .map_err(message)?;
    Ok(response)
}

fn stage_input(paths: &RuntimePaths, from_clipboard: bool) -> Result<StagedInput, String> {
    if !from_clipboard && io::stdin().is_terminal() {
        return Err(
            "supply an image file, pipe encoded image bytes, or use --clipboard; see --help".into(),
        );
    }
    let config = ConfigLoader::discover().load().map_err(message)?.config;
    let limit = config
        .limits
        .maximum_image_memory_bytes()
        .min(1024 * 1024 * 1024);
    paths.ensure_socket_dir().map_err(message)?;
    let path = paths
        .socket_dir()
        .join(format!("stdin-{}", uuid::Uuid::new_v4()));
    #[cfg(windows)]
    let mut destination = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
        .map_err(message)?;
    #[cfg(not(windows))]
    let mut destination = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)
        .map_err(message)?;
    let file = StagedInput(path);
    if from_clipboard {
        #[cfg(not(windows))]
        clipboard::write_image(&mut destination, limit, &file.0)?;
    } else {
        let bytes =
            io::copy(&mut io::stdin().take(limit + 1), &mut destination).map_err(message)?;
        if bytes == 0 || bytes > limit {
            return Err("stdin image is empty or exceeds the configured byte limit".into());
        }
    }
    destination.flush().map_err(message)?;
    Ok(file)
}

fn text_result(request: &Request, result: &serde_json::Value) -> Result<String, String> {
    match request {
        Request::Pin { .. } | Request::PinClipboard {} => result["pin_id"]
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| "daemon response is missing the pin ID".into()),
        Request::Status {} => {
            let count = result["pin_count"]
                .as_u64()
                .ok_or("daemon response is missing the pin count")?;
            let visibility = if result["hidden"].as_bool() == Some(true) {
                "hidden"
            } else {
                "shown"
            };
            let session = if result["inactive"].as_bool() == Some(true) {
                "inactive"
            } else {
                "active"
            };
            let mut text = format!("Pins: {count}\nVisibility: {visibility}\nSession: {session}");
            if let Some(ids) = result["pins"].as_array() {
                for id in ids.iter().filter_map(serde_json::Value::as_str) {
                    text.push_str("\n  ");
                    text.push_str(id);
                }
            }
            if let Some(error) = result["last_error"].as_str() {
                text.push_str("\nLast error: ");
                text.push_str(error);
            }
            Ok(text)
        }
        Request::Close { id } => Ok(format!("Closed pin {id}.")),
        Request::CloseAll {} => Ok("All pins closed.".into()),
        Request::Interactive {} => {
            let count = result["restored"]
                .as_u64()
                .ok_or("daemon response is missing the restored pin count")?;
            Ok(format!("Pins restored: {count}"))
        }
        Request::Hide {} | Request::Show {} | Request::ToggleVisibility {} => {
            match result["hidden"].as_bool() {
                Some(true) => Ok("Pins hidden.".into()),
                Some(false) => Ok("Pins shown.".into()),
                None => Err("daemon response is missing visibility".into()),
            }
        }
        Request::CaptureHold {} => Err("capture holds require a persistent socket".into()),
        Request::Reload {} => Ok("Configuration reloaded.".into()),
        Request::Quit {} => Ok("Daemon stopping.".into()),
    }
}

#[cfg(not(windows))]
fn connect(paths: &RuntimePaths, autostart: bool) -> Result<UnixStream, String> {
    match paths.validate_control_socket() {
        Ok(()) => match UnixStream::connect(paths.control_socket()) {
            Ok(stream) => return Ok(stream),
            Err(error)
                if autostart
                    && matches!(
                        error.kind(),
                        io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
                    ) => {}
            Err(error) => return Err(message(error)),
        },
        Err(error) if !autostart => return Err(message(error)),
        Err(_) => {} // The daemon performs strict bind-target validation under its lock.
    }
    paths.ensure_socket_dir().map_err(message)?;
    let executable = env::current_exe()
        .map_err(message)?
        .with_file_name("rolling-pind");
    let log = paths.socket_dir().join("daemon.log");
    let stderr = OpenOptions::new()
        .append(true)
        .create(true)
        .mode(0o600)
        .custom_flags(i32::try_from(rustix::fs::OFlags::NOFOLLOW.bits()).map_err(message)?)
        .open(&log)
        .map_err(message)?;
    let mut child = Command::new(executable)
        // Firefox closes the native host's process group after the reply.
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(stderr)
        .spawn()
        .map_err(message)?;
    let deadline = Instant::now() + Duration::from_secs(6);
    loop {
        if paths.validate_control_socket().is_ok()
            && let Ok(stream) = UnixStream::connect(paths.control_socket())
        {
            return Ok(stream);
        }
        if let Some(status) = child.try_wait().map_err(message)? {
            return Err(format!("daemon exited ({status}); see {}", log.display()));
        }
        if Instant::now() >= deadline {
            return Err(format!("daemon startup timed out; see {}", log.display()));
        }
        thread::sleep(Duration::from_millis(25));
    }
}

fn config_command(args: &[std::ffi::OsString], json_output: bool) -> Result<(), String> {
    if args.first().is_none_or(|s| s != "check") {
        return Err("expected config check [--file PATH] [--print]".into());
    }
    let mut file = None;
    let mut print = false;
    let mut index = 1;
    while index < args.len() {
        match args[index].to_str() {
            Some("--file") => {
                index += 1;
                file = Some(Path::new(args.get(index).ok_or("--file requires a path")?).to_owned());
            }
            Some("--print") => print = true,
            _ => return Err("invalid config check argument".into()),
        }
        index += 1;
    }
    let source = if let Some(path) = file {
        if !path.is_file() {
            return Err("configuration file does not exist".into());
        }
        ConfigLoader::from_files(Vec::new(), Some(path))
    } else {
        ConfigLoader::discover()
    };
    let loaded = source.with_global_shortcuts(true).load().map_err(message)?;
    if json_output {
        let value = if print {
            serde_json::to_value(&loaded.config).map_err(message)?
        } else {
            serde_json::json!({"valid": true})
        };
        println!("{}", serde_json::to_string_pretty(&value).map_err(message)?);
    } else if print {
        print!("{}", loaded.canonical_toml);
    } else {
        println!("Configuration is valid.");
    }
    Ok(())
}

struct StagedInput(PathBuf);
impl Drop for StagedInput {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}
fn message(error: impl std::fmt::Display) -> String {
    error.to_string()
}
