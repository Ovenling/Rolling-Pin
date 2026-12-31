//! Initial image geometry, independent of the shared-surface presenter.
use crate::{Config, OutputGeometry, Pin, PinConstraints, Point, Size};

/// Optional logical-pixel bounds and global top-left coordinates.
#[derive(Debug, Default, Clone, Copy)]
pub struct PinPlacement {
    pub width: Option<f64>,
    pub height: Option<f64>,
    pub x: Option<f64>,
    pub y: Option<f64>,
}

impl PinPlacement {
    /// Validates geometry before any image work or daemon startup.
    ///
    /// # Errors
    /// Rejects nonfinite values and nonpositive dimensions.
    pub fn validate(self) -> Result<(), String> {
        for (name, value, dimension) in [
            ("--width", self.width, true),
            ("--height", self.height, true),
            ("--x", self.x, false),
            ("--y", self.y, false),
        ] {
            if let Some(value) = value {
                if !value.is_finite() {
                    return Err(format!("{name} must be finite"));
                }
                if dimension && value <= 0.0 {
                    return Err(format!("{name} must be greater than zero"));
                }
            }
        }
        Ok(())
    }

    /// Creates the opening size and position, retaining the source aspect ratio.
    ///
    /// # Errors
    /// Rejects invalid geometry, configuration, outputs or unrepresentable sizes.
    pub fn create_pin(
        self,
        (pixel_width, pixel_height): (u32, u32),
        output: &OutputGeometry,
        outputs: &[OutputGeometry],
        config: &Config,
    ) -> Result<Pin, String> {
        self.validate()?;
        let constraints = PinConstraints::from_config(config).map_err(message)?;
        let width = f64::from(pixel_width);
        let height = f64::from(pixel_height);
        let fit = match (self.width, self.height) {
            (Some(w), Some(h)) => (w / width).min(h / height),
            (Some(w), None) => w / width,
            (None, Some(h)) => h / height,
            (None, None) => (output.logical_rect.width() * 0.8 / width)
                .min(output.logical_rect.height() * 0.8 / height)
                .min(1.0),
        };
        let fitted = Size::new(width * fit, height * fit);
        let opening_scale = 1.0_f64.clamp(constraints.minimum_scale, constraints.maximum_scale);
        let explicit_size = self.width.is_some() || self.height.is_some();
        // Core pins apply the configured opening scale to their logical size.
        // Explicit dimensions describe the displayed size, including at reset.
        let size = if explicit_size {
            Size::new(fitted.width / opening_scale, fitted.height / opening_scale)
        } else {
            fitted
        };
        let centered_size = if explicit_size || self.x.is_some() || self.y.is_some() {
            Size::new(size.width * opening_scale, size.height * opening_scale)
        } else {
            // Preserve the established default even under nondefault zoom limits.
            size
        };
        let origin = Point::new(
            self.x.unwrap_or_else(|| {
                output.logical_rect.min.x
                    + (output.logical_rect.width() - centered_size.width) / 2.0
            }),
            self.y.unwrap_or_else(|| {
                output.logical_rect.min.y
                    + (output.logical_rect.height() - centered_size.height) / 2.0
            }),
        );
        let memory = u64::from(pixel_width)
            .checked_mul(u64::from(pixel_height) * 4)
            .ok_or("image size overflow")?;
        let mut pin = if self.x.is_some() || self.y.is_some() {
            let mut pin =
                Pin::new_across_outputs(output, outputs, origin, size, memory, constraints)
                    .map_err(message)?;
            pin.select_output_for_position(outputs).map_err(message)?;
            pin
        } else {
            Pin::new(output, origin, size, memory, constraints).map_err(message)?
        };
        let rect = pin.presentation_rect().map_err(message)?;
        if rect.is_empty() {
            return Err("pin size is too small to represent at this position".into());
        }
        if (self.x.is_some() || self.y.is_some())
            && !outputs
                .iter()
                .any(|output| output.logical_rect.intersects(rect))
        {
            let nearest = outputs
                .iter()
                .find(|output| output.stable_id == pin.output_id())
                .ok_or("no outputs available")?;
            pin.clamp_to_output(nearest, constraints).map_err(message)?;
        }
        Ok(pin)
    }
}

