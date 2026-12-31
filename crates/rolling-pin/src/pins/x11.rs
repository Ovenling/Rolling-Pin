//! X11 uses a single virtual coordinate plane. Keep one clipped window per
//! pin, reusing the same model, painter, menu, hit regions and memory budget
//! as the layer-shell host. Movement alone doesn't re-upload the image.
use super::{
    BTN_LEFT, BTN_RIGHT, ModelEffect, ModelPointerEvent, PIN_DRAG_PNG_MIME_TYPE,
    PIN_DRAG_URI_MIME_TYPE, PaintCancellation, PaintOutcome, PinDragFile, PinEventSender, PinModel,
    PinSliceGeometry, PinStartupFailure, PinSurfaceCommand, PinSurfaceEvent, PresentationLimits,
    checked_rounded_i32, duration_to_timespec, menu_surface_geometry, paint_pin_slice_view,
    pin_slice_geometry_for,
};
use ovenling_crossplatform::clipboard::ClipboardFailure;
use ovenling_x11::{
    Desktop, Keyboard, Rect as XRect, Surface,
    dnd::{DragEvent, Source},
    x11rb::{
        CURRENT_TIME, NONE,
        connection::Connection as _,
        protocol::{
            Event,
            xproto::{
                ConnectionExt as _, EventMask, GrabMode, GrabStatus, InputFocus, KeyButMask,
                Rectangle, Window,
            },
        },
        wrapper::ConnectionExt as _,
    },
};
use rolling_pin_core::Rect;
use rolling_pin_core::{
    Config, CoreError, ImageMemoryBudget, ImageMemoryReservation, OutputGeometry, Pin, PinId,
    Point,
    restore::{self, Handle},
};
use rolling_pin_menu::Painter;
use rustix::{
    event::{PollFd, PollFlags, poll},
    io::Errno,
};
use std::{
    collections::HashMap,
    fs::File,
    io::Read,
    os::unix::net::UnixStream,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc::{Receiver, SyncSender, TryRecvError},
    },
    time::Duration,
};

trait Reason<T> {
    fn reason(self) -> Result<T, String>;
}
impl<T, E: std::fmt::Display> Reason<T> for Result<T, E> {
    fn reason(self) -> Result<T, String> {
        self.map_err(|e| e.to_string())
    }
}
struct View {
    // WSI must be destroyed before its X window.
    swapchain: super::gpu::Swapchain,
    win: Surface,
    geometry: PinSliceGeometry,
}
struct Drag {
    source: Source,
    _file: Arc<PinDragFile>,
    _reservation: ImageMemoryReservation,
}
struct Runtime<'a> {
    d: Desktop,
    keys: Keyboard,
    events: &'a PinEventSender,
    stop: &'a AtomicBool,
    invalidations: &'a AtomicUsize,
    budget: &'a ImageMemoryBudget,
    limits: PresentationLimits,
    model: PinModel,
    outputs: Vec<OutputGeometry>,
    screen: OutputGeometry,
    scale: u32,
    views: HashMap<PinId, View>,
    menu: Option<(PinId, Surface)>,
    painter: Option<Painter>,
    theme: ovenling_ui::Appearance,
    theme_context: egui::Context,
    drag: Option<Drag>,
}

