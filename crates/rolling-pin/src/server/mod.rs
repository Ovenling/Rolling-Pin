mod settings;

fn settings_requested(args: &[std::ffi::OsString]) -> bool {
    if args != ["--settings"] {
        return false;
    }
    if let Err(error) = settings::run() {
        #[cfg(windows)]
        rolling_pin_windows::show_error(&error);
        eprintln!("rolling-pind: {error}");
        std::process::exit(1);
    }
    true
}

#[cfg(windows)]
pub fn main() {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if settings_requested(&args) {
        return;
    }
    if let Err(err) = rolling_pin_windows::run(&args, rolling_pin::windows_config) {
        if args.first().is_none_or(|a| a != "--background") {
            rolling_pin_windows::show_error(&err);
        }
        eprintln!("rolling-pind: {err}");
        std::process::exit(1);
    }
}

#[cfg(not(windows))]
pub fn main() {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if settings_requested(&args) {
        return;
    }
    // A one-shot clipboard probe never opens a Wayland connection or a socket.
    if let [command, path] = args.as_slice()
        && command == "--check-image"
    {
        let ok = rolling_pin::config::ConfigLoader::discover()
            .load()
            .is_ok_and(|loaded| {
                let config = loaded.config;
                let budget = rolling_pin_core::ImageMemoryBudget::new(
                    config.limits.maximum_image_memory_bytes(),
                );
                rolling_pin::import::load_image(std::path::Path::new(path), &config, &budget)
                    .is_ok()
            });
        if !ok {
            std::process::exit(1);
        }
        return;
    }
    if args == ["--help"] {
        println!(
            "rolling-pind — Rolling Pin desktop daemon\nRun without arguments inside an X11 or Wayland session. Use --settings for shortcuts."
        );
        return;
    }
    if args == ["--version"] {
        println!("rolling-pind {}", env!("CARGO_PKG_VERSION"));
        return;
    }
    if !args.is_empty() {
        eprintln!("rolling-pind: unexpected arguments");
        std::process::exit(1);
    }
    if let Err(error) = rolling_pin::daemon::run() {
        eprintln!("rolling-pind: {error}");
        std::process::exit(1);
    }
}
