use serde::{Deserialize, Serialize};

use crate::{Affine, CapturePixels, CoreError, GlobalLogical, Rect, Size};

/// The eight transforms defined by `wl_output_transform`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum OutputTransform {
    #[default]
    Normal,
    Rotate90,
    Rotate180,
    Rotate270,
    Flipped,
    Flipped90,
    Flipped180,
    Flipped270,
}

impl OutputTransform {
    #[must_use]
    pub const fn swaps_axes(self) -> bool {
        matches!(
            self,
            Self::Rotate90 | Self::Rotate270 | Self::Flipped90 | Self::Flipped270
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ColorDescription {
    #[default]
    Srgb,
    CompositorSdr,
    Named(String),
    Unknown,
}

/// Immutable output metadata captured at the beginning of a session.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OutputSnapshot {
    pub stable_id: String,
    pub logical_rect: Rect<GlobalLogical>,
    pub physical_size: Size<CapturePixels>,
    pub transform: OutputTransform,
    /// Effective scale as an integer numerator over 120.
    pub fractional_scale_120: u32,
    pub capture_to_global: Affine<CapturePixels, GlobalLogical>,
    pub color_description: ColorDescription,
}

impl OutputSnapshot {
    /// Builds and validates a snapshot, deriving one authoritative CPS-to-GLS matrix.
    pub fn new(
        stable_id: impl Into<String>,
        logical_rect: Rect<GlobalLogical>,
        physical_width: u32,
        physical_height: u32,
        transform: OutputTransform,
        fractional_scale_120: u32,
        color_description: ColorDescription,
    ) -> Result<Self, CoreError> {
        if logical_rect.is_empty() {
            return Err(CoreError::InvalidGeometry(
                "output logical rectangle must be non-empty",
            ));
        }
        if physical_width == 0 || physical_height == 0 {
            return Err(CoreError::InvalidGeometry(
                "output capture size must be non-empty",
            ));
        }
        if fractional_scale_120 == 0 {
            return Err(CoreError::InvalidGeometry(
                "fractional scale numerator must be non-zero",
            ));
        }
        let stable_id = stable_id.into();
        if stable_id.trim().is_empty() {
            return Err(CoreError::InvalidGeometry(
                "output stable identifier must not be empty",
            ));
        }
        let capture_to_global =
            derive_capture_to_global(logical_rect, physical_width, physical_height, transform)?;
        Ok(Self {
            stable_id,
            logical_rect,
            physical_size: Size::new(f64::from(physical_width), f64::from(physical_height)),
            transform,
            fractional_scale_120,
            capture_to_global,
            color_description,
        })
    }

    pub fn validate(&self) -> Result<(), CoreError> {
        if self.stable_id.trim().is_empty() {
            return Err(CoreError::InvalidGeometry(
                "output stable identifier must not be empty",
            ));
        }
        if self.logical_rect.is_empty() {
            return Err(CoreError::InvalidGeometry(
                "output logical rectangle must be non-empty",
            ));
        }
        self.physical_size.validate()?;
        if self.physical_size.width <= 0.0 || self.physical_size.height <= 0.0 {
            return Err(CoreError::InvalidGeometry(
                "output capture size must be non-empty",
            ));
        }
        if self.physical_size.width.fract() != 0.0
            || self.physical_size.height.fract() != 0.0
            || self.physical_size.width > f64::from(u32::MAX)
            || self.physical_size.height > f64::from(u32::MAX)
        {
            return Err(CoreError::InvalidGeometry(
                "output capture dimensions must be whole u32 pixels",
            ));
        }
        if self.fractional_scale_120 == 0 {
            return Err(CoreError::InvalidGeometry(
                "fractional scale numerator must be non-zero",
            ));
        }
        self.capture_to_global.validate()?;
        self.capture_to_global.inverse()?;
        Ok(())
    }

    #[must_use]
    pub fn effective_scale(&self) -> f64 {
        f64::from(self.fractional_scale_120) / 120.0
    }

    pub fn global_to_capture(&self) -> Result<Affine<GlobalLogical, CapturePixels>, CoreError> {
        self.capture_to_global.inverse()
    }

    pub fn physical_pixel_count(&self) -> Result<u64, CoreError> {
        self.validate()?;
        #[allow(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "validation proves these values are positive whole u32 dimensions"
        )]
        let width = self.physical_size.width as u64;
        #[allow(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "validation proves these values are positive whole u32 dimensions"
        )]
        let height = self.physical_size.height as u64;
        width.checked_mul(height).ok_or(CoreError::ResourceLimit {
            resource: "capture_pixels",
            required: u64::MAX,
            limit: u64::MAX - 1,
        })
    }
}

