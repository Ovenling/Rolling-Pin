use std::{fmt, marker::PhantomData};

use serde::{Deserialize, Serialize};

use crate::CoreError;

pub trait CoordinateSpace: Copy + Clone + fmt::Debug + Eq + 'static {}

macro_rules! coordinate_spaces {
    ($($name:ident),+ $(,)?) => {
        $(
            #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
            pub enum $name {}
            impl CoordinateSpace for $name {}
        )+
    };
}

coordinate_spaces!(
    GlobalLogical,
    OutputLogical,
    SurfaceLocal,
    CapturePixels,
    ExportPixels,
    Local,
);

/// A finite point tagged with its coordinate space at compile time.
#[derive(Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(bound = "")]
pub struct Point<S: CoordinateSpace> {
    pub x: f64,
    pub y: f64,
    #[serde(skip)]
    space: PhantomData<S>,
}

impl<S: CoordinateSpace> fmt::Debug for Point<S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Point")
            .field("x", &self.x)
            .field("y", &self.y)
            .finish()
    }
}

impl<S: CoordinateSpace> Point<S> {
    #[must_use]
    pub const fn new(x: f64, y: f64) -> Self {
        Self {
            x,
            y,
            space: PhantomData,
        }
    }

    pub fn validate(self) -> Result<Self, CoreError> {
        if self.x.is_finite() && self.y.is_finite() {
            Ok(self)
        } else {
            Err(CoreError::NonFiniteValue("point"))
        }
    }
}

/// A non-negative finite size tagged with its coordinate space.
#[derive(Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(bound = "")]
pub struct Size<S: CoordinateSpace> {
    pub width: f64,
    pub height: f64,
    #[serde(skip)]
    space: PhantomData<S>,
}

impl<S: CoordinateSpace> fmt::Debug for Size<S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Size")
            .field("width", &self.width)
            .field("height", &self.height)
            .finish()
    }
}

impl<S: CoordinateSpace> Size<S> {
    #[must_use]
    pub const fn new(width: f64, height: f64) -> Self {
        Self {
            width,
            height,
            space: PhantomData,
        }
    }

    pub fn validate(self) -> Result<Self, CoreError> {
        if !self.width.is_finite() || !self.height.is_finite() {
            return Err(CoreError::NonFiniteValue("size"));
        }
        if self.width < 0.0 || self.height < 0.0 {
            return Err(CoreError::InvalidGeometry("size must be non-negative"));
        }
        Ok(self)
    }
}

/// A half-open, axis-aligned finite rectangle `[min, max)`.
#[derive(Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(bound = "")]
pub struct Rect<S: CoordinateSpace> {
    pub min: Point<S>,
    pub max: Point<S>,
}

impl<S: CoordinateSpace> fmt::Debug for Rect<S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Rect")
            .field("min", &self.min)
            .field("max", &self.max)
            .finish()
    }
}

impl<S: CoordinateSpace> Rect<S> {
    pub fn from_min_max(min: Point<S>, max: Point<S>) -> Result<Self, CoreError> {
        min.validate()?;
        max.validate()?;
        if max.x < min.x || max.y < min.y {
            return Err(CoreError::InvalidGeometry(
                "rectangle maximum precedes minimum",
            ));
        }
        Ok(Self { min, max })
    }

    pub fn from_xywh(x: f64, y: f64, width: f64, height: f64) -> Result<Self, CoreError> {
        Size::<S>::new(width, height).validate()?;
        let max_x = x + width;
        let max_y = y + height;
        if !x.is_finite() || !y.is_finite() || !max_x.is_finite() || !max_y.is_finite() {
            return Err(CoreError::NonFiniteValue("rectangle"));
        }
        Self::from_min_max(Point::new(x, y), Point::new(max_x, max_y))
    }

    #[must_use]
    pub fn width(self) -> f64 {
        self.max.x - self.min.x
    }

    #[must_use]
    pub fn height(self) -> f64 {
        self.max.y - self.min.y
    }

    #[must_use]
    pub fn size(self) -> Size<S> {
        Size::new(self.width(), self.height())
    }

    #[must_use]
    pub fn is_empty(self) -> bool {
        self.width() <= 0.0 || self.height() <= 0.0
    }

    #[must_use]
    pub fn area(self) -> f64 {
        self.width() * self.height()
    }

    #[must_use]
    pub fn contains(self, point: Point<S>) -> bool {
        point.x >= self.min.x
            && point.x < self.max.x
            && point.y >= self.min.y
            && point.y < self.max.y
    }

