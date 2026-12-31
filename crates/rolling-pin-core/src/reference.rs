//! A cropped, orthogonally transformed view of immutable source pixels.
use crate::{GlobalLogical, Size};

/// Add a column and row contribution to index the original image in pixels.
/// The renderer chooses its own interpolation weight representation.
#[derive(Debug, Clone, Copy)]
pub struct SampleAxis<T> {
    pub first: usize,
    pub second: usize,
    pub blend: T,
}

impl<T> SampleAxis<T> {
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "sample coordinates are clamped to the nonempty view"
    )]
    fn new(
        coordinate: f64,
        extent: u32,
        offset: impl Fn(u32) -> usize,
        weight: impl FnOnce(f64) -> T,
    ) -> Self {
        let last = extent - 1;
        let coordinate = coordinate.clamp(0.0, f64::from(last));
        let first = coordinate as u32;
        Self {
            first: offset(first),
            second: offset((first + 1).min(last)),
            blend: weight(coordinate - f64::from(first)),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReferenceView {
    left: u32,
    top: u32,
    width: u32,
    height: u32,
    turns: u8,
    mirrored: bool,
}

impl ReferenceView {
    pub const fn new(width: u32, height: u32) -> Self {
        Self {
            left: 0,
            top: 0,
            width,
            height,
            turns: 0,
            mirrored: false,
        }
    }

    pub const fn mirrored(self) -> bool {
        self.mirrored
    }

    pub const fn is_cropped(self, width: u32, height: u32) -> bool {
        self.width != width || self.height != height
    }

    pub const fn dimensions(self) -> (u32, u32) {
        if self.turns.is_multiple_of(2) {
            (self.width, self.height)
        } else {
            (self.height, self.width)
        }
    }

    pub fn logical_size(
        self,
        original: Size<GlobalLogical>,
        width: u32,
        height: u32,
    ) -> Size<GlobalLogical> {
        let width = original.width * f64::from(self.width) / f64::from(width);
        let height = original.height * f64::from(self.height) / f64::from(height);
        if self.turns.is_multiple_of(2) {
            Size::new(width, height)
        } else {
            Size::new(height, width)
        }
    }

    #[inline]
    pub fn source_pixel(self, mut x: u32, y: u32) -> (u32, u32) {
        if self.mirrored {
            x = self.dimensions().0 - 1 - x;
        }
        let (x, y) = match self.turns {
            0 => (x, y),
            1 => (y, self.height - 1 - x),
            2 => (self.width - 1 - x, self.height - 1 - y),
            _ => (self.width - 1 - y, x),
        };
        (self.left + x, self.top + y)
    }

    /// Column contribution to a bilinear sample in a nonempty view.
    /// Quarter turns exchange which display axis determines the source row.
    pub fn sample_column<T>(
        self,
        x: f64,
        stride_pixels: usize,
        weight: impl FnOnce(f64) -> T,
    ) -> SampleAxis<T> {
        SampleAxis::new(
            x,
            self.dimensions().0,
            |i| {
                let (sx, sy) = self.source_pixel(i, 0);
                if self.turns.is_multiple_of(2) {
                    sx as usize
                } else {
                    sy as usize * stride_pixels
                }
            },
            weight,
        )
    }

    /// Row contribution to pair with [`Self::sample_column`] using the original image stride.
    pub fn sample_row<T>(
        self,
        y: f64,
        stride_pixels: usize,
        weight: impl FnOnce(f64) -> T,
    ) -> SampleAxis<T> {
        SampleAxis::new(
            y,
            self.dimensions().1,
            |j| {
                let (sx, sy) = self.source_pixel(0, j);
                if self.turns.is_multiple_of(2) {
                    sy as usize * stride_pixels
                } else {
                    sx as usize
                }
            },
            weight,
        )
    }

    pub fn flip_horizontal(&mut self) {
        self.mirrored = !self.mirrored;
    }

    pub fn rotate_clockwise(&mut self) {
        self.turns = (self.turns + if self.mirrored { 3 } else { 1 }) % 4;
    }

    pub fn rotate_counterclockwise(&mut self) {
        self.turns = (self.turns + if self.mirrored { 1 } else { 3 }) % 4;
    }

    pub fn cropped(self, left: u32, top: u32, right: u32, bottom: u32) -> Option<Self> {
        let (width, height) = self.dimensions();
        if left >= right || top >= bottom || right > width || bottom > height {
            return None;
        }
        let a = self.source_pixel(left, top);
        let b = self.source_pixel(right - 1, bottom - 1);
        Some(Self {
            left: a.0.min(b.0),
            top: a.1.min(b.1),
            width: a.0.abs_diff(b.0) + 1,
            height: a.1.abs_diff(b.1) + 1,
            ..self
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn coordinates(view: ReferenceView) -> Vec<(u32, u32)> {
        let (width, height) = view.dimensions();
        (0..height)
            .flat_map(|y| (0..width).map(move |x| view.source_pixel(x, y)))
            .collect()
    }

    #[test]
    #[allow(
        clippy::float_cmp,
        reason = "quarter-pixel weights are exactly representable"
    )]
    fn sample_offsets_match_all_four_neighbors_after_crop_rotation_and_flip() {
        let mut view = ReferenceView::new(11, 7).cropped(2, 1, 9, 5).unwrap();
        for _ in 0..4 {
            view.rotate_clockwise();
            for _ in 0..2 {
                view.flip_horizontal();
                let (width, height) = view.dimensions();
                for y in 0..height {
                    for x in 0..width {
                        let col = view.sample_column(f64::from(x) + 0.25, 11, |f| f);
                        let row = view.sample_row(f64::from(y) + 0.75, 11, |f| f);
                        let right = (x + 1).min(width - 1);
                        let bottom = (y + 1).min(height - 1);
                        let index = |i, j| {
                            let (sx, sy) = view.source_pixel(i, j);
                            (sy * 11 + sx) as usize
                        };
                        assert_eq!(col.first + row.first, index(x, y));
                        assert_eq!(col.second + row.first, index(right, y));
                        assert_eq!(col.first + row.second, index(x, bottom));
                        assert_eq!(col.second + row.second, index(right, bottom));
                        assert_eq!(
                            [col.blend, row.blend],
                            [
                                if x == right { 0.0 } else { 0.25 },
                                if y == bottom { 0.0 } else { 0.75 },
                            ]
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn reference_rotation_and_display_horizontal_flip_use_original_pixels() {
        let mut view = ReferenceView::new(3, 2);
        view.rotate_clockwise();
        assert_eq!(view.dimensions(), (2, 3));
        assert_eq!(
            coordinates(view),
            vec![(0, 1), (0, 0), (1, 1), (1, 0), (2, 1), (2, 0)]
        );
        view.flip_horizontal();
        assert_eq!(
            coordinates(view),
            vec![(0, 0), (0, 1), (1, 0), (1, 1), (2, 0), (2, 1)]
        );
        view.rotate_clockwise();
        assert_eq!(
            coordinates(view),
            vec![(2, 0), (1, 0), (0, 0), (2, 1), (1, 1), (0, 1)]
        );
    }

    #[test]
    fn reference_crop_composes_with_rotation_and_flip() {
        let mut view = ReferenceView::new(5, 3);
        view.rotate_clockwise();
        view.flip_horizontal();
        let crop = view.cropped(1, 1, 3, 4).unwrap();
        assert_eq!(crop.dimensions(), (2, 3));
        assert_eq!(
            coordinates(crop),
            vec![(1, 1), (1, 2), (2, 1), (2, 2), (3, 1), (3, 2)]
        );
        assert_eq!(
            coordinates(crop.cropped(1, 1, 2, 3).unwrap()),
            vec![(2, 2), (3, 2)]
        );
        assert!(crop.cropped(0, 0, 0, 2).is_none());
        assert!(crop.cropped(0, 0, 3, 2).is_none());
        assert!(crop.cropped(2, 0, 1, 2).is_none());
    }

    #[test]
    fn reference_four_turns_and_two_flips_restore_view() {
        let original = ReferenceView::new(4, 7).cropped(1, 2, 4, 6).unwrap();
        let mut view = original;
        for _ in 0..4 {
            view.rotate_clockwise();
        }
        assert_eq!(view, original);
        view.flip_horizontal();
        view.flip_horizontal();
        assert_eq!(view, original);
    }

    #[test]
    fn counterclockwise_maps_non_square_source_pixels_and_inverts_clockwise() {
        let original = ReferenceView::new(3, 2);
        let mut view = original;
        view.rotate_counterclockwise();
        assert_eq!(view.dimensions(), (2, 3));
        assert_eq!(
            coordinates(view),
            vec![(2, 0), (2, 1), (1, 0), (1, 1), (0, 0), (0, 1)]
        );
        view.rotate_clockwise();
        assert_eq!(view, original);
    }

    #[test]
    fn counterclockwise_uses_displayed_axes_after_flip_and_crop() {
        let mut original = ReferenceView::new(5, 3).cropped(1, 0, 4, 2).unwrap();
        original.flip_horizontal();
        let mut view = original;
        view.rotate_counterclockwise();
        assert_eq!(
            coordinates(view),
            vec![(1, 0), (1, 1), (2, 0), (2, 1), (3, 0), (3, 1)]
        );
        view.rotate_clockwise();
        assert_eq!(view, original);
        for _ in 0..4 {
            view.rotate_counterclockwise();
        }
        assert_eq!(view, original);
    }
}
