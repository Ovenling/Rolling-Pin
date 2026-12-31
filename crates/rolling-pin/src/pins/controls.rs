//! Model behavior for reversible reference views and precise placement.
use super::{
    CoreError, GlobalLogical, HoverControl, Keysym, ModelEffect, OutputGeometry,
    PAINT_CANCELLATION_TILE_PIXELS, PaintCancellation, PaintOutcome, PinId, PinModel,
    PinSliceGeometry, Point, ReferenceView, argb_bytes, keep_pin_visible, reset_control_for_key,
};

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct CropSelection {
    pub(super) start: Option<Point<GlobalLogical>>,
    pub(super) current: Point<GlobalLogical>,
}

#[allow(
    clippy::cast_precision_loss,
    reason = "buffer indices are bounded by validated u32 dimensions"
)]
pub(super) fn paint_crop_overlay(
    target: &mut [u8],
    width: u32,
    height: u32,
    crop: CropSelection,
    geometry: PinSliceGeometry,
    cancellation: &PaintCancellation<'_>,
) -> PaintOutcome {
    let (left, top, right, bottom) = if let Some(start) = crop.start {
        (
            start.x.min(crop.current.x),
            start.y.min(crop.current.y),
            start.x.max(crop.current.x),
            start.y.max(crop.current.y),
        )
    } else {
        (
            0.0,
            0.0,
            geometry.presentation_width,
            geometry.presentation_height,
        )
    };
    for (index, pixel) in target.chunks_exact_mut(4).enumerate() {
        if index.is_multiple_of(PAINT_CANCELLATION_TILE_PIXELS) && cancellation.is_cancelled() {
            return PaintOutcome::Cancelled;
        }
        let x = geometry.pin_offset_x
            + (index % width as usize) as f64 / f64::from(width) * geometry.slice_width;
        let y = geometry.pin_offset_y
            + (index / width as usize) as f64 / f64::from(height) * geometry.slice_height;
        let inside = x >= left && x <= right && y >= top && y <= bottom;
        if inside && (x - left < 2.0 || right - x < 2.0 || y - top < 2.0 || bottom - y < 2.0) {
            pixel.copy_from_slice(&argb_bytes(255, 194, 75, 255));
        } else if !inside {
            let mut channels =
                u32::from_ne_bytes(pixel.try_into().expect("four-byte pixel")).to_be_bytes();
            for channel in &mut channels[1..] {
                *channel /= 2;
            }
            pixel.copy_from_slice(&u32::from_be_bytes(channels).to_ne_bytes());
        }
    }
    PaintOutcome::Completed
}

impl PinModel {
    pub(super) fn cancel_crop(&mut self, id: PinId) -> Result<Vec<ModelEffect>, CoreError> {
        Ok(if self.payload_mut(id)?.crop.take().is_some() {
            vec![ModelEffect::Redraw(id), ModelEffect::RefreshInputRegion(id)]
        } else {
            Vec::new()
        })
    }

    pub(super) fn cancel_crops(&mut self) -> Vec<ModelEffect> {
        self.cancel_crops_except(None)
    }

    pub(super) fn cancel_crops_except(&mut self, keep: Option<PinId>) -> Vec<ModelEffect> {
        let mut effects = Vec::new();
        for (id, payload) in &mut self.payloads {
            if Some(*id) != keep && payload.crop.take().is_some() {
                effects.extend([
                    ModelEffect::Redraw(*id),
                    ModelEffect::RefreshInputRegion(*id),
                ]);
            }
        }
        effects
    }

    pub(super) fn crop_point(
        &self,
        id: PinId,
        x: f64,
        y: f64,
    ) -> Result<Point<GlobalLogical>, CoreError> {
        Point::<GlobalLogical>::new(x, y).validate()?;
        let size = self.store.get(id)?.presentation_size()?;
        Ok(Point::new(
            x.clamp(0.0, size.width),
            y.clamp(0.0, size.height),
        ))
    }

