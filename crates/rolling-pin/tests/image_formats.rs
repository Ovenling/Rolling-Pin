// Exercises the Unix daemon import path. Windows uses rolling-pin-image directly.
#![cfg(not(windows))]

use rolling_pin::{import::ImportError, import::load_image};
use rolling_pin_core::{Config, CoreError, ImageMemoryBudget, ImageMemoryReservation};
use rolling_pin_render::Image;

const FIXTURES: &[(&str, &[u8])] = &[
    ("webp", include_bytes!("fixtures/image-formats/red.webp")),
    ("svg", include_bytes!("fixtures/image-formats/red.svg")),
    ("avif", include_bytes!("fixtures/image-formats/red.avif")),
    (
        "alpha-10bit.avif",
        include_bytes!("fixtures/image-formats/alpha-10bit.avif"),
    ),
    ("jxl", include_bytes!("fixtures/image-formats/red.jxl")),
    (
        "jxl-container",
        include_bytes!("fixtures/image-formats/red-container.jxl"),
    ),
];

#[test]
fn bundled_formats_decode_to_rgba_without_an_image_extension() {
    for (format, bytes) in FIXTURES {
        // The decoder must detect contents, including when the CLI stages stdin.
        let path =
            std::env::temp_dir().join(format!("rolling-pin-format-{}", uuid::Uuid::new_v4()));
        std::fs::write(&path, bytes).unwrap();
        let budget = ImageMemoryBudget::new(1024 * 1024);
        let (image, memory) = load_image(&path, &Config::default(), &budget)
            .unwrap_or_else(|error| panic!("{format} must decode: {error}"));
        assert_eq!((image.width(), image.height()), (64, 48), "{format}");
        if *format == "alpha-10bit.avif" {
            for (x, expected) in [(16, [39, 101, 230, 128]), (48, [230, 98, 37, 255])] {
                let pixel = &image.as_rgba()[(24 * 64 + x) * 4..][..4];
                assert!(
                    pixel.iter().zip(expected).all(|(a, b)| a.abs_diff(b) <= 5),
                    "{format} pixel at {x}: {pixel:?}"
                );
            }
        } else {
            let center = &image.as_rgba()[(24 * 64 + 32) * 4..][..4];
            assert!(
                center[0] > 200 && center[1] < 40 && center[2] < 40 && center[3] == 255,
                "{format} must preserve the opaque red center: {center:?}"
            );
        }
        if matches!(*format, "svg" | "jxl" | "jxl-container") {
            assert_eq!(
                image.as_rgba()[3],
                0,
                "{format}'s outer margin must remain transparent"
            );
        }
        drop((image, memory));
        assert_eq!(budget.in_use(), 0, "{format}");
        std::fs::remove_file(path).unwrap();
    }
}

#[test]
fn avif_rotation_preserves_the_alpha_plane() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rotated");
    let encoded = include_bytes!("fixtures/image-formats/avif-alpha-rotated.avif");
    std::fs::write(&path, encoded).unwrap();
    let budget = ImageMemoryBudget::new(1024 * 1024);
    let (image, memory) = load_image(&path, &Config::default(), &budget).unwrap();
    assert_eq!((image.width(), image.height()), (4, 6));
    assert_eq!(image.as_rgba()[3], 255);
    assert_eq!(image.as_rgba()[5 * 4 * 4 + 3], 128);
    drop((image, memory));
    assert_eq!(budget.in_use(), 0);
}

#[test]
fn heic_is_rejected_even_when_named_avif() {
    let dir = tempfile::tempdir().unwrap();
    let budget = ImageMemoryBudget::new(1024 * 1024);
    for name in ["red.heic", "red.heif", "red.avif"] {
        let path = dir.path().join(name);
        std::fs::write(&path, include_bytes!("fixtures/image-formats/red.heic")).unwrap();
        assert!(
            matches!(
                load_image(&path, &Config::default(), &budget),
                Err(ImportError::ImportDecode { .. })
            ),
            "{name} must reject HEIC content"
        );
        assert_eq!(budget.in_use(), 0, "{name}");
    }
}

