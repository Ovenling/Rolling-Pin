use std::fmt;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{Config, CoreError, GlobalLogical, OutputSnapshot, Point, Rect, Size};

pub const DEFAULT_REACHABLE_LOGICAL: f64 = 24.0;

/// Stable process-local identity for one independently presented pin.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct PinId(Uuid);

impl PinId {
    #[must_use]
    pub fn new() -> Self {
        Self(Uuid::new_v4())
    }

    #[must_use]
    pub const fn from_uuid(value: Uuid) -> Self {
        Self(value)
    }

    #[must_use]
    pub const fn as_uuid(self) -> Uuid {
        self.0
    }
}

impl Default for PinId {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Display for PinId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(formatter)
    }
}

/// Output identity and logical geometry used by presentation calculations.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OutputGeometry {
    pub stable_id: String,
    pub logical_rect: Rect<GlobalLogical>,
}

impl OutputGeometry {
    pub fn new(
        stable_id: impl Into<String>,
        logical_rect: Rect<GlobalLogical>,
    ) -> Result<Self, CoreError> {
        let geometry = Self {
            stable_id: stable_id.into(),
            logical_rect,
        };
        geometry.validate()?;
        Ok(geometry)
    }

    pub fn validate(&self) -> Result<(), CoreError> {
        if self.stable_id.trim().is_empty() {
            return Err(CoreError::InvalidGeometry(
                "pin output identifier must not be empty",
            ));
        }
        self.logical_rect.min.validate()?;
        self.logical_rect.max.validate()?;
        if self.logical_rect.is_empty() {
            return Err(CoreError::InvalidGeometry(
                "pin output geometry must be non-empty",
            ));
        }
        Ok(())
    }
}

impl From<&OutputSnapshot> for OutputGeometry {
    fn from(snapshot: &OutputSnapshot) -> Self {
        Self {
            stable_id: snapshot.stable_id.clone(),
            logical_rect: snapshot.logical_rect,
        }
    }
}

/// Immutable presentation policy copied from a validated configuration.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PinConstraints {
    pub default_opacity: f64,
    pub minimum_opacity: f64,
    pub minimum_scale: f64,
    pub maximum_scale: f64,
    pub wheel_factor: f64,
    pub reachable_logical: f64,
}

impl PinConstraints {
    pub fn from_config(config: &Config) -> Result<Self, CoreError> {
        config.validate()?;
        Ok(Self {
            default_opacity: config.pin.default_opacity,
            minimum_opacity: config.pin.minimum_opacity,
            minimum_scale: config.pin.minimum_scale,
            maximum_scale: config.pin.maximum_scale,
            wheel_factor: config.pin.wheel_factor,
            reachable_logical: DEFAULT_REACHABLE_LOGICAL,
        })
    }

    pub fn validate(self) -> Result<Self, CoreError> {
        for (name, value) in [
            ("pin.default_opacity", self.default_opacity),
            ("pin.minimum_opacity", self.minimum_opacity),
            ("pin.minimum_scale", self.minimum_scale),
            ("pin.maximum_scale", self.maximum_scale),
            ("pin.wheel_factor", self.wheel_factor),
            ("pin.reachable_logical", self.reachable_logical),
        ] {
            if !value.is_finite() {
                return Err(CoreError::NonFiniteValue(name));
            }
        }
        if self.minimum_opacity <= 0.0
            || self.minimum_opacity > self.default_opacity
            || self.default_opacity > 1.0
            || self.minimum_scale <= 0.0
            || self.minimum_scale > self.maximum_scale
            || self.wheel_factor <= 1.0
            || self.reachable_logical <= 0.0
        {
            return Err(CoreError::InvalidGeometry(
                "pin presentation constraints are inconsistent",
            ));
        }
        Ok(self)
    }
}

/// Presentation-only state for one immutable flattened screenshot.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Pin {
    id: PinId,
    output_id: String,
    source_logical_size: Size<GlobalLogical>,
    view_logical_size: Size<GlobalLogical>,
    global_origin: Point<GlobalLogical>,
    scale: f64,
    opacity: f64,
    /// Accounted bytes retained by the immutable source payload.
    source_memory_bytes: u64,
}

impl Pin {
    pub fn new(
        output: &OutputGeometry,
        global_origin: Point<GlobalLogical>,
        source_logical_size: Size<GlobalLogical>,
        source_memory_bytes: u64,
        constraints: PinConstraints,
    ) -> Result<Self, CoreError> {
        output.validate()?;
        constraints.validate()?;
        let mut pin = Self {
            id: PinId::new(),
            output_id: output.stable_id.clone(),
            source_logical_size,
            view_logical_size: source_logical_size,
            global_origin,
            scale: 1.0_f64.clamp(constraints.minimum_scale, constraints.maximum_scale),
            opacity: constraints.default_opacity,
            source_memory_bytes,
        };
        pin.validate(constraints)?;
        pin.clamp_to_output(output, constraints)?;
        Ok(pin)
    }

    /// Creates a pin whose initial rectangle may span multiple outputs.
    pub fn new_across_outputs(
        initial_output: &OutputGeometry,
        outputs: &[OutputGeometry],
        global_origin: Point<GlobalLogical>,
        source_logical_size: Size<GlobalLogical>,
        source_memory_bytes: u64,
        constraints: PinConstraints,
    ) -> Result<Self, CoreError> {
        initial_output.validate()?;
        if !outputs
            .iter()
            .any(|output| output.stable_id == initial_output.stable_id)
        {
            return Err(CoreError::NoOutput);
        }
        let mut pin = Self {
            id: PinId::new(),
            output_id: initial_output.stable_id.clone(),
            source_logical_size,
            view_logical_size: source_logical_size,
            global_origin,
            scale: 1.0_f64.clamp(constraints.minimum_scale, constraints.maximum_scale),
            opacity: constraints.default_opacity,
            source_memory_bytes,
        };
        pin.validate(constraints)?;
        pin.clamp_to_outputs(outputs, constraints)?;
        Ok(pin)
    }

