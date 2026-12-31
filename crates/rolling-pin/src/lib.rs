extern crate self as rolling_pin;
#[cfg(not(windows))]
mod ack;
pub mod browser;
#[cfg(not(windows))]
mod capture_holds;
pub mod cli;
#[cfg(not(windows))]
pub mod clipboard;
pub mod config;
#[cfg(not(windows))]
pub mod daemon;
#[cfg(not(windows))]
pub mod file;
pub mod image_source;
#[cfg(not(windows))]
pub mod import;
#[cfg(not(windows))]
mod jobs;
#[cfg(not(windows))]
use ovenling_crossplatform::lifecycle;
#[cfg(not(windows))]
mod owner_wake;
#[cfg(not(windows))]
pub mod paths;
#[cfg(not(windows))]
pub mod pins;
pub mod server;
pub use rolling_pin_core::{placement, protocol};
#[cfg(not(windows))]
pub mod runtime;
#[cfg(not(windows))]
mod signals;
#[cfg(not(windows))]
mod visibility;

#[cfg(windows)]
pub mod paths {
    pub const APP_RUNTIME_DIR: &str = "ing.ovenl.rolling_pin";
}

#[cfg(windows)]
/// Loads the merged configuration for the Windows daemon.
///
/// # Errors
/// Returns a diagnostic if a configuration layer cannot be read or validated.
pub fn windows_config() -> Result<rolling_pin_core::Config, String> {
    config::ConfigLoader::discover()
        .load()
        .map(|loaded| loaded.config)
        .map_err(|err| err.to_string())
}