#[test]
fn added_formats_keep_dimension_and_memory_limits() {
    for (format, bytes) in FIXTURES {
        let path = std::env::temp_dir().join(format!(
            "rolling-pin-limit-{}.{}",
            uuid::Uuid::new_v4(),
            format
        ));
        std::fs::write(&path, bytes).unwrap();
        let mut config = Config::default();
        config.limits.maximum_image_dimension = 32;
        let budget = ImageMemoryBudget::new(1024 * 1024);
        assert!(
            matches!(
                load_image(&path, &config, &budget),
                Err(ImportError::Core(CoreError::ResourceLimit { .. }))
            ),
            "{format} must reject dimensions above the configured limit"
        );
        assert_eq!(budget.in_use(), 0, "{format}");
        let budget = ImageMemoryBudget::new(32 * 1024);
        assert!(
            matches!(
                load_image(&path, &Config::default(), &budget),
                Err(ImportError::Core(CoreError::ResourceLimit { .. }))
            ),
            "{format} must reject an insufficient pixel budget"
        );
        assert_eq!(budget.in_use(), 0, "{format}");
        std::fs::remove_file(path).unwrap();
    }
}

#[test]
fn jpeg_xl_rejects_an_incomplete_frame_and_releases_its_reservation() {
    let budget = ImageMemoryBudget::new(1024 * 1024);
    for (format, bytes) in FIXTURES
        .iter()
        .filter(|(format, _)| format.starts_with("jxl"))
    {
        let result = load_jpeg_xl_fixture(&bytes[..bytes.len() - 1], &budget);
        assert!(
            matches!(result, Err(ImportError::ImportDecode { .. })),
            "{format} must reject a truncated frame"
        );
        assert_eq!(budget.in_use(), 0, "{format}");
    }
}

#[test]
fn jpeg_xl_animation_pins_the_first_visible_frame() {
    let bytes = include_bytes!("fixtures/image-formats/red-blue.jxl");
    let budget = ImageMemoryBudget::new(1024 * 1024);
    let (image, _reservation) = load_jpeg_xl_fixture(bytes, &budget).unwrap();
    assert_eq!((image.width(), image.height()), (64, 48));
    assert!(
        image
            .as_rgba()
            .chunks_exact(4)
            .all(|pixel| pixel == [255, 0, 0, 255])
    );
}

#[test]
fn jpeg_xl_decodes_opaque_rgb_pixels_across_read_chunks() {
    let bytes = include_bytes!("fixtures/image-formats/opaque.jxl");
    let budget = ImageMemoryBudget::new(1024 * 1024);
    let (image, _reservation) = load_jpeg_xl_fixture(bytes, &budget).unwrap();
    assert_eq!((image.width(), image.height()), (80, 80));
    let pixels = image.as_rgba();
    for (x, y, expected) in [
        (0, 0, [157, 121, 177, 255]),
        (40, 40, [135, 157, 166, 255]),
        (79, 79, [195, 42, 44, 255]),
    ] {
        let index = (y * 80 + x) * 4;
        assert_eq!(pixels[index..index + 4], expected, "pixel ({x}, {y})");
    }
}

#[test]
fn jpeg_xl_converts_linear_rgb_to_srgb() {
    let bytes = include_bytes!("fixtures/image-formats/linear-srgb.jxl");
    let budget = ImageMemoryBudget::new(1024 * 1024);
    let (image, _reservation) = load_jpeg_xl_fixture(bytes, &budget).unwrap();
    assert_eq!((image.width(), image.height()), (64, 48));
    let center = &image.as_rgba()[(24 * 64 + 32) * 4..][..4];
    assert_eq!(center[3], 255);
    for (&actual, expected) in center[..3].iter().zip([137, 188, 225]) {
        assert!(
            actual.abs_diff(expected) <= 1,
            "sRGB center pixel: {center:?}"
        );
    }
}

#[test]
fn jpeg_xl_converts_linear_grayscale_and_keeps_alpha() {
    let bytes = include_bytes!("fixtures/image-formats/gray-alpha.jxl");
    let budget = ImageMemoryBudget::new(1024 * 1024);
    let (image, _reservation) = load_jpeg_xl_fixture(bytes, &budget).unwrap();
    assert_eq!((image.width(), image.height()), (64, 48));
    let center = &image.as_rgba()[(24 * 64 + 32) * 4..][..4];
    assert_eq!(center, [137, 137, 137, 127]);
}

fn load_jpeg_xl_fixture(
    bytes: &[u8],
    budget: &ImageMemoryBudget,
) -> Result<(Image, ImageMemoryReservation), ImportError> {
    let path = std::env::temp_dir().join(format!("rolling-pin-jxl-{}", uuid::Uuid::new_v4()));
    std::fs::write(&path, bytes).unwrap();
    let result = load_image(&path, &Config::default(), budget);
    std::fs::remove_file(path).unwrap();
    result
}