    #[must_use]
    pub const fn id(&self) -> PinId {
        self.id
    }

    #[must_use]
    pub fn output_id(&self) -> &str {
        &self.output_id
    }

    #[must_use]
    pub const fn source_logical_size(&self) -> Size<GlobalLogical> {
        self.source_logical_size
    }

    #[must_use]
    pub const fn global_origin(&self) -> Point<GlobalLogical> {
        self.global_origin
    }

    #[must_use]
    pub const fn scale(&self) -> f64 {
        self.scale
    }

    #[must_use]
    pub const fn opacity(&self) -> f64 {
        self.opacity
    }

    #[must_use]
    pub const fn source_memory_bytes(&self) -> u64 {
        self.source_memory_bytes
    }

    pub fn validate(&self, constraints: PinConstraints) -> Result<(), CoreError> {
        constraints.validate()?;
        self.global_origin.validate()?;
        self.source_logical_size.validate()?;
        if self.output_id.trim().is_empty() {
            return Err(CoreError::InvalidGeometry(
                "pin output identifier must not be empty",
            ));
        }
        if self.source_logical_size.width <= 0.0 || self.source_logical_size.height <= 0.0 {
            return Err(CoreError::InvalidGeometry(
                "pin source logical size must be non-empty",
            ));
        }
        if self.source_memory_bytes == 0 {
            return Err(CoreError::InvalidGeometry(
                "pin source payload must account for at least one byte",
            ));
        }
        if !self.scale.is_finite()
            || !(constraints.minimum_scale..=constraints.maximum_scale).contains(&self.scale)
        {
            return Err(CoreError::InvalidGeometry(
                "pin scale is outside configured bounds",
            ));
        }
        if !self.opacity.is_finite() || !(constraints.minimum_opacity..=1.0).contains(&self.opacity)
        {
            return Err(CoreError::InvalidGeometry(
                "pin opacity is outside configured bounds",
            ));
        }
        self.presentation_size()?;
        Ok(())
    }

    /// Changes the displayed base size without modifying source metrics or zoom.
    pub fn set_view_logical_size(
        &mut self,
        size: Size<GlobalLogical>,
        outputs: &[OutputGeometry],
        constraints: PinConstraints,
    ) -> Result<(), CoreError> {
        size.validate()?;
        if size.width <= 0.0 || size.height <= 0.0 {
            return Err(CoreError::InvalidGeometry("pin view must be non-empty"));
        }
        let center = self.center()?;
        let mut next = self.clone();
        next.view_logical_size = size;
        let presentation = next.presentation_size()?;
        next.global_origin = Point::new(
            center.x - presentation.width / 2.0,
            center.y - presentation.height / 2.0,
        );
        next.clamp_to_outputs(outputs, constraints)?;
        next.validate(constraints)?;
        *self = next;
        Ok(())
    }

    pub fn presentation_size(&self) -> Result<Size<GlobalLogical>, CoreError> {
        let size = Size::new(
            self.view_logical_size.width * self.scale,
            self.view_logical_size.height * self.scale,
        );
        size.validate()?;
        if size.width <= 0.0 || size.height <= 0.0 {
            return Err(CoreError::InvalidGeometry(
                "pin presentation size must be non-empty",
            ));
        }
        Ok(size)
    }

    pub fn presentation_rect(&self) -> Result<Rect<GlobalLogical>, CoreError> {
        let size = self.presentation_size()?;
        Rect::from_xywh(
            self.global_origin.x,
            self.global_origin.y,
            size.width,
            size.height,
        )
    }

    pub fn center(&self) -> Result<Point<GlobalLogical>, CoreError> {
        let size = self.presentation_size()?;
        Point::new(
            self.global_origin.x + size.width / 2.0,
            self.global_origin.y + size.height / 2.0,
        )
        .validate()
    }

    /// Applies multiplicative wheel zoom while retaining the source point under the pointer.
    pub fn zoom_by_steps(
        &mut self,
        pointer: Point<GlobalLogical>,
        wheel_steps: f64,
        output: &OutputGeometry,
        constraints: PinConstraints,
    ) -> Result<f64, CoreError> {
        self.require_current_output(output)?;
        constraints.validate()?;
        pointer.validate()?;
        if !wheel_steps.is_finite() {
            return Err(CoreError::NonFiniteValue("pin wheel steps"));
        }
        if !self.presentation_rect()?.contains(pointer) {
            return Err(CoreError::InvalidGeometry(
                "pin zoom pointer must be inside the image",
            ));
        }
        let source_x = (pointer.x - self.global_origin.x) / self.scale;
        let source_y = (pointer.y - self.global_origin.y) / self.scale;
        let multiplier = constraints.wheel_factor.powf(wheel_steps);
        let requested_scale = self.scale * multiplier;
        let target_scale = if requested_scale.is_nan() {
            return Err(CoreError::NonFiniteValue("pin zoom scale"));
        } else if requested_scale.is_infinite() {
            if wheel_steps.is_sign_positive() {
                constraints.maximum_scale
            } else {
                constraints.minimum_scale
            }
        } else {
            requested_scale.clamp(constraints.minimum_scale, constraints.maximum_scale)
        };
        let proposed_origin = Point::new(
            pointer.x - source_x * target_scale,
            pointer.y - source_y * target_scale,
        )
        .validate()?;
        let target_size = Size::new(
            self.view_logical_size.width * target_scale,
            self.view_logical_size.height * target_scale,
        )
        .validate()?;
        let clamped = clamp_origin(
            proposed_origin,
            target_size,
            output.logical_rect,
            constraints.reachable_logical,
        )?;
        self.scale = target_scale;
        self.global_origin = clamped;
        Ok(target_scale)
    }