fn message(error: impl std::fmt::Display) -> String {
    error.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Rect;

    fn output() -> OutputGeometry {
        OutputGeometry::new("test", Rect::from_xywh(100.0, 50.0, 1000.0, 500.0).unwrap()).unwrap()
    }

    #[test]
    fn import_keeps_small_images_native_and_fits_large_images() {
        let output = output();
        let config = Config::default();
        for (width, height, expected) in [
            (100, 50, Rect::from_xywh(550.0, 275.0, 100.0, 50.0).unwrap()),
            (
                2000,
                1000,
                Rect::from_xywh(200.0, 100.0, 800.0, 400.0).unwrap(),
            ),
        ] {
            let pin = PinPlacement::default()
                .create_pin(
                    (width, height),
                    &output,
                    std::slice::from_ref(&output),
                    &config,
                )
                .unwrap();
            assert_eq!(pin.presentation_rect().unwrap(), expected);
        }
    }

    #[test]
    fn explicit_dimensions_preserve_aspect_ratio_and_allow_enlargement() {
        let output = output();
        for (width, height, expected) in [
            (Some(300.0), None, Size::new(300.0, 150.0)),
            (None, Some(75.0), Size::new(150.0, 75.0)),
            (Some(300.0), Some(75.0), Size::new(150.0, 75.0)),
            (Some(60.0), Some(75.0), Size::new(60.0, 30.0)),
            (Some(2000.0), None, Size::new(2000.0, 1000.0)),
        ] {
            let pin = PinPlacement {
                width,
                height,
                ..PinPlacement::default()
            }
            .create_pin(
                (100, 50),
                &output,
                std::slice::from_ref(&output),
                &Config::default(),
            )
            .unwrap();
            assert_eq!(pin.presentation_size().unwrap(), expected);
        }
    }

    #[test]
    fn explicit_axes_are_global_and_omitted_axes_stay_centered() {
        let output = output();
        for (x, y, expected) in [
            (Some(125.5), None, Point::new(125.5, 275.0)),
            (None, Some(200.25), Point::new(550.0, 200.25)),
            (Some(125.5), Some(200.25), Point::new(125.5, 200.25)),
            (Some(99999.0), Some(-99999.0), Point::new(1076.0, 24.0)),
        ] {
            let pin = PinPlacement {
                x,
                y,
                ..PinPlacement::default()
            }
            .create_pin(
                (100, 50),
                &output,
                std::slice::from_ref(&output),
                &Config::default(),
            )
            .unwrap();
            assert_eq!(pin.global_origin(), expected);
        }
    }

    #[test]
    fn coordinates_can_place_pins_on_negative_outputs_or_across_a_seam() {
        let outputs = [
            OutputGeometry::new("right", Rect::from_xywh(0.0, 0.0, 1000.0, 500.0).unwrap())
                .unwrap(),
            OutputGeometry::new(
                "left",
                Rect::from_xywh(-1000.0, 0.0, 1000.0, 500.0).unwrap(),
            )
            .unwrap(),
        ];
        for (x, expected_output) in [(-500.5, "left"), (-25.0, "right")] {
            let pin = PinPlacement {
                x: Some(x),
                y: Some(40.0),
                ..PinPlacement::default()
            }
            .create_pin((100, 50), &outputs[0], &outputs, &Config::default())
            .unwrap();
            assert_eq!(pin.global_origin(), Point::new(x, 40.0));
            assert_eq!(pin.output_id(), expected_output);
        }
    }

    #[test]
    fn size_reset_restores_the_opening_size() {
        let output = output();
        let outputs = std::slice::from_ref(&output);
        let config = Config::default();
        let constraints = PinConstraints::from_config(&config).unwrap();
        for (width, expected) in [
            (None, Size::new(800.0, 400.0)),
            (Some(300.0), Size::new(300.0, 150.0)),
        ] {
            let mut pin = PinPlacement {
                width,
                ..PinPlacement::default()
            }
            .create_pin((2000, 1000), &output, outputs, &config)
            .unwrap();
            let original = pin.presentation_rect().unwrap();
            let center = pin.center().unwrap();
            pin.zoom_across_outputs(center, 3.0, outputs, constraints)
                .unwrap();
            pin.reset_size_across_outputs(outputs, constraints).unwrap();
            assert_eq!(pin.presentation_rect().unwrap(), original);
            assert_eq!(pin.presentation_size().unwrap(), expected);
        }
    }

    #[test]
    fn explicit_size_and_reset_respect_a_subunit_configured_zoom_limit() {
        let output = output();
        let outputs = std::slice::from_ref(&output);
        let mut config = Config::default();
        config.pin.maximum_scale = 0.5;
        let constraints = PinConstraints::from_config(&config).unwrap();
        let image = (100, 50);
        let mut pin = PinPlacement {
            width: Some(300.0),
            ..PinPlacement::default()
        }
        .create_pin(image, &output, outputs, &config)
        .unwrap();
        let expected = Rect::from_xywh(450.0, 225.0, 300.0, 150.0).unwrap();
        assert_eq!(pin.presentation_rect().unwrap(), expected);
        pin.zoom_across_outputs(pin.center().unwrap(), 0.5, outputs, constraints)
            .unwrap();
        pin.reset_size_across_outputs(outputs, constraints).unwrap();
        assert_eq!(pin.presentation_rect().unwrap(), expected);
        let positioned = PinPlacement {
            x: Some(125.0),
            ..PinPlacement::default()
        }
        .create_pin(image, &output, outputs, &config)
        .unwrap();
        assert_eq!(
            positioned.presentation_rect().unwrap(),
            Rect::from_xywh(125.0, 287.5, 50.0, 25.0).unwrap()
        );
        let unchanged = PinPlacement::default()
            .create_pin(image, &output, outputs, &config)
            .unwrap();
        assert_eq!(
            unchanged.presentation_rect().unwrap(),
            Rect::from_xywh(550.0, 275.0, 50.0, 25.0).unwrap()
        );
    }

    #[test]
    fn positions_in_monitor_gaps_are_clamped_to_an_actual_output() {
        let outputs = [
            OutputGeometry::new("upper", Rect::from_xywh(0.0, 0.0, 1000.0, 500.0).unwrap())
                .unwrap(),
            OutputGeometry::new(
                "lower",
                Rect::from_xywh(1000.0, 500.0, 1000.0, 500.0).unwrap(),
            )
            .unwrap(),
        ];
        for (y, target, origin) in [
            (Some(100.0), 0, Point::new(976.0, 100.0)),
            (None, 1, Point::new(1300.0, 474.0)),
        ] {
            let pin = PinPlacement {
                x: Some(1300.0),
                y,
                ..PinPlacement::default()
            }
            .create_pin((100, 50), &outputs[0], &outputs, &Config::default())
            .unwrap();
            assert!(outputs.iter().any(|output| {
                output
                    .logical_rect
                    .intersects(pin.presentation_rect().unwrap())
            }));
            assert_eq!(pin.output_id(), outputs[target].stable_id);
            assert_eq!(pin.global_origin(), origin);
        }
    }

    #[test]
    fn invalid_geometry_is_rejected_at_the_socket_boundary_too() {
        for invalid in [0.0, -1.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert!(
                PinPlacement {
                    width: Some(invalid),
                    ..PinPlacement::default()
                }
                .validate()
                .is_err()
            );
            assert!(
                PinPlacement {
                    height: Some(invalid),
                    ..PinPlacement::default()
                }
                .validate()
                .is_err()
            );
        }
        for invalid in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert!(
                PinPlacement {
                    x: Some(invalid),
                    ..PinPlacement::default()
                }
                .validate()
                .is_err()
            );
            assert!(
                PinPlacement {
                    y: Some(invalid),
                    ..PinPlacement::default()
                }
                .validate()
                .is_err()
            );
        }
        let output = output();
        for height in [f64::MAX, f64::from_bits(1)] {
            assert!(
                PinPlacement {
                    height: Some(height),
                    ..PinPlacement::default()
                }
                .create_pin(
                    (100, 1),
                    &output,
                    std::slice::from_ref(&output),
                    &Config::default()
                )
                .is_err()
            );
        }
    }
}
