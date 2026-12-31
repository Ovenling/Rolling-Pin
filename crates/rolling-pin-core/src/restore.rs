//! The opaque lock is the only input target on a click-through pin.
use crate::{CoreError, OutputGeometry, Pin};

pub const EDGE: u32 = 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Handle {
    pub left: i32,
    pub top: i32,
    pub edge: u32,
}

impl Handle {
    /// Place one handle in pin-local coordinates on the largest visible slice.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    pub fn for_pin<'a>(
        pin: &Pin,
        outputs: impl Iterator<Item = &'a OutputGeometry>,
        requested: u32,
    ) -> Result<Option<Self>, CoreError> {
        let bounds = pin.presentation_rect()?;
        let visible = outputs
            .filter_map(|o| o.logical_rect.intersection(bounds))
            .max_by(|a, b| (a.width() * a.height()).total_cmp(&(b.width() * b.height())));
        Ok(visible.map(|r| {
            let edge = requested
                .min(r.width().min(r.height()).floor() as u32)
                .max(1);
            Self {
                left: (r.max.x - bounds.min.x - f64::from(edge)).round().max(0.) as i32,
                top: (r.min.y - bounds.min.y).round() as i32,
                edge,
            }
        }))
    }
}

/// Draw an opaque lock in native-endian ARGB, shared by Wayland and Windows.
pub fn paint(
    pixels: &mut [u8],
    stride: usize,
    left: usize,
    top: usize,
    width: usize,
    height: usize,
) {
    for row in 0..height {
        for col in 0..width {
            let x = col * EDGE as usize / width;
            let y = row * EDGE as usize / height;
            let outline = x == 0 || y == 0 || x == 19 || y == 19;
            let shackle = ((7..=12).contains(&x) && (3..=4).contains(&y))
                || (matches!(x, 6 | 7 | 12 | 13) && (5..=8).contains(&y));
            let lock = (5..=14).contains(&x)
                && (9..=15).contains(&y)
                && !(matches!(x, 9 | 10) && (11..=13).contains(&y));
            let color: u32 = if outline {
                0xff10_2324
            } else if shackle || lock {
                0xff11_373c
            } else {
                0xff65_e5e4
            };
            let i = (top + row) * stride + (left + col) * 4;
            pixels[i..i + 4].copy_from_slice(&color.to_ne_bytes());
        }
    }
}