    pub fn set_opacity(
        &mut self,
        requested_opacity: f64,
        constraints: PinConstraints,
    ) -> Result<f64, CoreError> {
        constraints.validate()?;
        if !requested_opacity.is_finite() {
            return Err(CoreError::NonFiniteValue("pin opacity"));
        }
        self.opacity = requested_opacity.clamp(constraints.minimum_opacity, 1.0);
        Ok(self.opacity)
    }

    /// Restores the configured initial size around the current center.
    pub fn reset_size_across_outputs(
        &mut self,
        outputs: &[OutputGeometry],
        constraints: PinConstraints,
    ) -> Result<f64, CoreError> {
        constraints.validate()?;
        let center = self.center()?;
        let target_scale = 1.0_f64.clamp(constraints.minimum_scale, constraints.maximum_scale);
        let target_size = Size::new(
            self.view_logical_size.width * target_scale,
            self.view_logical_size.height * target_scale,
        )
        .validate()?;
        let origin = Point::new(
            center.x - target_size.width / 2.0,
            center.y - target_size.height / 2.0,
        )
        .validate()?;
        let clamped = clamp_origin(
            origin,
            target_size,
            desktop_bounds(outputs)?,
            constraints.reachable_logical,
        )?;
        self.scale = target_scale;
        self.global_origin = clamped;
        Ok(target_scale)
    }

    pub fn drag_by(
        &mut self,
        delta_x: f64,
        delta_y: f64,
        output: &OutputGeometry,
        constraints: PinConstraints,
    ) -> Result<Point<GlobalLogical>, CoreError> {
        self.require_current_output(output)?;
        constraints.validate()?;
        if !delta_x.is_finite() || !delta_y.is_finite() {
            return Err(CoreError::NonFiniteValue("pin drag delta"));
        }
        let proposed = Point::new(
            self.global_origin.x + delta_x,
            self.global_origin.y + delta_y,
        )
        .validate()?;
        self.global_origin = clamp_origin(
            proposed,
            self.presentation_size()?,
            output.logical_rect,
            constraints.reachable_logical,
        )?;
        Ok(self.global_origin)
    }

    /// Moves the pin in the continuous global desktop coordinate space.
    ///
    /// The output union is used only as one outer reachability boundary. The
    /// pin is deliberately not clamped to, or migrated between, individual
    /// outputs, so it can straddle an output seam (and retain a position over
    /// a logical gap between outputs).
    pub fn drag_across_outputs(
        &mut self,
        delta_x: f64,
        delta_y: f64,
        outputs: &[OutputGeometry],
        constraints: PinConstraints,
    ) -> Result<Point<GlobalLogical>, CoreError> {
        constraints.validate()?;
        if !delta_x.is_finite() || !delta_y.is_finite() {
            return Err(CoreError::NonFiniteValue("pin drag delta"));
        }
        let proposed = Point::new(
            self.global_origin.x + delta_x,
            self.global_origin.y + delta_y,
        )
        .validate()?;
        self.global_origin = clamp_origin(
            proposed,
            self.presentation_size()?,
            desktop_bounds(outputs)?,
            constraints.reachable_logical,
        )?;
        Ok(self.global_origin)
    }

    /// Zooms around a global pointer without selecting a destination output.
    pub fn zoom_across_outputs(
        &mut self,
        pointer: Point<GlobalLogical>,
        wheel_steps: f64,
        outputs: &[OutputGeometry],
        constraints: PinConstraints,
    ) -> Result<f64, CoreError> {
        constraints.validate()?;
        pointer.validate()?;
        if !wheel_steps.is_finite() {
            return Err(CoreError::NonFiniteValue("pin wheel steps"));
        }
        if !self.presentation_rect()?.contains(pointer) {
            return Err(CoreError::InvalidGeometry(
                "pin zoom pointer must be inside the image",
            ));
        }
        let source_x = (pointer.x - self.global_origin.x) / self.scale;
        let source_y = (pointer.y - self.global_origin.y) / self.scale;
        let multiplier = constraints.wheel_factor.powf(wheel_steps);
        let requested_scale = self.scale * multiplier;
        let target_scale = if requested_scale.is_nan() {
            return Err(CoreError::NonFiniteValue("pin zoom scale"));
        } else if requested_scale.is_infinite() {
            if wheel_steps.is_sign_positive() {
                constraints.maximum_scale
            } else {
                constraints.minimum_scale
            }
        } else {
            requested_scale.clamp(constraints.minimum_scale, constraints.maximum_scale)
        };
        let proposed_origin = Point::new(
            pointer.x - source_x * target_scale,
            pointer.y - source_y * target_scale,
        )
        .validate()?;
        let target_size = Size::new(
            self.view_logical_size.width * target_scale,
            self.view_logical_size.height * target_scale,
        )
        .validate()?;
        self.scale = target_scale;
        self.global_origin = clamp_origin(
            proposed_origin,
            target_size,
            desktop_bounds(outputs)?,
            constraints.reachable_logical,
        )?;
        Ok(target_scale)
    }