#[allow(clippy::too_many_arguments)]
pub(super) fn run(
    config: &Config,
    commands: &Receiver<PinSurfaceCommand>,
    events: &PinEventSender,
    ready: &SyncSender<Result<(), PinStartupFailure>>,
    wake: &UnixStream,
    stop: &AtomicBool,
    invalidations: &AtomicUsize,
    budget: &ImageMemoryBudget,
) -> Result<(), String> {
    let initialized = (|| {
        let d = Desktop::connect().reason()?;
        let keys = Keyboard::load(&d).reason()?;
        let _ = d.watch_monitors();
        let scale = u32::try_from(checked_rounded_i32(d.scale(), "X11 scale")?.max(1)).reason()?;
        let (outputs, screen) = outputs(&d, scale)?;
        let model = PinModel::new(config).reason()?;
        Ok::<_, String>(Runtime {
            d,
            keys,
            events,
            stop,
            invalidations,
            budget,
            limits: PresentationLimits::from_config(config),
            model,
            outputs,
            screen,
            scale,
            views: HashMap::new(),
            menu: None,
            painter: None,
            theme: ovenling_ui::Appearance::default(),
            theme_context: egui::Context::default(),
            drag: None,
        })
    })();
    let mut runtime = match initialized {
        Ok(r) => r,
        Err(e) => {
            let _ = ready.send(Err(PinStartupFailure::Failed(e.clone())));
            return Err(e);
        }
    };
    ready.send(Ok(())).reason()?;
    let result = runtime.drive(commands, wake);
    if let Err(reason) = &result {
        let _ = events.try_send(PinSurfaceEvent::Disconnected {
            reason: reason.clone(),
        });
    }
    drop(runtime);
    let _ = events.try_send(PinSurfaceEvent::Stopped);
    result
}

