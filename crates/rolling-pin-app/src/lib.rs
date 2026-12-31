//! Private launch ABI. Only process status crosses the library boundary.

// SAFETY: this unique symbol is called only at startup by its matching launcher.
#[unsafe(no_mangle)]
pub extern "C" fn rolling_pin_cli() -> i32 {
    rolling_pin::cli::main();
    0
}

// SAFETY: this unique symbol is called only at startup by its matching launcher.
#[unsafe(no_mangle)]
pub extern "C" fn rolling_pin_daemon() -> i32 {
    rolling_pin::server::main();
    0
}

// SAFETY: this unique symbol is called only at startup by its matching launcher.
#[unsafe(no_mangle)]
pub extern "C" fn rolling_pin_browser() -> i32 {
    rolling_pin::browser::main();
    0
}