    /// Reapplies only the continuous desktop's outer reachability boundary.
    pub fn clamp_to_outputs(
        &mut self,
        outputs: &[OutputGeometry],
        constraints: PinConstraints,
    ) -> Result<Point<GlobalLogical>, CoreError> {
        constraints.validate()?;
        self.global_origin = clamp_origin(
            self.global_origin,
            self.presentation_size()?,
            desktop_bounds(outputs)?,
            constraints.reachable_logical,
        )?;
        Ok(self.global_origin)
    }

    /// Updates the associated output without moving the global pin rectangle.
    pub fn select_output_for_position(
        &mut self,
        outputs: &[OutputGeometry],
    ) -> Result<bool, CoreError> {
        desktop_bounds(outputs)?;
        let center = self.center()?;
        let rect = self.presentation_rect()?;
        let target = outputs
            .iter()
            .find(|output| output.logical_rect.contains(center))
            .or_else(|| {
                outputs.iter().find(|output| {
                    output.stable_id == self.output_id
                        && output.logical_rect.intersection(rect).is_some()
                })
            })
            .or_else(|| {
                outputs
                    .iter()
                    .filter_map(|output| {
                        output.logical_rect.intersection(rect).map(|intersection| {
                            (output, intersection.width() * intersection.height())
                        })
                    })
                    .max_by(|a, b| a.1.total_cmp(&b.1))
                    .map(|(output, _)| output)
            })
            .or_else(|| {
                outputs.iter().min_by(|a, b| {
                    let distance = |output: &OutputGeometry| {
                        let x = center
                            .x
                            .clamp(output.logical_rect.min.x, output.logical_rect.max.x);
                        let y = center
                            .y
                            .clamp(output.logical_rect.min.y, output.logical_rect.max.y);
                        (center.x - x).hypot(center.y - y)
                    };
                    distance(a).total_cmp(&distance(b))
                })
            })
            .ok_or(CoreError::NoOutput)?;
        if self.output_id == target.stable_id {
            return Ok(false);
        }
        self.output_id.clone_from(&target.stable_id);
        Ok(true)
    }

    pub fn clamp_to_output(
        &mut self,
        output: &OutputGeometry,
        constraints: PinConstraints,
    ) -> Result<Point<GlobalLogical>, CoreError> {
        self.require_current_output(output)?;
        self.global_origin = clamp_origin(
            self.global_origin,
            self.presentation_size()?,
            output.logical_rect,
            constraints.reachable_logical,
        )?;
        Ok(self.global_origin)
    }

    /// Decides migration from the pin center without mutating presentation state.
    pub fn migration_decision(
        &self,
        outputs: &[OutputGeometry],
        constraints: PinConstraints,
    ) -> Result<PinMigrationDecision, CoreError> {
        constraints.validate()?;
        let center = self.center()?;
        let mut containing_output = None;
        for (index, output) in outputs.iter().enumerate() {
            output.validate()?;
            if outputs[..index]
                .iter()
                .any(|existing| existing.stable_id == output.stable_id)
            {
                return Err(CoreError::DuplicateId);
            }
            if containing_output.is_none() && output.logical_rect.contains(center) {
                containing_output = Some(output);
            }
        }
        let Some(target) = containing_output else {
            return Ok(PinMigrationDecision::OutsideAllOutputs { pin_id: self.id });
        };
        if target.stable_id == self.output_id {
            return Ok(PinMigrationDecision::Remain { pin_id: self.id });
        }
        let target_origin = clamp_origin(
            self.global_origin,
            self.presentation_size()?,
            target.logical_rect,
            constraints.reachable_logical,
        )?;
        Ok(PinMigrationDecision::Migrate {
            pin_id: self.id,
            from_output_id: self.output_id.clone(),
            to_output_id: target.stable_id.clone(),
            target_origin,
        })
    }

    pub fn apply_migration(&mut self, decision: &PinMigrationDecision) -> Result<bool, CoreError> {
        match decision {
            PinMigrationDecision::Remain { pin_id }
            | PinMigrationDecision::OutsideAllOutputs { pin_id } => {
                if *pin_id != self.id {
                    return Err(CoreError::InvalidCommand(
                        "pin migration decision belongs to another pin",
                    ));
                }
                Ok(false)
            }
            PinMigrationDecision::Migrate {
                pin_id,
                from_output_id,
                to_output_id,
                target_origin,
            } => {
                if *pin_id != self.id || *from_output_id != self.output_id {
                    return Err(CoreError::InvalidCommand(
                        "pin migration decision is stale or belongs to another pin",
                    ));
                }
                target_origin.validate()?;
                self.output_id.clone_from(to_output_id);
                self.global_origin = *target_origin;
                Ok(true)
            }
        }
    }