    pub(super) fn crop_motion(
        &mut self,
        id: PinId,
        x: f64,
        y: f64,
    ) -> Result<Vec<ModelEffect>, CoreError> {
        let point = self.crop_point(id, x, y)?;
        if let Some(crop) = self.payload_mut(id)?.crop.as_mut() {
            if crop.current == point {
                return Ok(Vec::new());
            }
            crop.current = point;
        }
        Ok(vec![ModelEffect::Redraw(id)])
    }

    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "finite crop bounds are clamped to validated source pixel dimensions"
    )]
    pub(super) fn finish_crop(
        &mut self,
        id: PinId,
        x: f64,
        y: f64,
        outputs: &[OutputGeometry],
    ) -> Result<Vec<ModelEffect>, CoreError> {
        let end = self.crop_point(id, x, y)?;
        let crop = self.payload_mut(id)?.crop.take();
        let Some(start) = crop.and_then(|crop| crop.start) else {
            return Ok(vec![
                ModelEffect::Redraw(id),
                ModelEffect::RefreshInputRegion(id),
            ]);
        };
        let size = self.store.get(id)?.presentation_size()?;
        let view = self.payload(id)?.view;
        let (width, height) = view.dimensions();
        if (start.x - end.x).abs() < 2.0 || (start.y - end.y).abs() < 2.0 {
            return Ok(vec![
                ModelEffect::Redraw(id),
                ModelEffect::RefreshInputRegion(id),
            ]);
        }
        let left = (start.x.min(end.x) / size.width * f64::from(width)).floor() as u32;
        let top = (start.y.min(end.y) / size.height * f64::from(height)).floor() as u32;
        let right = ((start.x.max(end.x) / size.width * f64::from(width)).ceil() as u32).min(width);
        let bottom =
            ((start.y.max(end.y) / size.height * f64::from(height)).ceil() as u32).min(height);
        let Some(view) = view.cropped(left, top, right, bottom) else {
            return Ok(vec![
                ModelEffect::Redraw(id),
                ModelEffect::RefreshInputRegion(id),
            ]);
        };
        let origin = self.store.get(id)?.global_origin();
        let origin = Point::new(
            origin.x + f64::from(left) / f64::from(width) * size.width,
            origin.y + f64::from(top) / f64::from(height) * size.height,
        );
        self.apply_reference_view(id, view, Some(origin), outputs)
    }

    fn apply_reference_view(
        &mut self,
        id: PinId,
        view: ReferenceView,
        origin: Option<Point<GlobalLogical>>,
        outputs: &[OutputGeometry],
    ) -> Result<Vec<ModelEffect>, CoreError> {
        let payload = self.payload(id)?;
        let size = view.logical_size(
            self.store.get(id)?.source_logical_size(),
            payload.source.width(),
            payload.source.height(),
        );
        let constraints = self.store.constraints();
        let mut pin = self.store.get(id)?.clone();
        pin.set_view_logical_size(size, outputs, constraints)?;
        if let Some(origin) = origin {
            let current = pin.global_origin();
            pin.drag_across_outputs(
                origin.x - current.x,
                origin.y - current.y,
                outputs,
                constraints,
            )?;
        }
        pin.select_output_for_position(outputs)?;
        keep_pin_visible(&mut pin, outputs, constraints)?;
        *self.store.get_mut(id)? = pin;
        self.payload_mut(id)?.view = view;
        Ok(vec![
            ModelEffect::Redraw(id),
            ModelEffect::RefreshInputRegion(id),
        ])
    }

    pub(super) fn reference_control(
        &mut self,
        id: PinId,
        control: HoverControl,
        outputs: &[OutputGeometry],
    ) -> Result<Vec<ModelEffect>, CoreError> {
        let mut view = self.payload(id)?.view;
        match control {
            HoverControl::CropView => {
                let mut effects = self.cancel_crops();
                self.drag = None;
                self.payload_mut(id)?.crop = Some(CropSelection {
                    start: None,
                    current: Point::new(0.0, 0.0),
                });
                effects.extend([ModelEffect::Redraw(id), ModelEffect::RefreshInputRegion(id)]);
                Ok(effects)
            }
            HoverControl::FlipHorizontal => {
                view.flip_horizontal();
                self.apply_reference_view(id, view, None, outputs)
            }
            HoverControl::RotateClockwise => {
                view.rotate_clockwise();
                self.apply_reference_view(id, view, None, outputs)
            }
            HoverControl::RotateCounterclockwise => {
                view.rotate_counterclockwise();
                self.apply_reference_view(id, view, None, outputs)
            }
            HoverControl::ResetView => {
                let source = &self.payload(id)?.source;
                view = ReferenceView::new(source.width(), source.height());
                self.apply_reference_view(id, view, None, outputs)
            }
            _ => Err(CoreError::InvalidCommand("not a reference view control")),
        }
    }

    pub(super) fn key_event(
        &mut self,
        id: PinId,
        key: Keysym,
        control: bool,
        shift: bool,
        outputs: &[OutputGeometry],
    ) -> Result<Vec<ModelEffect>, CoreError> {
        if self.payload(id)?.clickthrough {
            return Ok(Vec::new());
        }
        if let Some(menu) = self.payload(id)?.context_menu {
            if let Some(action) = reset_control_for_key(key, control) {
                return self.select_menu(id, action, outputs);
            }
            match key {
                Keysym::Up | Keysym::Down => {
                    self.payload_mut(id)?
                        .context_menu
                        .as_mut()
                        .expect("open menu")
                        .hovered_control = menu.page.step(menu.hovered_control, key == Keysym::Up);
                    return Ok(vec![ModelEffect::Redraw(id)]);
                }
                Keysym::Left | Keysym::Escape if menu.page != super::Page::Main => {
                    return self.select_menu(id, HoverControl::Back, outputs);
                }
                Keysym::Return | Keysym::KP_Enter | Keysym::space | Keysym::Right => {
                    if let Some(item) = menu.hovered_control
                        && (key != Keysym::Right
                            || matches!(item, HoverControl::Size | HoverControl::Opacity))
                    {
                        return self.select_menu(id, item, outputs);
                    }
                    return Ok(Vec::new());
                }
                Keysym::Escape => {}
                _ => return Ok(Vec::new()),
            }
        }
        if key == Keysym::Escape {
            let mut effects = self.cancel_crop(id)?;
            if self.payload_mut(id)?.context_menu.take().is_some() {
                self.pressed_control = None;
                effects.extend([ModelEffect::Redraw(id), ModelEffect::RefreshInputRegion(id)]);
            }
            return Ok(effects);
        }
        if self.payload(id)?.crop.is_some() {
            return Ok(Vec::new());
        }
        if let Some(action) = reset_control_for_key(key, control) {
            return self.activate_control(id, action, outputs);
        }
        if control {
            return Ok(Vec::new());
        }
        let step = if shift { 10.0 } else { 1.0 };
        let (x, y) = match key {
            Keysym::Left => (-step, 0.0),
            Keysym::Right => (step, 0.0),
            Keysym::Up => (0.0, -step),
            Keysym::Down => (0.0, step),
            _ => return Ok(Vec::new()),
        };
        self.nudge(id, x, y, outputs)
    }

    pub(super) fn nudge(
        &mut self,
        id: PinId,
        x: f64,
        y: f64,
        outputs: &[OutputGeometry],
    ) -> Result<Vec<ModelEffect>, CoreError> {
        if self.payload(id)?.crop.is_some() {
            return Ok(Vec::new());
        }
        self.store.drag_across_outputs(id, x, y, outputs)?;
        let constraints = self.store.constraints();
        let pin = self.store.get_mut(id)?;
        pin.select_output_for_position(outputs)?;
        keep_pin_visible(pin, outputs, constraints)?;
        Ok(vec![ModelEffect::Reposition(id)])
    }
}