    #[must_use]
    pub fn intersects(self, other: Self) -> bool {
        self.min.x < other.max.x
            && self.max.x > other.min.x
            && self.min.y < other.max.y
            && self.max.y > other.min.y
    }

    #[must_use]
    pub fn intersection(self, other: Self) -> Option<Self> {
        let rect = Self {
            min: Point::new(self.min.x.max(other.min.x), self.min.y.max(other.min.y)),
            max: Point::new(self.max.x.min(other.max.x), self.max.y.min(other.max.y)),
        };
        (!rect.is_empty()).then_some(rect)
    }

    #[must_use]
    pub fn union_bounds(self, other: Self) -> Self {
        Self {
            min: Point::new(self.min.x.min(other.min.x), self.min.y.min(other.min.y)),
            max: Point::new(self.max.x.max(other.max.x), self.max.y.max(other.max.y)),
        }
    }

    pub fn translated(self, dx: f64, dy: f64) -> Result<Self, CoreError> {
        Self::from_min_max(
            Point::new(self.min.x + dx, self.min.y + dy),
            Point::new(self.max.x + dx, self.max.y + dy),
        )
    }
}

/// An integer half-open rectangle, normally used for capture/export pixels.
#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(bound = "")]
pub struct IntRect<S: CoordinateSpace> {
    pub min_x: i64,
    pub min_y: i64,
    pub max_x: i64,
    pub max_y: i64,
    #[serde(skip)]
    space: PhantomData<S>,
}

impl<S: CoordinateSpace> fmt::Debug for IntRect<S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("IntRect")
            .field("min_x", &self.min_x)
            .field("min_y", &self.min_y)
            .field("max_x", &self.max_x)
            .field("max_y", &self.max_y)
            .finish()
    }
}

impl<S: CoordinateSpace> IntRect<S> {
    pub fn new(min_x: i64, min_y: i64, max_x: i64, max_y: i64) -> Result<Self, CoreError> {
        if max_x < min_x || max_y < min_y {
            return Err(CoreError::InvalidGeometry(
                "integer rectangle maximum precedes minimum",
            ));
        }
        Ok(Self {
            min_x,
            min_y,
            max_x,
            max_y,
            space: PhantomData,
        })
    }

    #[must_use]
    pub fn width(self) -> u64 {
        self.max_x.abs_diff(self.min_x)
    }

    #[must_use]
    pub fn height(self) -> u64 {
        self.max_y.abs_diff(self.min_y)
    }
}

/// A 2D affine transform from one tagged coordinate space to another.
#[derive(Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(bound = "")]
pub struct Affine<From: CoordinateSpace, To: CoordinateSpace> {
    pub xx: f64,
    pub xy: f64,
    pub yx: f64,
    pub yy: f64,
    pub tx: f64,
    pub ty: f64,
    #[serde(skip)]
    spaces: PhantomData<(From, To)>,
}

impl<From: CoordinateSpace, To: CoordinateSpace> fmt::Debug for Affine<From, To> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Affine")
            .field("xx", &self.xx)
            .field("xy", &self.xy)
            .field("yx", &self.yx)
            .field("yy", &self.yy)
            .field("tx", &self.tx)
            .field("ty", &self.ty)
            .finish()
    }
}

impl<S: CoordinateSpace> Affine<S, S> {
    #[must_use]
    pub const fn identity() -> Self {
        Self::new(1.0, 0.0, 0.0, 1.0, 0.0, 0.0)
    }
}

impl<From: CoordinateSpace, To: CoordinateSpace> Affine<From, To> {
    #[must_use]
    pub const fn new(xx: f64, xy: f64, yx: f64, yy: f64, tx: f64, ty: f64) -> Self {
        Self {
            xx,
            xy,
            yx,
            yy,
            tx,
            ty,
            spaces: PhantomData,
        }
    }

    pub fn validate(self) -> Result<Self, CoreError> {
        if [self.xx, self.xy, self.yx, self.yy, self.tx, self.ty]
            .into_iter()
            .all(f64::is_finite)
        {
            Ok(self)
        } else {
            Err(CoreError::NonFiniteValue("affine transform"))
        }
    }

    #[must_use]
    pub fn transform_point(self, point: Point<From>) -> Point<To> {
        Point::new(
            self.xx.mul_add(point.x, self.xy.mul_add(point.y, self.tx)),
            self.yx.mul_add(point.x, self.yy.mul_add(point.y, self.ty)),
        )
    }