    fn require_current_output(&self, output: &OutputGeometry) -> Result<(), CoreError> {
        output.validate()?;
        if output.stable_id != self.output_id {
            return Err(CoreError::InvalidCommand(
                "pin operation used geometry from a different output",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "decision", rename_all = "snake_case")]
pub enum PinMigrationDecision {
    Remain {
        pin_id: PinId,
    },
    Migrate {
        pin_id: PinId,
        from_output_id: String,
        to_output_id: String,
        target_origin: Point<GlobalLogical>,
    },
    OutsideAllOutputs {
        pin_id: PinId,
    },
}

/// Bounded owner for independent pin presentation states.
#[derive(Debug, Clone)]
pub struct PinStore {
    pins: Vec<Pin>,
    constraints: PinConstraints,
    maximum_count: usize,
    maximum_source_memory_bytes: u64,
    source_memory_bytes: u64,
}

impl PinStore {
    pub fn from_config(config: &Config) -> Result<Self, CoreError> {
        config.validate()?;
        Ok(Self {
            pins: Vec::new(),
            constraints: PinConstraints::from_config(config)?,
            maximum_count: config.pin.maximum_count,
            maximum_source_memory_bytes: config.limits.maximum_image_memory_bytes(),
            source_memory_bytes: 0,
        })
    }

    #[must_use]
    pub fn constraints(&self) -> PinConstraints {
        self.constraints
    }

    #[must_use]
    pub const fn maximum_count(&self) -> usize {
        self.maximum_count
    }

    #[must_use]
    pub const fn maximum_source_memory_bytes(&self) -> u64 {
        self.maximum_source_memory_bytes
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.pins.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.pins.is_empty()
    }

    #[must_use]
    pub fn source_memory_bytes(&self) -> u64 {
        self.source_memory_bytes
    }

    #[must_use]
    pub fn pins(&self) -> &[Pin] {
        &self.pins
    }

    pub fn create(
        &mut self,
        output: &OutputGeometry,
        global_origin: Point<GlobalLogical>,
        source_logical_size: Size<GlobalLogical>,
        source_memory_bytes: u64,
    ) -> Result<PinId, CoreError> {
        let pin = Pin::new(
            output,
            global_origin,
            source_logical_size,
            source_memory_bytes,
            self.constraints,
        )?;
        let id = pin.id;
        self.insert(pin)?;
        Ok(id)
    }

    pub fn insert(&mut self, pin: Pin) -> Result<(), CoreError> {
        pin.validate(self.constraints)?;
        if self.pins.iter().any(|existing| existing.id == pin.id) {
            return Err(CoreError::DuplicateId);
        }
        let required_count = self
            .pins
            .len()
            .checked_add(1)
            .ok_or(CoreError::ResourceLimit {
                resource: "active_pins",
                required: u64::MAX,
                limit: u64::try_from(self.maximum_count).unwrap_or(u64::MAX),
            })?;
        if required_count > self.maximum_count {
            return Err(CoreError::ResourceLimit {
                resource: "active_pins",
                required: u64::try_from(required_count).unwrap_or(u64::MAX),
                limit: u64::try_from(self.maximum_count).unwrap_or(u64::MAX),
            });
        }
        let required_memory = self
            .source_memory_bytes
            .checked_add(pin.source_memory_bytes)
            .ok_or(CoreError::ResourceLimit {
                resource: "pin_source_memory_bytes",
                required: u64::MAX,
                limit: self.maximum_source_memory_bytes,
            })?;
        if required_memory > self.maximum_source_memory_bytes {
            return Err(CoreError::ResourceLimit {
                resource: "pin_source_memory_bytes",
                required: required_memory,
                limit: self.maximum_source_memory_bytes,
            });
        }
        self.source_memory_bytes = required_memory;
        self.pins.push(pin);
        Ok(())
    }

    pub fn remove(&mut self, id: PinId) -> Result<Pin, CoreError> {
        let index = self
            .pins
            .iter()
            .position(|pin| pin.id == id)
            .ok_or_else(|| CoreError::MissingPin(id.to_string()))?;
        let pin = self.pins.remove(index);
        self.source_memory_bytes = self
            .source_memory_bytes
            .checked_sub(pin.source_memory_bytes)
            .ok_or(CoreError::InvalidCommand(
                "pin source memory accounting underflow",
            ))?;
        Ok(pin)
    }

    pub fn get(&self, id: PinId) -> Result<&Pin, CoreError> {
        self.pins
            .iter()
            .find(|pin| pin.id == id)
            .ok_or_else(|| CoreError::MissingPin(id.to_string()))
    }

    pub fn get_mut(&mut self, id: PinId) -> Result<&mut Pin, CoreError> {
        self.pins
            .iter_mut()
            .find(|pin| pin.id == id)
            .ok_or_else(|| CoreError::MissingPin(id.to_string()))
    }

    pub fn zoom(
        &mut self,
        id: PinId,
        pointer: Point<GlobalLogical>,
        wheel_steps: f64,
        output: &OutputGeometry,
    ) -> Result<f64, CoreError> {
        let constraints = self.constraints;
        self.get_mut(id)?
            .zoom_by_steps(pointer, wheel_steps, output, constraints)
    }

    pub fn drag(
        &mut self,
        id: PinId,
        delta_x: f64,
        delta_y: f64,
        output: &OutputGeometry,
    ) -> Result<Point<GlobalLogical>, CoreError> {
        let constraints = self.constraints;
        self.get_mut(id)?
            .drag_by(delta_x, delta_y, output, constraints)
    }

    pub fn drag_across_outputs(
        &mut self,
        id: PinId,
        delta_x: f64,
        delta_y: f64,
        outputs: &[OutputGeometry],
    ) -> Result<Point<GlobalLogical>, CoreError> {
        let constraints = self.constraints;
        self.get_mut(id)?
            .drag_across_outputs(delta_x, delta_y, outputs, constraints)
    }

    pub fn zoom_across_outputs(
        &mut self,
        id: PinId,
        pointer: Point<GlobalLogical>,
        wheel_steps: f64,
        outputs: &[OutputGeometry],
    ) -> Result<f64, CoreError> {
        let constraints = self.constraints;
        self.get_mut(id)?
            .zoom_across_outputs(pointer, wheel_steps, outputs, constraints)
    }

    pub fn set_opacity(&mut self, id: PinId, opacity: f64) -> Result<f64, CoreError> {
        let constraints = self.constraints;
        self.get_mut(id)?.set_opacity(opacity, constraints)
    }

    pub fn reset_opacity(&mut self, id: PinId) -> Result<f64, CoreError> {
        self.set_opacity(id, self.constraints.default_opacity)
    }

    pub fn reset_size_across_outputs(
        &mut self,
        id: PinId,
        outputs: &[OutputGeometry],
    ) -> Result<f64, CoreError> {
        let constraints = self.constraints;
        self.get_mut(id)?
            .reset_size_across_outputs(outputs, constraints)
    }

    pub fn migration_decision(
        &self,
        id: PinId,
        outputs: &[OutputGeometry],
    ) -> Result<PinMigrationDecision, CoreError> {
        self.get(id)?.migration_decision(outputs, self.constraints)
    }

    pub fn apply_migration(&mut self, decision: &PinMigrationDecision) -> Result<bool, CoreError> {
        let id = decision.pin_id();
        self.get_mut(id)?.apply_migration(decision)
    }
}

impl PinMigrationDecision {
    #[must_use]
    pub const fn pin_id(&self) -> PinId {
        match self {
            Self::Remain { pin_id }
            | Self::Migrate { pin_id, .. }
            | Self::OutsideAllOutputs { pin_id } => *pin_id,
        }
    }
}

fn clamp_origin(
    proposed: Point<GlobalLogical>,
    presentation_size: Size<GlobalLogical>,
    output: Rect<GlobalLogical>,
    reachable_logical: f64,
) -> Result<Point<GlobalLogical>, CoreError> {
    proposed.validate()?;
    presentation_size.validate()?;
    output.min.validate()?;
    output.max.validate()?;
    if presentation_size.width <= 0.0
        || presentation_size.height <= 0.0
        || output.is_empty()
        || !reachable_logical.is_finite()
        || reachable_logical <= 0.0
    {
        return Err(CoreError::InvalidGeometry(
            "pin clamp geometry must be finite and non-empty",
        ));
    }
    let x = clamp_axis(
        proposed.x,
        presentation_size.width,
        output.min.x,
        output.max.x,
        reachable_logical,
    );
    let y = clamp_axis(
        proposed.y,
        presentation_size.height,
        output.min.y,
        output.max.y,
        reachable_logical,
    );
    Point::new(x, y).validate()
}

fn desktop_bounds(outputs: &[OutputGeometry]) -> Result<Rect<GlobalLogical>, CoreError> {
    let Some(first) = outputs.first() else {
        return Err(CoreError::NoOutput);
    };
    first.validate()?;
    let mut min_x = first.logical_rect.min.x;
    let mut min_y = first.logical_rect.min.y;
    let mut max_x = first.logical_rect.max.x;
    let mut max_y = first.logical_rect.max.y;
    for (index, output) in outputs.iter().enumerate().skip(1) {
        output.validate()?;
        if outputs[..index]
            .iter()
            .any(|existing| existing.stable_id == output.stable_id)
        {
            return Err(CoreError::DuplicateId);
        }
        min_x = min_x.min(output.logical_rect.min.x);
        min_y = min_y.min(output.logical_rect.min.y);
        max_x = max_x.max(output.logical_rect.max.x);
        max_y = max_y.max(output.logical_rect.max.y);
    }
    Rect::from_min_max(Point::new(min_x, min_y), Point::new(max_x, max_y))
}

fn clamp_axis(origin: f64, size: f64, output_min: f64, output_max: f64, reachable: f64) -> f64 {
    let output_size = output_max - output_min;
    let effective_reachable = reachable.min(size).min(output_size);
    let minimum_origin = output_min + effective_reachable - size;
    let maximum_origin = output_max - effective_reachable;
    origin.clamp(minimum_origin, maximum_origin)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ErrorCode;

    fn output(id: &str, x: f64, width: f64) -> OutputGeometry {
        OutputGeometry::new(id, Rect::from_xywh(x, 0.0, width, 500.0).unwrap()).unwrap()
    }

    fn constraints() -> PinConstraints {
        PinConstraints::from_config(&Config::default()).unwrap()
    }

    fn assert_close(left: f64, right: f64) {
        assert!((left - right).abs() < 1e-12, "{left} != {right}");
    }

    fn pin(origin_x: f64, origin_y: f64) -> Pin {
        Pin::new(
            &output("left", 0.0, 500.0),
            Point::new(origin_x, origin_y),
            Size::new(100.0, 80.0),
            100 * 80 * 4,
            constraints(),
        )
        .unwrap()
    }

    #[test]
    fn creation_uses_default_presentation_and_immutable_source_metrics() {
        let pin = pin(50.0, 60.0);
        assert!((pin.scale - 1.0).abs() < f64::EPSILON);
        assert!((pin.opacity - 1.0).abs() < f64::EPSILON);
        assert_eq!(pin.source_logical_size, Size::new(100.0, 80.0));
        assert_close(pin.presentation_rect().unwrap().width(), 100.0);
        assert_eq!(pin.source_memory_bytes, 32_000);
    }

    #[test]
    fn reference_view_size_preserves_center_zoom_and_original_metrics() {
        let outputs = [output("left", 0.0, 500.0)];
        let mut pin = pin(100.0, 100.0);
        pin.zoom_across_outputs(Point::new(150.0, 140.0), 1.0, &outputs, constraints())
            .unwrap();
        let center = pin.center().unwrap();
        pin.set_view_logical_size(Size::new(40.0, 100.0), &outputs, constraints())
            .unwrap();
        assert_eq!(pin.source_logical_size(), Size::new(100.0, 80.0));
        assert_eq!(pin.center().unwrap(), center);
        assert_close(pin.presentation_size().unwrap().width, 44.0);
        assert_close(pin.presentation_size().unwrap().height, 110.0);
        pin.reset_size_across_outputs(&outputs, constraints())
            .unwrap();
        assert_eq!(pin.presentation_size().unwrap(), Size::new(40.0, 100.0));
        let before = pin.presentation_rect().unwrap();
        assert!(
            pin.set_view_logical_size(Size::new(0.0, 100.0), &outputs, constraints())
                .is_err()
        );
        assert_eq!(pin.presentation_rect().unwrap(), before);
    }

    #[test]
    fn continuous_creation_preserves_a_cross_output_origin() {
        let left = output("left", 0.0, 500.0);
        let right = output("right", 500.0, 500.0);
        let outputs = [left, right];
        let pin = Pin::new_across_outputs(
            &outputs[1],
            &outputs,
            Point::new(450.0, 60.0),
            Size::new(100.0, 80.0),
            32_000,
            constraints(),
        )
        .unwrap();

        assert_eq!(pin.global_origin(), Point::new(450.0, 60.0));
        assert_eq!(pin.output_id(), "right");
    }

    #[test]
    fn multiplicative_zoom_keeps_pointer_source_position_stationary() {
        let mut pin = pin(100.0, 100.0);
        let pointer = Point::new(125.0, 120.0);
        let source_x = (pointer.x - pin.global_origin.x) / pin.scale;
        let source_y = (pointer.y - pin.global_origin.y) / pin.scale;
        let scale = pin
            .zoom_by_steps(pointer, 2.0, &output("left", 0.0, 500.0), constraints())
            .unwrap();
        assert!((scale - 1.21).abs() < 1e-12);
        assert!((pin.global_origin.x + source_x * scale - pointer.x).abs() < 1e-12);
        assert!((pin.global_origin.y + source_y * scale - pointer.y).abs() < 1e-12);
    }

    #[test]
    fn smooth_zoom_and_extreme_steps_clamp_to_configured_scale() {
        let mut pin = pin(100.0, 100.0);
        let output = output("left", 0.0, 500.0);
        let pointer = Point::new(120.0, 120.0);
        let half_step = pin
            .zoom_by_steps(pointer, 0.5, &output, constraints())
            .unwrap();
        assert!((half_step - 1.1_f64.sqrt()).abs() < 1e-12);
        assert_close(
            pin.zoom_by_steps(pointer, 100_000.0, &output, constraints())
                .unwrap(),
            constraints().maximum_scale,
        );
        let current_pointer = Point::new(pin.global_origin.x + 1.0, pin.global_origin.y + 1.0);
        assert_close(
            pin.zoom_by_steps(current_pointer, -100_000.0, &output, constraints())
                .unwrap(),
            constraints().minimum_scale,
        );
    }

    #[test]
    fn drag_clamp_keeps_twenty_four_logical_pixels_reachable() {
        let output = output("left", 0.0, 500.0);
        let mut pin = pin(200.0, 200.0);
        pin.drag_by(-10_000.0, -10_000.0, &output, constraints())
            .unwrap();
        assert_eq!(pin.global_origin, Point::new(-76.0, -56.0));
        pin.drag_by(10_000.0, 10_000.0, &output, constraints())
            .unwrap();
        assert_eq!(pin.global_origin, Point::new(476.0, 476.0));
    }

    #[test]
    fn pins_smaller_than_reachable_amount_remain_fully_on_screen() {
        let output = output("left", 0.0, 500.0);
        let mut pin = Pin::new(
            &output,
            Point::new(20.0, 20.0),
            Size::new(10.0, 8.0),
            320,
            constraints(),
        )
        .unwrap();
        pin.drag_by(-1_000.0, -1_000.0, &output, constraints())
            .unwrap();
        assert_eq!(pin.global_origin, Point::new(0.0, 0.0));
        pin.drag_by(1_000.0, 1_000.0, &output, constraints())
            .unwrap();
        assert_eq!(pin.global_origin, Point::new(490.0, 492.0));
    }

    #[test]
    fn center_crossing_selects_destination_then_migration_applies_atomically() {
        let left = output("left", 0.0, 500.0);
        let right = output("right", 500.0, 500.0);
        let mut pin = pin(470.0, 100.0);
        let decision = pin
            .migration_decision(&[left, right], constraints())
            .unwrap();
        let PinMigrationDecision::Migrate {
            from_output_id,
            to_output_id,
            target_origin,
            ..
        } = &decision
        else {
            panic!("center on the right output should migrate");
        };
        assert_eq!(from_output_id, "left");
        assert_eq!(to_output_id, "right");
        assert_eq!(*target_origin, Point::new(470.0, 100.0));
        assert!(pin.apply_migration(&decision).unwrap());
        assert_eq!(pin.output_id, "right");
        assert_eq!(pin.global_origin, Point::new(470.0, 100.0));
    }

    #[test]
    fn center_in_gap_does_not_guess_an_output() {
        let pin = pin(500.0, 100.0);
        let decision = pin
            .migration_decision(
                &[output("left", 0.0, 500.0), output("right", 700.0, 500.0)],
                constraints(),
            )
            .unwrap();
        assert!(matches!(
            decision,
            PinMigrationDecision::OutsideAllOutputs { .. }
        ));
    }

    #[test]
    fn continuous_desktop_drag_straddles_outputs_without_migration() {
        let outputs = [output("left", 0.0, 500.0), output("right", 500.0, 500.0)];
        let mut pin = pin(450.0, 100.0);

        pin.drag_across_outputs(25.0, 0.0, &outputs, constraints())
            .unwrap();

        assert_eq!(pin.output_id(), "left");
        assert_eq!(pin.global_origin(), Point::new(475.0, 100.0));
        let rect = pin.presentation_rect().unwrap();
        assert!(rect.min.x < outputs[0].logical_rect.max.x);
        assert!(rect.max.x > outputs[1].logical_rect.min.x);
    }

    #[test]
    fn continuous_desktop_retains_positions_over_output_gaps() {
        let outputs = [output("left", 0.0, 500.0), output("right", 700.0, 500.0)];
        let mut pin = pin(450.0, 100.0);

        pin.drag_across_outputs(100.0, 0.0, &outputs, constraints())
            .unwrap();

        assert_eq!(pin.global_origin(), Point::new(550.0, 100.0));
        assert_eq!(pin.center().unwrap(), Point::new(600.0, 140.0));
        assert_eq!(pin.output_id(), "left");
    }

    #[test]
    fn selecting_a_new_output_does_not_snap_a_small_pin_at_the_seam() {
        let left = output("left", 0.0, 200.0);
        let right = output("right", 200.0, 200.0);
        let outputs = [left.clone(), right];
        let mut pin = Pin::new_across_outputs(
            &left,
            &outputs,
            Point::new(190.0, 60.0),
            Size::new(20.0, 20.0),
            1_600,
            constraints(),
        )
        .unwrap();
        assert!(pin.select_output_for_position(&outputs).unwrap());
        assert_eq!(pin.output_id(), "right");
        assert_eq!(pin.global_origin(), Point::new(190.0, 60.0));
    }

    #[test]
    fn opacity_clamps_without_changing_source_or_scale() {
        let mut pin = pin(100.0, 100.0);
        let source = pin.source_logical_size;
        let bytes = pin.source_memory_bytes;
        assert_close(
            pin.set_opacity(-5.0, constraints()).unwrap(),
            constraints().minimum_opacity,
        );
        assert_close(pin.set_opacity(5.0, constraints()).unwrap(), 1.0);
        assert_eq!(pin.source_logical_size, source);
        assert_eq!(pin.source_memory_bytes, bytes);
        assert!((pin.scale - 1.0).abs() < f64::EPSILON);
    }

    #[test]
    fn store_mutates_only_the_addressed_pin() {
        let mut store = PinStore::from_config(&Config::default()).unwrap();
        let output = output("left", 0.0, 500.0);
        let first = store
            .create(
                &output,
                Point::new(10.0, 10.0),
                Size::new(100.0, 80.0),
                32_000,
            )
            .unwrap();
        let second = store
            .create(
                &output,
                Point::new(200.0, 200.0),
                Size::new(100.0, 80.0),
                32_000,
            )
            .unwrap();
        let second_before = store.get(second).unwrap().clone();
        store.drag(first, 50.0, 25.0, &output).unwrap();
        store.set_opacity(first, 0.5).unwrap();
        assert_eq!(store.get(second).unwrap(), &second_before);
        assert_ne!(
            store.get(first).unwrap().global_origin,
            Point::new(10.0, 10.0)
        );
    }

    #[test]
    fn store_enforces_count_and_total_source_memory_without_partial_insert() {
        let mut config = Config::default();
        config.pin.maximum_count = 1;
        config.limits.maximum_image_memory_mib = 1;
        let output = output("left", 0.0, 500.0);
        let mut store = PinStore::from_config(&config).unwrap();
        store
            .create(
                &output,
                Point::new(0.0, 0.0),
                Size::new(10.0, 10.0),
                512 * 1_024,
            )
            .unwrap();
        let count_error = store
            .create(&output, Point::new(20.0, 20.0), Size::new(10.0, 10.0), 1)
            .unwrap_err();
        assert_eq!(count_error.code(), ErrorCode::ResourceLimit);
        assert_eq!(store.len(), 1);

        config.pin.maximum_count = 2;
        let mut store = PinStore::from_config(&config).unwrap();
        store
            .create(
                &output,
                Point::new(0.0, 0.0),
                Size::new(10.0, 10.0),
                800 * 1_024,
            )
            .unwrap();
        let memory_error = store
            .create(
                &output,
                Point::new(20.0, 20.0),
                Size::new(10.0, 10.0),
                300 * 1_024,
            )
            .unwrap_err();
        assert_eq!(memory_error.code(), ErrorCode::ResourceLimit);
        assert_eq!(store.len(), 1);
        assert_eq!(store.source_memory_bytes(), 800 * 1_024);
    }

    #[test]
    fn removing_a_pin_releases_accounted_memory() {
        let mut store = PinStore::from_config(&Config::default()).unwrap();
        let id = store
            .create(
                &output("left", 0.0, 500.0),
                Point::new(0.0, 0.0),
                Size::new(10.0, 10.0),
                400,
            )
            .unwrap();
        assert_eq!(store.source_memory_bytes(), 400);
        store.remove(id).unwrap();
        assert_eq!(store.source_memory_bytes(), 0);
        assert_eq!(store.get(id).unwrap_err().code(), ErrorCode::MissingPin);
    }

    #[test]
    fn invalid_inputs_and_stale_decisions_fail_without_mutation() {
        let output = output("left", 0.0, 500.0);
        assert!(
            Pin::new(
                &output,
                Point::new(0.0, 0.0),
                Size::new(0.0, 10.0),
                1,
                constraints(),
            )
            .is_err()
        );
        let mut first = pin(10.0, 10.0);
        let second = pin(20.0, 20.0);
        let original = first.clone();
        let wrong = PinMigrationDecision::Remain { pin_id: second.id };
        assert_eq!(
            first.apply_migration(&wrong).unwrap_err().code(),
            ErrorCode::InvalidCommand
        );
        assert_eq!(first, original);
        assert!(
            first
                .zoom_by_steps(Point::new(1_000.0, 1_000.0), 1.0, &output, constraints(),)
                .is_err()
        );
        assert_eq!(first, original);
    }
}