fn derive_capture_to_global(
    logical: Rect<GlobalLogical>,
    physical_width: u32,
    physical_height: u32,
    transform: OutputTransform,
) -> Result<Affine<CapturePixels, GlobalLogical>, CoreError> {
    let width = f64::from(physical_width);
    let height = f64::from(physical_height);
    let oriented_width = if transform.swaps_axes() {
        height
    } else {
        width
    };
    let oriented_height = if transform.swaps_axes() {
        width
    } else {
        height
    };
    let scale_x = logical.width() / oriented_width;
    let scale_y = logical.height() / oriented_height;

    let (xx, xy, yx, yy, offset_x, offset_y) = match transform {
        OutputTransform::Normal => (scale_x, 0.0, 0.0, scale_y, 0.0, 0.0),
        OutputTransform::Rotate90 => (0.0, -scale_x, scale_y, 0.0, logical.width(), 0.0),
        OutputTransform::Rotate180 => (
            -scale_x,
            0.0,
            0.0,
            -scale_y,
            logical.width(),
            logical.height(),
        ),
        OutputTransform::Rotate270 => (0.0, scale_x, -scale_y, 0.0, 0.0, logical.height()),
        OutputTransform::Flipped => (-scale_x, 0.0, 0.0, scale_y, logical.width(), 0.0),
        // Wayland applies the vertical-axis flip before rotation. Reflected
        // quarter-turns are self-inverse, unlike the unreflected rotations.
        OutputTransform::Flipped90 => (0.0, scale_x, scale_y, 0.0, 0.0, 0.0),
        OutputTransform::Flipped180 => (scale_x, 0.0, 0.0, -scale_y, 0.0, logical.height()),
        OutputTransform::Flipped270 => (
            0.0,
            -scale_x,
            -scale_y,
            0.0,
            logical.width(),
            logical.height(),
        ),
    };
    Affine::new(
        xx,
        xy,
        yx,
        yy,
        logical.min.x + offset_x,
        logical.min.y + offset_y,
    )
    .validate()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Point;

    fn logical_rect() -> Rect<GlobalLogical> {
        Rect::from_xywh(-640.0, 120.0, 640.0, 360.0).unwrap()
    }

    #[test]
    fn every_transform_maps_capture_bounds_to_logical_bounds() {
        let transforms = [
            OutputTransform::Normal,
            OutputTransform::Rotate90,
            OutputTransform::Rotate180,
            OutputTransform::Rotate270,
            OutputTransform::Flipped,
            OutputTransform::Flipped90,
            OutputTransform::Flipped180,
            OutputTransform::Flipped270,
        ];
        for transform in transforms {
            let output = OutputSnapshot::new(
                format!("output-{transform:?}"),
                logical_rect(),
                1_280,
                720,
                transform,
                240,
                ColorDescription::Srgb,
            )
            .unwrap();
            let capture_bounds = Rect::from_xywh(0.0, 0.0, 1_280.0, 720.0).unwrap();
            let transformed = output
                .capture_to_global
                .transform_rect_bounds(capture_bounds);
            let expected = logical_rect();
            for difference in [
                transformed.min.x - expected.min.x,
                transformed.min.y - expected.min.y,
                transformed.max.x - expected.max.x,
                transformed.max.y - expected.max.y,
            ] {
                assert!(difference.abs() < 1e-9, "failed for {transform:?}");
            }
        }
    }

    #[test]
    fn reflected_quarter_turns_follow_wayland_flip_then_rotation() {
        // Distinct corners expose the 180-degree error that bounds and inverse
        // round trips alone cannot detect. Coordinates are pixel centers.
        let sources = [(0.5, 0.5), (1.5, 0.5), (0.5, 2.5), (1.5, 2.5)];
        for (transform, expected) in [
            (
                OutputTransform::Flipped90,
                [(0.5, 0.5), (0.5, 1.5), (2.5, 0.5), (2.5, 1.5)],
            ),
            (
                OutputTransform::Flipped270,
                [(2.5, 1.5), (2.5, 0.5), (0.5, 1.5), (0.5, 0.5)],
            ),
        ] {
            let output = OutputSnapshot::new(
                "test",
                Rect::from_xywh(0.0, 0.0, 3.0, 2.0).unwrap(),
                2,
                3,
                transform,
                120,
                ColorDescription::Srgb,
            )
            .unwrap();
            for ((x, y), (expected_x, expected_y)) in sources.into_iter().zip(expected) {
                let actual = output.capture_to_global.transform_point(Point::new(x, y));
                assert_eq!(actual, Point::new(expected_x, expected_y), "{transform:?}");
            }
        }
    }

    #[test]
    fn output_transform_round_trips_with_negative_origin() {
        let output = OutputSnapshot::new(
            "rotated",
            logical_rect(),
            1_280,
            720,
            OutputTransform::Rotate90,
            180,
            ColorDescription::Srgb,
        )
        .unwrap();
        let capture = Point::new(123.5, 456.25);
        let round_trip = output
            .global_to_capture()
            .unwrap()
            .transform_point(output.capture_to_global.transform_point(capture));
        assert!((round_trip.x - capture.x).abs() < 1e-9);
        assert!((round_trip.y - capture.y).abs() < 1e-9);
        assert!((output.effective_scale() - 1.5).abs() < f64::EPSILON);
    }

    #[test]
    fn invalid_output_metadata_is_rejected() {
        assert!(
            OutputSnapshot::new(
                "",
                logical_rect(),
                1,
                1,
                OutputTransform::Normal,
                120,
                ColorDescription::Srgb,
            )
            .is_err()
        );
        assert!(
            OutputSnapshot::new(
                "x",
                logical_rect(),
                0,
                1,
                OutputTransform::Normal,
                120,
                ColorDescription::Srgb,
            )
            .is_err()
        );
    }

    #[test]
    fn generated_transform_domain_round_trips_and_preserves_output_bounds() {
        let transforms = [
            OutputTransform::Normal,
            OutputTransform::Rotate90,
            OutputTransform::Rotate180,
            OutputTransform::Rotate270,
            OutputTransform::Flipped,
            OutputTransform::Flipped90,
            OutputTransform::Flipped180,
            OutputTransform::Flipped270,
        ];
        let origins = [
            (-8_192.25, -2_160.5),
            (-1.0, 0.0),
            (0.0, 0.0),
            (4_096.75, 73.5),
        ];
        let logical_sizes = [(320.0, 200.0), (853.0, 480.0), (2_048.0, 1_152.0)];
        let physical_sizes = [(640_u32, 400_u32), (1_280, 720), (2_560, 1_440)];
        let scales = [120_u32, 150, 180, 240];

        let mut checked_points = 0_usize;
        for transform in transforms {
            for (origin_x, origin_y) in origins {
                for (logical_width, logical_height) in logical_sizes {
                    for (physical_width, physical_height) in physical_sizes {
                        for scale in scales {
                            let logical =
                                Rect::from_xywh(origin_x, origin_y, logical_width, logical_height)
                                    .unwrap();
                            let output = OutputSnapshot::new(
                                "generated",
                                logical,
                                physical_width,
                                physical_height,
                                transform,
                                scale,
                                ColorDescription::Srgb,
                            )
                            .unwrap();
                            let inverse = output.global_to_capture().unwrap();
                            let capture_bounds = Rect::from_xywh(
                                0.0,
                                0.0,
                                f64::from(physical_width),
                                f64::from(physical_height),
                            )
                            .unwrap();
                            let mapped_bounds = output
                                .capture_to_global
                                .transform_rect_bounds(capture_bounds);
                            for difference in [
                                mapped_bounds.min.x - logical.min.x,
                                mapped_bounds.min.y - logical.min.y,
                                mapped_bounds.max.x - logical.max.x,
                                mapped_bounds.max.y - logical.max.y,
                            ] {
                                assert!(difference.abs() < 1e-8, "{transform:?}: {difference}");
                            }

                            for x_step in 0..=7 {
                                for y_step in 0..=7 {
                                    let point = Point::new(
                                        f64::from(physical_width) * f64::from(x_step) / 7.0,
                                        f64::from(physical_height) * f64::from(y_step) / 7.0,
                                    );
                                    let round_trip = inverse.transform_point(
                                        output.capture_to_global.transform_point(point),
                                    );
                                    assert!((round_trip.x - point.x).abs() < 1e-8);
                                    assert!((round_trip.y - point.y).abs() < 1e-8);
                                    checked_points += 1;
                                }
                            }
                        }
                    }
                }
            }
        }
        assert_eq!(checked_points, 73_728);
    }
}
