#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(unix)]
mod loader;

#[cfg(windows)]
#[link(name = "rolling_pin_app", kind = "raw-dylib")]
unsafe extern "C" {
    fn rolling_pin_daemon() -> i32;
}

fn main() {
    #[cfg(windows)]
    // SAFETY: startup loads the matching no-argument entry point from the adjacent DLL.
    let status = unsafe { rolling_pin_daemon() };
    #[cfg(unix)]
    let status = loader::run(b"rolling_pin_daemon");
    std::process::exit(status);
}
