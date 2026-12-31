use rolling_pin_core::Config;

#[test]
fn configuration_round_trips_and_enforces_pin_constraints() {
    let defaults = Config::default();
    assert_eq!(
        Config::from_toml(&defaults.to_toml().unwrap()).unwrap(),
        defaults
    );
    assert_eq!(defaults.pin.maximum_count, 20);
    for source in [
        "schema_version = 2",
        "[pin]\nmaximum_count = 0",
        "[pin]\nminimum_opacity = 0.8\ndefault_opacity = 0.5",
        "[pin]\nminimum_scale = 0.9\nmaximum_scale = 0.5",
        "[limits]\nmaximum_image_memory_mib = 0",
        "[capture]\ninclude_cursor = true",
        "[save]\nfile_mode = '0777'",
        "[save]\ndirectory = 'xdg-pictures:../escape'",
    ] {
        assert!(
            Config::from_toml(source).is_err(),
            "accepted invalid config: {source}"
        );
    }
}