fn outputs(d: &Desktop, scale: u32) -> Result<(Vec<OutputGeometry>, OutputGeometry), String> {
    let geometry = |name: String, r: XRect| {
        let scale = f64::from(scale);
        let bounds = Rect::from_xywh(
            f64::from(r.x) / scale,
            f64::from(r.y) / scale,
            f64::from(r.width) / scale,
            f64::from(r.height) / scale,
        )
        .reason()?;
        OutputGeometry::new(name, bounds).reason()
    };
    let mut monitors = d.monitors().reason()?;
    monitors.sort_by_key(|m| !m.primary);
    let outputs = monitors
        .into_iter()
        .map(|m| geometry(m.name, m.rect))
        .collect::<Result<_, _>>()?;
    Ok((outputs, geometry("X11".to_owned(), d.bounds().reason()?)?))
}
impl Runtime<'_> {
    fn drive(
        &mut self,
        commands: &Receiver<PinSurfaceCommand>,
        mut wake: &UnixStream,
    ) -> Result<(), String> {
        while !self.stop.load(Ordering::Acquire) {
            for _ in 0..64 {
                match commands.try_recv() {
                    Ok(PinSurfaceCommand::Shutdown) | Err(TryRecvError::Disconnected) => {
                        return Ok(());
                    }
                    Err(TryRecvError::Empty) => break,
                    Ok(command) => self.command(command)?,
                }
            }
            let mut count = 0;
            while count < 128 {
                let Some(event) = self.d.poll_for_event().reason()? else {
                    break;
                };
                count += 1;
                self.event(&event)?;
            }
            if let Some(drag) = self.drag.as_mut() {
                match drag.source.tick() {
                    Ok(DragEvent::Finished(_)) => self.drag = None,
                    Err(err) => {
                        self.drag = None;
                        self.fail(None, "drag", err.to_string())?;
                    }
                    _ => {}
                }
            }
            self.d.flush().reason()?;
            if count >= 128 {
                continue;
            }
            let timeout = self
                .drag
                .as_ref()
                .map(|_| duration_to_timespec(Duration::from_millis(12)));
            let mut fds = [
                PollFd::new(&self.d, PollFlags::IN),
                PollFd::new(wake, PollFlags::IN),
            ];
            match poll(&mut fds, timeout.as_ref()) {
                Ok(_) => {}
                Err(Errno::INTR) => continue,
                Err(error) => return Err(error.to_string()),
            }
            if fds[1].revents().contains(PollFlags::IN) {
                let mut bytes = [0; 128];
                while wake.read(&mut bytes).is_ok_and(|n| n > 0) {}
            }
        }
        Ok(())
    }
    fn emit(&self, e: PinSurfaceEvent) -> Result<(), String> {
        self.events.try_send(e).reason()
    }
    fn fail(
        &self,
        pin_id: Option<PinId>,
        operation: &'static str,
        reason: String,
    ) -> Result<(), String> {
        self.emit(PinSurfaceEvent::CommandFailed {
            pin_id,
            operation,
            reason,
        })
    }
    fn command(&mut self, command: PinSurfaceCommand) -> Result<(), String> {
        if matches!(
            command,
            PinSurfaceCommand::HideAll | PinSurfaceCommand::Remove { .. }
        ) {
            let _ = self
                .invalidations
                .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| n.checked_sub(1));
        }
        match command {
            PinSurfaceCommand::Outputs { reply } => {
                let _ = reply.send(self.outputs.clone());
            }
            PinSurfaceCommand::Add {
                pin,
                source,
                source_memory,
            } => {
                let pin_id = pin.id();
                if !self.outputs.iter().any(|m| m.stable_id == pin.output_id()) {
                    return self.fail(
                        Some(pin_id),
                        "add",
                        "Selected X11 monitor is unavailable".into(),
                    );
                }
                if let Err(e) = self.model.add_budgeted(pin, source, source_memory) {
                    return self.fail(Some(pin_id), "add", e.to_string());
                }
                if let Err(reason) = self
                    .refresh(pin_id, true)
                    .and_then(|()| self.d.sync().reason())
                {
                    let _ = self.model.remove(pin_id);
                    self.views.remove(&pin_id);
                    return self.fail(Some(pin_id), "add", reason);
                }
                self.emit(PinSurfaceEvent::Added { pin_id })?;
            }
            PinSurfaceCommand::Remove { pin_id } => {
                if let Err(e) = self.model.remove(pin_id) {
                    return self.fail(Some(pin_id), "remove", e.to_string());
                }
                self.views.remove(&pin_id);
                self.update_menu()?;
                self.d.sync().reason()?;
                self.emit(PinSurfaceEvent::Removed { pin_id })?;
            }
            PinSurfaceCommand::ShowAll | PinSurfaceCommand::HideAll => {
                let hidden = matches!(command, PinSurfaceCommand::HideAll);
                self.model.set_hidden(hidden);
                self.close_menu();
                if hidden {
                    self.drag = None;
                    self.views.clear();
                } else {
                    self.refresh_all()?;
                }
                // This round-trip is the capture-hold barrier. Never acknowledge
                // visibility before the server has unmapped every pin.
                self.d.sync().reason()?;
                self.emit(PinSurfaceEvent::VisibilityChanged { hidden })?;
            }
            PinSurfaceCommand::ClaimCoreClipboard { request, .. } => {
                request.reject(ClipboardFailure::InvalidCoreClaim);
            }
            PinSurfaceCommand::UpdateConfig { config } => {
                let result = (|| {
                    config.validate().reason()?;
                    let replacement = self.model.replacement_store(&config).reason()?;
                    let limits = PresentationLimits::from_config(&config);
                    for pin in replacement.pins() {
                        pin_slice_geometry_for(pin, &self.screen, self.scale, limits)?;
                    }
                    self.budget
                        .try_set_limit(limits.maximum_buffer_bytes)
                        .reason()?;
                    self.limits = limits;
                    self.model.store = replacement;
                    Ok::<_, String>(())
                })();
                if let Err(reason) = result {
                    return self.fail(None, "update config", reason);
                }
                self.emit(PinSurfaceEvent::ConfigurationUpdated)?;
            }
            PinSurfaceCommand::RestoreInteraction { reply } => {
                let (n, effects) = self.model.restore_interaction();
                let result = self.apply(effects).and_then(|()| self.d.sync().reason());
                let _ = reply.send(result.clone().map(|()| n));
                result?;
            }
            PinSurfaceCommand::Shutdown => {}
        }
        Ok(())
    }

    fn refresh_all(&mut self) -> Result<(), String> {
        for id in self
            .model
            .store
            .pins()
            .iter()
            .map(Pin::id)
            .collect::<Vec<_>>()
        {
            self.refresh(id, true)?;
        }
        Ok(())
    }
    fn refresh(&mut self, id: PinId, redraw: bool) -> Result<(), String> {
        if self.model.hidden {
            return Ok(());
        }
        let pin = self.model.store.get(id).reason()?;
        let Some(g) = pin_slice_geometry_for(pin, &self.screen, self.scale, self.limits)? else {
            self.views.remove(&id);
            return Ok(());
        };
        let surface = g.surface;
        let scale = i32::try_from(self.scale).reason()?;
        let rect = XRect {
            x: surface.margin_left * scale,
            y: surface.margin_top * scale,
            width: surface.buffer_width,
            height: surface.buffer_height,
        };
        let payload = self.model.payload(id).reason()?;
        let handle = if payload.clickthrough {
            Handle::for_pin(pin, self.outputs.iter(), restore::EDGE).reason()?
        } else {
            None
        };
        let repaint = redraw
            || self.views.get(&id).is_none_or(|v| {
                let old = v.geometry;
                old.surface.buffer_width != rect.width
                    || old.surface.buffer_height != rect.height
                    || (old.pin_offset_x - g.pin_offset_x).abs() > 0.01
                    || (old.pin_offset_y - g.pin_offset_y).abs() > 0.01
            });
        let moving = self.model.drag.is_some_and(|drag| drag.pin_id == id);
        let areas = if !moving || repaint {
            let mut local = g;
            local.surface.margin_left = 0;
            local.surface.margin_top = 0;
            let regions = self.model.input_rectangles_for(id, local, handle)?;
            Some(
                regions
                    .into_iter()
                    .map(|r| {
                        Ok::<_, String>(Rectangle {
                            x: i16::try_from(r.x * scale).reason()?,
                            y: i16::try_from(r.y * scale).reason()?,
                            width: u16::try_from(r.width * scale).reason()?,
                            height: u16::try_from(r.height * scale).reason()?,
                        })
                    })
                    .collect::<Result<Vec<_>, _>>()?,
            )
        } else {
            None
        };
        let new = !self.views.contains_key(&id);
        if new {
            let win = Surface::new(&self.d, rect, "ing.ovenl.rolling_pin", "Rolling Pin", true)
                .reason()?;
            self.views.insert(
                id,
                View {
                    swapchain: super::gpu::Swapchain::default(),
                    win,
                    geometry: g,
                },
            );
        }
        let view = self.views.get_mut(&id).ok_or("Pin is no longer mapped")?;
        let resized =
            new || view.win.rect().width != rect.width || view.win.rect().height != rect.height;
        view.win.configure(rect).reason()?;
        if resized && view.win.composited() {
            // WSI uses another XCB connection. Finish window creation and
            // resizing on the event connection before querying its surface.
            self.d.sync().reason()?;
        }
        view.geometry = g;
        view.win.input(areas.as_deref()).reason()?;
        if repaint {
            let cancellation = PaintCancellation::new(self.stop, self.invalidations);
            let frame = super::gpu::Frame {
                renderer: &self.model.renderer,
                upload: &payload.upload,
                budget: self.budget,
            };
            let paint = super::PinPaintState {
                opacity: pin.opacity(),
                view: payload.view,
                crop: payload.crop,
                handle,
            };
            let mut mapped = Ok(());
            let direct = view.swapchain.present(
                super::gpu::Window::X11(&view.win),
                frame,
                &payload.source,
                paint,
                g,
                &cancellation,
                || {
                    if new {
                        // Mapping clears the window. Make it visible to WSI's
                        // separate XCB connection before the first Present.
                        mapped = view
                            .win
                            .show()
                            .reason()
                            .and_then(|()| self.d.sync().reason());
                    }
                },
            );
            mapped?;
            if !direct {
                view.swapchain.release();
                let mut pixels = vec![];

                let length = g.surface.buffer_len()?;
                let _reservation = self
                    .budget
                    .try_reserve(u64::try_from(length).reason()?)
                    .reason()?;
                pixels.try_reserve_exact(length).reason()?;
                pixels.resize(length, 0);

                let result = paint_pin_slice_view(
                    &mut pixels,
                    rect.width,
                    rect.height,
                    &payload.source,
                    pin.opacity(),
                    payload.view,
                    payload.crop,
                    handle,
                    g,
                    &cancellation,
                    Some(frame),
                )
                .reason()?;
                if matches!(result, PaintOutcome::Cancelled) {
                    // A queued removal or hide invalidates this draw. Its own
                    // command will synchronize visibility with the server.
                    if !new || self.stop.load(Ordering::Acquire) {
                        return Ok(());
                    }
                    return Err("Pin was removed before presentation".to_owned());
                }

                view.win.present(&pixels).reason()?;
                if new {
                    view.win.show().reason()?;
                }
            }
        }
        Ok(())
    }

    fn close_menu(&mut self) {
        if self.menu.take().is_some() {
            let _ = self.d.ungrab_pointer(CURRENT_TIME);
            let _ = self.d.ungrab_keyboard(CURRENT_TIME);
            let _ = self.d.flush();
        }
    }
    fn update_menu(&mut self) -> Result<(), String> {
        let Some((id, menu)) = self
            .model
            .payloads
            .iter()
            .find_map(|(&id, p)| p.context_menu.map(|m| (id, m)))
        else {
            self.close_menu();
            return Ok(());
        };
        let pin = self.model.store.get(id).reason()?;
        let origin = pin.global_origin();
        let at = Point::new(origin.x + menu.left, origin.y + menu.top);
        let output = self
            .outputs
            .iter()
            .find(|o| o.logical_rect.contains(at))
            .unwrap_or(&self.screen);
        let g = menu_surface_geometry(pin, menu, output, self.scale)?;
        let scale = f64::from(self.scale);
        let x = output.logical_rect.min.x + f64::from(g.margin_left);
        let y = output.logical_rect.min.y + f64::from(g.margin_top);
        let rect = XRect {
            x: checked_rounded_i32(x * scale, "menu x")?,
            y: checked_rounded_i32(y * scale, "menu y")?,
            width: g.buffer_width,
            height: g.buffer_height,
        };
        if let Some(m) = self.model.payload_mut(id).reason()?.context_menu.as_mut() {
            m.left = x - origin.x;
            m.top = y - origin.y;
        }
        if self.menu.as_ref().is_some_and(|(owner, _)| *owner != id) {
            self.close_menu();
        }
        let new = self.menu.is_none();
        if new {
            let win = Surface::new(
                &self.d,
                rect,
                "ing.ovenl.rolling_pin",
                "Rolling Pin menu",
                true,
            )
            .reason()?;
            self.menu = Some((id, win));
        }
        let (_, view) = self.menu.as_mut().ok_or("Pin menu disappeared")?;
        view.configure(rect).reason()?;
        let len = g.buffer_len()?;
        let _reservation = self
            .budget
            .try_reserve(u64::try_from(len).reason()?)
            .reason()?;
        let mut pixels = vec![0; len];
        self.painter
            .get_or_insert_with(Painter::default)
            .paint(
                &mut pixels,
                [rect.width, rect.height],
                menu.page.rows(),
                menu.hovered_control,
                self.theme.dark(&self.theme_context),
                false,
            )
            .reason()?;
        view.present(&pixels).reason()?;
        if new {
            view.show().reason()?;
            let status = self
                .d
                .grab_pointer(
                    false,
                    view.id,
                    EventMask::BUTTON_PRESS | EventMask::BUTTON_RELEASE | EventMask::POINTER_MOTION,
                    GrabMode::ASYNC,
                    GrabMode::ASYNC,
                    NONE,
                    NONE,
                    CURRENT_TIME,
                )
                .reason()?
                .reply()
                .reason()?
                .status;
            if status != GrabStatus::SUCCESS {
                self.close_menu();
                self.model.payload_mut(id).reason()?.context_menu = None;
                return Err("Another X11 client owns the pointer".into());
            }
            let _ = self
                .d
                .grab_keyboard(
                    false,
                    view.id,
                    CURRENT_TIME,
                    GrabMode::ASYNC,
                    GrabMode::ASYNC,
                )
                .reason()?
                .reply();
        }
        Ok(())
    }
    fn apply(&mut self, effects: Vec<ModelEffect>) -> Result<(), String> {
        let mut redraw = HashMap::<PinId, bool>::new();
        for effect in effects {
            match effect {
                ModelEffect::Reposition(id) | ModelEffect::RefreshInputRegion(id) => {
                    redraw.entry(id).or_insert(false);
                }
                ModelEffect::Redraw(id) => {
                    redraw.insert(id, true);
                }
                ModelEffect::Unavailable(id) => {
                    self.views.remove(&id);
                }
                ModelEffect::CloseRequested(pin_id) => {
                    self.views.remove(&pin_id);
                    self.emit(PinSurfaceEvent::CloseRequested { pin_id })?;
                }
                ModelEffect::CopyRequested {
                    pin_id,
                    source,
                    source_memory,
                } => self.emit(PinSurfaceEvent::CopyRequested {
                    pin_id,
                    source,
                    source_memory,
                    core_copy_request_id: None,
                })?,
                ModelEffect::SaveRequested {
                    pin_id,
                    source,
                    source_memory,
                } => self.emit(PinSurfaceEvent::SaveRequested {
                    pin_id,
                    source,
                    source_memory,
                })?,
            }
        }
        for (pin_id, paint) in redraw {
            if !self.model.payloads.contains_key(&pin_id) {
                continue;
            }
            // Hovering the standalone menu only changes the menu buffer.
            if self.model.payload(pin_id).reason()?.context_menu.is_none() {
                self.refresh(pin_id, paint)?;
                if paint {
                    let pin = self.model.store.get(pin_id).reason()?;
                    self.emit(PinSurfaceEvent::PresentationChanged {
                        pin_id,
                        scale: pin.scale(),
                        opacity: pin.opacity(),
                    })?;
                }
            }
        }
        self.update_menu()
    }
    fn file_drag(&mut self, id: PinId) -> Result<(), String> {
        let file = self
            .model
            .ensure_pin_drag_file(id, self.budget, self.stop)?;
        let reservation = self.budget.try_reserve(file.encoded_bytes).reason()?;
        let mut bytes: Arc<[u8]> = vec![0; usize::try_from(file.encoded_bytes).reason()?].into();
        let target = Arc::get_mut(&mut bytes).ok_or("Shared drag buffer before publication")?;
        File::open(&file.path)
            .and_then(|mut input| input.read_exact(target))
            .reason()?;
        let source = Source::start(vec![
            (PIN_DRAG_URI_MIME_TYPE.into(), Arc::from(&*file.uri_list)),
            (PIN_DRAG_PNG_MIME_TYPE.into(), bytes),
            (
                "application/x-rolling-pin-drag".into(),
                Arc::from(&b"1"[..]),
            ),
        ])
        .reason()?;
        self.drag = Some(Drag {
            source,
            _file: file,
            _reservation: reservation,
        });
        Ok(())
    }
    fn id_for(&self, w: Window) -> Option<PinId> {
        self.menu
            .as_ref()
            .filter(|(_, win)| win.id == w)
            .map(|(id, _)| *id)
            .or_else(|| {
                self.views
                    .iter()
                    .find(|(_, view)| view.win.id == w)
                    .map(|(id, _)| *id)
            })
    }
    fn event(&mut self, event_ref: &Event) -> Result<(), String> {
        use ModelPointerEvent as Pointer;
        if let Event::Expose(expose) = event_ref
            && expose.count == 0
            && let Some(id) = self.id_for(expose.window)
            && self
                .views
                .get(&id)
                .is_some_and(|view| view.win.id == expose.window && view.swapchain.active())
        {
            return self.refresh(id, true);
        }
        let (window, rx, ry) = match event_ref {
            Event::MappingNotify(_) => {
                self.keys = Keyboard::load(&self.d).reason()?;
                return Ok(());
            }
            Event::RandrScreenChangeNotify(_) | Event::RandrNotify(_) => {
                let (monitors, screen) = outputs(&self.d, self.scale)?;
                if monitors != self.outputs || screen != self.screen {
                    self.outputs = monitors;
                    self.screen = screen;
                    self.model.reconcile_outputs(&self.outputs).reason()?;
                    self.close_menu();
                    self.refresh_all()?;
                }
                return Ok(());
            }
            Event::KeyPress(key) => {
                if let Some(id) = self.id_for(key.event) {
                    let symbol = self.keys.symbol(key.detail, key.state);
                    let ctrl = key.state.contains(KeyButMask::CONTROL);
                    let shift = key.state.contains(KeyButMask::SHIFT);
                    self.interact(id, |model, outputs| {
                        model.key_event(id, symbol, ctrl, shift, outputs)
                    })?;
                }
                return Ok(());
            }
            Event::ButtonPress(b) | Event::ButtonRelease(b) => (b.event, b.root_x, b.root_y),
            Event::MotionNotify(m) => (m.event, m.root_x, m.root_y),
            Event::EnterNotify(m) | Event::LeaveNotify(m) => (m.event, m.root_x, m.root_y),
            _ => return Ok(()),
        };
        let Some(id) = self.id_for(window) else {
            return Ok(());
        };
        let pin = self.model.store.get(id).reason()?;
        let x = f64::from(rx) / f64::from(self.scale) - pin.global_origin().x;
        let y = f64::from(ry) / f64::from(self.scale) - pin.global_origin().y;
        let in_menu = self.menu.as_ref().is_some_and(|(_, v)| v.id == window);
        let event = match event_ref {
            Event::ButtonPress(b) => {
                if !in_menu {
                    if let Some(view) = self.views.get(&id) {
                        view.win.raise().reason()?;
                    }
                    if !self.model.payload(id).reason()?.clickthrough {
                        self.d
                            .set_input_focus(InputFocus::POINTER_ROOT, window, b.time)
                            .reason()?;
                    }
                } else if !self
                    .model
                    .payload(id)
                    .reason()?
                    .context_menu
                    .is_some_and(|m| m.contains(x, y))
                {
                    self.model.payload_mut(id).reason()?.context_menu = None;
                    self.close_menu();
                    return Ok(());
                }
                let ctrl = b.state.contains(KeyButMask::CONTROL);
                let payload = self.model.payload(id).reason()?;
                if b.detail == 1
                    && ctrl
                    && !in_menu
                    && !payload.clickthrough
                    && payload.crop.is_none()
                {
                    if let Err(err) = self.file_drag(id) {
                        self.fail(Some(id), "drag", err)?;
                    }
                    return Ok(());
                }
                match b.detail {
                    1 => Pointer::Press {
                        x,
                        y,
                        button: BTN_LEFT,
                    },
                    3 if !in_menu => Pointer::Press {
                        x,
                        y,
                        button: BTN_RIGHT,
                    },
                    4 | 5 if !in_menu => Pointer::Wheel {
                        x,
                        y,
                        steps: if b.detail == 4 { 1.0 } else { -1.0 },
                        control: ctrl,
                    },
                    _ => return Ok(()),
                }
            }
            Event::ButtonRelease(b) if b.detail == 1 && self.drag.is_none() => Pointer::Release {
                x,
                y,
                button: BTN_LEFT,
            },
            Event::MotionNotify(_) if self.drag.is_none() => Pointer::Motion { x, y },
            Event::EnterNotify(_) => Pointer::Enter { x, y },
            // The X11 button grab remains valid outside the window during a move.
            Event::LeaveNotify(_)
                if self.model.drag.is_none()
                    && self.model.pressed_control.is_none()
                    && self.model.payload(id).reason()?.crop.is_none() =>
            {
                Pointer::Leave
            }
            _ => return Ok(()),
        };
        self.interact(id, |model, outputs| model.pointer_event(id, event, outputs))
    }
    fn interact(
        &mut self,
        id: PinId,
        action: impl FnOnce(&mut PinModel, &[OutputGeometry]) -> Result<Vec<ModelEffect>, CoreError>,
    ) -> Result<(), String> {
        let previous = self.model.store.get(id).reason()?.clone();
        let payload = self.model.payload(id).reason()?.clone();
        match action(&mut self.model, &self.outputs)
            .reason()
            .and_then(|effects| {
                if effects.is_empty() {
                    Ok(())
                } else {
                    self.apply(effects)
                }
            }) {
            Ok(()) => Ok(()),
            Err(reason) => {
                self.close_menu();
                if let Ok(pin) = self.model.store.get_mut(id) {
                    *pin = previous;
                    self.model.payloads.insert(id, payload);
                    self.model.cancel_pointer_interaction();
                    let _ = self.refresh(id, true);
                }
                self.fail(Some(id), "pin interaction", reason)
            }
        }
    }
}
