// Exercises the Unix daemon import path. Windows uses rolling-pin-image directly.
#![cfg(not(windows))]

use rolling_pin::{config::ConfigLoader, import::load_image};
use rolling_pin_core::{Config, ImageMemoryBudget};
use rolling_pin_render::{Image, encode_png};

#[test]
fn import_preserves_rgba_and_enforces_dimensions_without_leaking_budget() {
    let path =
        std::env::temp_dir().join(format!("rolling-pin-import-{}.png", uuid::Uuid::new_v4()));
    let source = Image::from_rgba(2, 1, vec![255, 0, 0, 255, 0, 255, 0, 40]).unwrap();
    std::fs::write(&path, encode_png(&source).unwrap()).unwrap();
    let budget = ImageMemoryBudget::new(1024 * 1024);
    let mut config = Config::default();
    let (image, reservation) = load_image(&path, &config, &budget).unwrap();
    assert_eq!(image, source);
    assert!(reservation.bytes() >= 8);
    drop((image, reservation));
    assert_eq!(budget.in_use(), 0);
    config.limits.maximum_image_dimension = 1;
    assert!(load_image(&path, &config, &budget).is_err());
    assert_eq!(budget.in_use(), 0);
    std::fs::write(&path, b"not an image").unwrap();
    assert!(load_image(&path, &Config::default(), &budget).is_err());
    assert_eq!(budget.in_use(), 0);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn config_layers_merge_pin_values_without_accepting_capture_settings() {
    let root = std::env::temp_dir().join(format!("rolling-pin-config-{}", uuid::Uuid::new_v4()));
    let directory = root.join("ing.ovenl.rolling_pin");
    std::fs::create_dir_all(&directory).unwrap();
    std::fs::write(
        directory.join("config.nix.toml"),
        "schema_version = 1\n[pin]\nmaximum_count = 7\ndefault_opacity = 0.6",
    )
    .unwrap();
    std::fs::write(
        directory.join("config.toml"),
        "schema_version = 1\n[pin]\ndefault_opacity = 0.9",
    )
    .unwrap();
    let loader = ConfigLoader::from_roots(vec![], Some(root.clone()));
    let config = loader.load().unwrap().config;
    assert_eq!(config.pin.maximum_count, 7);
    assert!((config.pin.default_opacity - 0.9).abs() < f64::EPSILON);
    std::fs::write(
        directory.join("config.toml"),
        "schema_version = 1\n[capture]\ninclude_cursor = true",
    )
    .unwrap();
    assert!(loader.load().is_err());
    std::fs::remove_dir_all(root).unwrap();
}
