//! Native Windows presentation and per-session control for Rolling Pin.
#![cfg(windows)]

mod app;
mod controls;
pub mod gpu;
mod ipc;
mod media;
mod pin_menu;
mod platform;
pub use ovenling_windows::registry;
mod render;

pub use ipc::{RuntimePaths, connect};
pub use platform::show_error;
use rolling_pin_core::Config;
use std::{ffi::OsString, path::PathBuf};

fn message(e: impl std::fmt::Display) -> String {
    e.to_string()
}

pub fn run(args: &[OsString], load: fn() -> Result<Config, String>) -> Result<(), String> {
    platform::configure_dpi();
    match args {
        [arg] if arg == "--help" || arg == "-h" => {
            println!("Rolling Pin: rolling-pind [--open | --clipboard | IMAGE]");
            Ok(())
        }
        [arg] if arg == "--version" => {
            println!("rolling-pind {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        [arg] if arg == "--open" => {
            if let Some(path) = platform::choose_file(std::ptr::null_mut())? {
                ipc::launch(Some(path))?;
            }
            Ok(())
        }
        [arg] if arg == "--clipboard" => ipc::launch(None),
        [] => app::serve(load),
        [arg] if arg == "--background" => {
            app::serve(load).inspect_err(|error| ipc::log_startup_error(error))
        }
        [path] if PathBuf::from(path).is_file() => {
            ipc::launch(Some(std::path::absolute(path).map_err(message)?))
        }
        _ => Err("Use --open, --clipboard or a single image path.".into()),
    }
}
