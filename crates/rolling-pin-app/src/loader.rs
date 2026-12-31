//! Resolve the private library relative to the real executable, even through wrappers.
pub fn run(symbol: &[u8]) -> i32 {
    match load(symbol) {
        Ok(status) => status,
        Err(error) => {
            eprintln!("Rolling Pin application library unavailable: {error}");
            1
        }
    }
}

fn load(symbol: &[u8]) -> Result<i32, Box<dyn std::error::Error>> {
    let exe = std::env::current_exe()?;
    let path = exe.with_file_name("librolling_pin_app.so");
    let path = if exe.parent().is_some_and(|dir| dir.ends_with("bin")) {
        exe.with_file_name("../lib/librolling_pin_app.so")
    } else {
        path
    };
    // SAFETY: all C entry points take no arguments and return a process status.
    // Keep the library mapped through worker and thread-local teardown.
    unsafe {
        let lib = libloading::Library::new(path)?;
        let entry = *lib.get::<extern "C" fn() -> i32>(symbol)?;
        std::mem::forget(lib);
        Ok(entry())
    }
}
