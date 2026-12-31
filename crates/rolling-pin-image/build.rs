use std::{env, path::PathBuf};

fn main() {
    println!("cargo:rerun-if-changed=src/avif.c");
    let mut shim = cc::Build::new();
    shim.file("src/avif.c").opt_level(2);
    if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        println!("cargo:rerun-if-env-changed=OVENLING_AVIF_PREFIX");
        let prefix =
            PathBuf::from(env::var_os("OVENLING_AVIF_PREFIX").expect(
                "Set OVENLING_AVIF_PREFIX to the output of packaging/windows/build-avif.sh",
            ));
        for path in ["include/avif/avif.h", "lib/libavif.a", "lib/libdav1d.a"] {
            let path = prefix.join(path);
            assert!(path.is_file(), "Missing AVIF dependency {}", path.display());
            println!("cargo:rerun-if-changed={}", path.display());
        }
        shim.include(prefix.join("include"))
            .compile("rolling_pin_avif");
        println!(
            "cargo:rustc-link-search=native={}",
            prefix.join("lib").display()
        );
        println!("cargo:rustc-link-lib=static=avif");
        println!("cargo:rustc-link-lib=static=dav1d");
    } else {
        let avif = pkg_config::Config::new()
            .atleast_version("1.2")
            .cargo_metadata(false)
            .probe("libavif")
            .expect("libavif is required for AVIF decoding");
        shim.includes(avif.include_paths)
            .compile("rolling_pin_avif");
        // Link the shim before the library whose symbols it uses.
        pkg_config::probe_library("libavif").expect("libavif link flags");
    }
}