    #[must_use]
    pub fn transform_rect_bounds(self, rect: Rect<From>) -> Rect<To> {
        let corners = [
            self.transform_point(rect.min),
            self.transform_point(Point::new(rect.max.x, rect.min.y)),
            self.transform_point(rect.max),
            self.transform_point(Point::new(rect.min.x, rect.max.y)),
        ];
        let mut min_x = corners[0].x;
        let mut min_y = corners[0].y;
        let mut max_x = corners[0].x;
        let mut max_y = corners[0].y;
        for point in corners.into_iter().skip(1) {
            min_x = min_x.min(point.x);
            min_y = min_y.min(point.y);
            max_x = max_x.max(point.x);
            max_y = max_y.max(point.y);
        }
        Rect {
            min: Point::new(min_x, min_y),
            max: Point::new(max_x, max_y),
        }
    }

    pub fn inverse(self) -> Result<Affine<To, From>, CoreError> {
        self.validate()?;
        let determinant = self.xx.mul_add(self.yy, -(self.xy * self.yx));
        if determinant.abs() <= f64::EPSILON {
            return Err(CoreError::SingularTransform);
        }
        let inverse_determinant = determinant.recip();
        let xx = self.yy * inverse_determinant;
        let xy = -self.xy * inverse_determinant;
        let yx = -self.yx * inverse_determinant;
        let yy = self.xx * inverse_determinant;
        let tx = -(xx.mul_add(self.tx, xy * self.ty));
        let ty = -(yx.mul_add(self.tx, yy * self.ty));
        Ok(Affine::new(xx, xy, yx, yy, tx, ty))
    }

    #[must_use]
    pub fn then<Next: CoordinateSpace>(self, next: Affine<To, Next>) -> Affine<From, Next> {
        Affine::new(
            next.xx.mul_add(self.xx, next.xy * self.yx),
            next.xx.mul_add(self.xy, next.xy * self.yy),
            next.yx.mul_add(self.xx, next.yy * self.yx),
            next.yx.mul_add(self.xy, next.yy * self.yy),
            next.xx.mul_add(self.tx, next.xy.mul_add(self.ty, next.tx)),
            next.yx.mul_add(self.tx, next.yy.mul_add(self.ty, next.ty)),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rectangle_intersection_uses_half_open_edges() {
        let left = Rect::<GlobalLogical>::from_xywh(0.0, 0.0, 10.0, 10.0).unwrap();
        let touching = Rect::from_xywh(10.0, 0.0, 2.0, 2.0).unwrap();
        let overlapping = Rect::from_xywh(9.0, 4.0, 2.0, 2.0).unwrap();
        assert_eq!(left.intersection(touching), None);
        assert!((left.intersection(overlapping).unwrap().area() - 2.0).abs() < f64::EPSILON);
        assert!(!left.contains(Point::new(10.0, 5.0)));
    }

    #[test]
    fn affine_inverse_round_trips() {
        let transform =
            Affine::<GlobalLogical, CapturePixels>::new(0.0, 2.0, -2.0, 0.0, 300.0, 500.0);
        let point = Point::new(-12.5, 7.25);
        let round_trip = transform
            .inverse()
            .unwrap()
            .transform_point(transform.transform_point(point));
        assert!((round_trip.x - point.x).abs() < 1e-10);
        assert!((round_trip.y - point.y).abs() < 1e-10);
    }

    #[test]
    fn typed_transform_composition_matches_sequential_application() {
        let first = Affine::<GlobalLogical, OutputLogical>::new(1.5, 0.0, 0.0, 1.5, -20.0, 8.0);
        let second = Affine::<OutputLogical, CapturePixels>::new(0.0, -1.0, 1.0, 0.0, 100.0, 0.0);
        let point = Point::new(5.0, 9.0);
        assert_eq!(
            first.then(second).transform_point(point),
            second.transform_point(first.transform_point(point))
        );
    }

    #[test]
    fn geometry_rejects_invalid_numbers() {
        assert!(Rect::<GlobalLogical>::from_xywh(0.0, 0.0, -1.0, 2.0).is_err());
        assert!(
            Point::<GlobalLogical>::new(f64::NAN, 0.0)
                .validate()
                .is_err()
        );
        assert_eq!(
            Affine::<GlobalLogical, GlobalLogical>::new(0.0, 0.0, 0.0, 0.0, 0.0, 0.0)
                .inverse()
                .unwrap_err()
                .code(),
            crate::ErrorCode::SingularTransform
        );
    }
}
