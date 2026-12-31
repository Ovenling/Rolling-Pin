#[cfg(unix)]
mod loader;

#[cfg(windows)]
#[link(name = "rolling_pin_app", kind = "raw-dylib")]
unsafe extern "C" {
    fn rolling_pin_cli() -> i32;
}

fn main() {
    #[cfg(windows)]
    // SAFETY: startup loads the matching no-argument entry point from the adjacent DLL.
    let status = unsafe { rolling_pin_cli() };
    #[cfg(unix)]
    let status = loader::run(b"rolling_pin_cli");
    std::process::exit(status);
}
