//! A separate settings window keeps the pin window server and its input
//! regions untouched. Software presentation also works without an OpenGL driver.
use rolling_pin_menu::software_painter;

use egui::{ViewportId, ViewportInfo};
use ovenling_shortcut_editor::{Edit, Recorder};
use rolling_pin::config::{ConfigLoader, ShortcutDraft};
use rolling_pin::protocol::Request;
use rolling_pin_core::config::SHORTCUTS;
use std::{num::NonZeroU32, sync::Arc, time::Instant};
use winit::{
    application::ApplicationHandler,
    event::WindowEvent,
    event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy},
    keyboard::ModifiersState,
    window::{Window, WindowId},
};

type Result<T> = std::result::Result<T, String>;

fn brand_icon(ctx: &egui::Context) -> egui::TextureHandle {
    let bytes = include_bytes!("../../../../../assets/icons/512x512/ing.ovenl.rolling_pin.png");
    let mut reader = png::Decoder::new(std::io::Cursor::new(bytes))
        .read_info()
        .expect("bundled Rolling Pin icon");
    let mut pixels = vec![0; 512 * 512 * 4];
    let frame = reader
        .next_frame(&mut pixels)
        .expect("bundled Rolling Pin icon pixels");
    assert_eq!(frame.color_type, png::ColorType::Rgba);
    ctx.load_texture(
        "rolling-pin-brand",
        egui::ColorImage::from_rgba_unmultiplied([512, 512], &pixels),
        egui::TextureOptions::LINEAR,
    )
}

fn register_icons(fonts: &mut egui::FontDefinitions) {
    fonts.font_data.insert(
        "Lucide".into(),
        Arc::new(egui::FontData::from_static(include_bytes!(
            "../../../../../assets/fonts/lucide/actions.ttf"
        ))),
    );
    fonts.families.insert(
        egui::FontFamily::Name("Lucide".into()),
        vec!["Lucide".into()],
    );
}

fn pin_controls(
    ui: &mut egui::Ui,
    enabled: bool,
    mut draft: Option<&mut ShortcutDraft>,
    recorder: &mut Recorder,
) -> (Option<Request>, bool) {
    let mut command = None;
    let mut edited = false;
    let effective = draft.as_deref().map(ShortcutDraft::effective);
    let width = ui.available_width();
    ui.set_min_width(width);
    for (index, action) in SHORTCUTS.iter().enumerate() {
        if index > 0 {
            ui.separator();
        }
        let (glyph, request) = match action.name {
            "pin_clipboard" => ("\u{e085}", Request::PinClipboard {}),
            "toggle_visibility" => ("\u{e0ba}", Request::ToggleVisibility {}),
            "restore_interaction" => ("\u{e1d7}", Request::Interactive {}),
            _ => continue,
        };
        let side = ovenling_ui::CONTROL_HEIGHT;
        let gap = ui.spacing().item_spacing.x;
        let extra = if draft.is_some() {
            ovenling_ui::RESET_SIZE + gap
        } else {
            0.
        };
        let content_width = (width - side - gap - extra).max(1.);
        let start = ui.cursor().min;
        let row = ui
            .allocate_ui_with_layout(
                egui::vec2(content_width, side),
                egui::Layout::top_down(egui::Align::Min),
                |ui| {
                    ui.set_width(content_width);
                    if let (Some(draft), Some(effective)) =
                        (draft.as_deref_mut(), effective.as_ref())
                    {
                        if let Some(edit) =
                            recorder.row(ui, *action, &action.keys(effective), |key| {
                                draft.check_recording(key)
                            })
                        {
                            match edit {
                                Edit::Set(keys) => {
                                    draft.overrides.insert(action.name.to_owned(), keys);
                                }
                                Edit::Restore => {
                                    draft.overrides.remove(action.name);
                                }
                            }
                            edited = true;
                        }
                    } else {
                        ui.allocate_ui_with_layout(
                            egui::vec2(content_width, side),
                            egui::Layout::left_to_right(egui::Align::Center),
                            |ui| ui.label(action.label),
                        );
                    }
                },
            )
            .response
            .rect;
        if let Some(draft) = draft.as_deref_mut() {
            if draft.changed(action.name) {
                ovenling_ui::dirty_dot(ui, row.left_center() - egui::vec2(9., 0.));
            }
            let area = egui::Rect::from_center_size(
                egui::pos2(
                    start.x + content_width + gap + ovenling_ui::RESET_SIZE / 2.,
                    row.center().y,
                ),
                egui::Vec2::splat(ovenling_ui::RESET_SIZE),
            );
            let keys = action.keys(draft.inherited());
            let default = if keys.is_empty() {
                "Unbound".to_owned()
            } else {
                keys.iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            let response = ui
                .scope_builder(egui::UiBuilder::new().max_rect(area), |ui| {
                    ovenling_ui::reset(ui, draft.overrides.contains_key(action.name), &default)
                })
                .inner
                .accessible_name(format!("Reset {}", action.label));
            if response.clicked() {
                draft.overrides.remove(action.name);
                edited = true;
            }
        }
        let center = egui::pos2(start.x + width - side / 2., row.center().y);
        let bounds = egui::Rect::from_center_size(center, egui::Vec2::splat(side));
        let icon = egui::RichText::new(glyph).font(egui::FontId::new(
            ovenling_ui::TOOL_ICON_SIZE,
            egui::FontFamily::Name("Lucide".into()),
        ));
        let response = ui
            .scope_builder(egui::UiBuilder::new().max_rect(bounds), |ui| {
                ui.spacing_mut().button_padding = egui::Vec2::ZERO;
                ui.add_enabled(
                    enabled,
                    egui::Button::new(icon).frame(false).min_size(bounds.size()),
                )
            })
            .inner;
        response.widget_info(|| {
            egui::WidgetInfo::labeled(egui::Role::Button, response.enabled(), action.label)
        });
        ovenling_ui::focus_ring(ui, &response);
        if response.on_hover_text(action.label).clicked() {
            command = Some(request);
        }
    }
    (command, edited)
}

#[derive(Default)]
struct Form {
    about: bool,
    scroll: f32,
    history: ovenling_ui::History<ovenling_hotkeys::settings::Overrides>,

    confirm_close: Option<bool>,
    close_after_save: bool,
    exit: bool,
    brand: Option<egui::TextureHandle>,
    draft: Option<ShortcutDraft>,
    pending: Option<std::sync::mpsc::Receiver<Result<()>>>,
    recorder: Recorder,
    error: Option<String>,
    applying: Option<std::sync::mpsc::Receiver<(ShortcutDraft, Result<()>)>>,
}

impl Form {
    fn request_close(&mut self) {
        if self.applying.is_some() {
            return;
        }
        self.recorder.close();
        if self.draft.as_ref().is_some_and(ShortcutDraft::dirty) {
            self.confirm_close = Some(true);
        } else {
            self.exit = true;
        }
    }

    fn prompt(&mut self, ctx: &egui::Context) {
        let Some(focus_keep) = &mut self.confirm_close else {
            return;
        };
        let validation = self
            .draft
            .as_ref()
            .and_then(|d| ovenling_hotkeys::settings::check(SHORTCUTS, &d.effective()).err());
        let modal = egui::Modal::new(egui::Id::unique("unsaved")).show(ctx, |ui| {
            ovenling_ui::unsaved(ui, validation.as_deref(), false, std::mem::take(focus_keep))
                .choice
        });
        if modal.should_close() || modal.inner.is_some() {
            self.confirm_close = None;
        }
        match modal.inner {
            Some(ovenling_ui::Decision::Apply) => {
                if let Some(draft) = self.draft.clone() {
                    self.close_after_save = true;
                    self.apply(ctx, draft);
                }
            }
            Some(ovenling_ui::Decision::Discard) => self.exit = true,
            _ => {}
        }
    }

    fn show(&mut self, ui: &mut egui::Ui, #[cfg(not(windows))] server_frame: bool) {
        if let Some(rx) = &self.applying {
            match rx.try_recv() {
                Ok((draft, result)) => {
                    if result.is_ok() {
                        self.history = ovenling_ui::History::default();
                        self.exit = self.close_after_save;
                        if !self.exit {
                            ovenling_ui::toast(
                                ui.ctx(),
                                "Shortcuts applied",
                                ovenling_ui::Severity::Success,
                            );
                        }
                    }
                    self.close_after_save = false;
                    self.draft = Some(draft);
                    self.error = result.err();
                    self.applying = None;
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.close_after_save = false;
                    self.error = Some("Settings worker stopped".to_owned());
                    self.applying = None;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
            }
        }
        if let Some(rx) = &self.pending {
            match rx.try_recv() {
                Ok(result) => {
                    self.error = result.err();
                    self.pending = None;
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.error = Some("Pin control worker stopped".into());
                    self.pending = None;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
            }
        }
        let blocked =
            self.recorder.is_open() || self.confirm_close.is_some() || self.applying.is_some();
        self.recorder.input(ui.ctx());
        let command = ovenling_ui::command(ui.ctx(), blocked || self.about);
        match command {
            Some(ovenling_ui::Command::Close) => self.request_close(),
            Some(cmd @ (ovenling_ui::Command::Undo | ovenling_ui::Command::Redo)) => {
                if let Some(draft) = &mut self.draft
                    && self
                        .history
                        .step(&mut draft.overrides, cmd == ovenling_ui::Command::Redo)
                {
                    self.error = None;
                }
            }
            _ => {}
        }
        let busy = self.applying.is_some() || self.confirm_close.is_some();
        #[cfg(not(windows))]
        if ovenling_ui::show_identity(ui.ctx(), server_frame) {
            let icon = self.brand.get_or_insert_with(|| brand_icon(ui.ctx()));
            egui::Panel::top("settings-title")
                .exact_size(ovenling_ui::TITLE_HEIGHT)
                .frame(ovenling_ui::title_frame(ui.visuals().dark_mode))
                .show(ui, |ui| {
                    ui.horizontal_centered(|ui| {
                        ovenling_ui::identity(ui, icon.id(), "Rolling Pin");
                    });
                });
        }
        let ctx = ui.ctx().clone();
        let saved = if cfg!(test) {
            None
        } else {
            ovenling_ui::remember_size(&ctx, "Rolling Pin", ctx.content_rect().size());
            ovenling_ui::remember(&ctx, "Rolling Pin", "actions", self.scroll)
        };
        if let Some(draft) = &mut self.draft {
            let mut apply = false;
            egui::Panel::bottom("settings-footer")
                .exact_size(ovenling_ui::FOOTER_HEIGHT)
                .frame(ovenling_ui::footer_frame(ui))
                .show(ui, |ui| {
                    ui.horizontal_centered(|ui| {
                        let dirty = draft.dirty();
                        let valid =
                            ovenling_hotkeys::settings::check(SHORTCUTS, &draft.effective())
                                .is_ok();
                        ui.spacing_mut().item_spacing.x = ovenling_ui::GAP_XS;
                        if let Some(redo) = ovenling_ui::history_buttons(
                            ui,
                            !busy && self.history.can_undo(),
                            !busy && self.history.can_redo(),
                        ) {
                            self.history.step(&mut draft.overrides, redo);
                            self.error = None;
                        }
                        ovenling_ui::change_count(
                            ui,
                            SHORTCUTS.iter().filter(|a| draft.changed(a.name)).count(),
                        );
                        let buttons = ovenling_ui::actions(ui, dirty && valid, dirty, busy);
                        if buttons.apply.clicked()
                            || (command == Some(ovenling_ui::Command::Apply)
                                && dirty
                                && valid
                                && !busy)
                        {
                            apply = true;
                        }
                        if buttons.discard.clicked() {
                            self.recorder.close();
                            match ShortcutDraft::open(ConfigLoader::discover()) {
                                Ok(saved) => {
                                    self.history = ovenling_ui::History::default();
                                    *draft = saved;
                                    self.error = None;
                                }
                                Err(error) => self.error = Some(error),
                            }
                        }
                    });
                });
            if apply {
                let next = draft.clone();
                self.apply(ui.ctx(), next);
            }
        }
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(ovenling_ui::surface(ui, ovenling_ui::BODY)))
            .show(ui, |ui| {
                let mut scroll = egui::ScrollArea::vertical();
                if let Some((_, y)) = saved {
                    scroll = scroll.vertical_scroll_offset(y);
                }
                self.scroll = scroll
                    .auto_shrink([false, false])
                    .content_margin(egui::Margin::same(ovenling_ui::INSET))
                    .show(ui, |ui| {
                        ui.add_enabled_ui(!busy, |ui| {
                            ui.horizontal(|ui| {
                                ui.strong(
                                    egui::RichText::new(if self.draft.is_some() {
                                        "Global shortcuts"
                                    } else {
                                        "Pin actions"
                                    })
                                    .size(ovenling_ui::SECTION_SIZE),
                                );
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| self.about |= ovenling_ui::about_button(ui).clicked(),
                                );
                            });
                            let before = self.draft.as_ref().map(|d| d.overrides.clone());
                            let (request, edited) = pin_controls(
                                ui,
                                self.pending.is_none(),
                                self.draft.as_mut(),
                                &mut self.recorder,
                            );
                            if edited {
                                if let Some(before) = before
                                    && self.draft.as_ref().is_some_and(|d| d.overrides != before)
                                {
                                    self.history.record(before, None);
                                }
                                self.error = None;
                                ui.ctx().request_repaint();
                            }
                            if let Some(request) = request {
                                self.recorder.close();
                                self.control(ui.ctx(), request);
                            }
                            if let Some(draft) = &self.draft
                                && let Err(error) =
                                    ovenling_hotkeys::settings::check(SHORTCUTS, &draft.effective())
                            {
                                ovenling_ui::banner(ui, ovenling_ui::Severity::Error, &error);
                                return;
                            }
                            if let Some(error) = &self.error {
                                ovenling_ui::banner(ui, ovenling_ui::Severity::Error, error);
                                ovenling_ui::error_actions(ui, error, false);
                            }
                        });
                    })
                    .state
                    .clamped_offset()
                    .y;
            });
        self.prompt(ui.ctx());
        ovenling_ui::show_toast(&ctx);
        if self.about && !blocked {
            let icon = self.brand.get_or_insert_with(|| brand_icon(&ctx));
            self.about = !ovenling_ui::about_dialog(
                &ctx,
                "Rolling Pin",
                env!("CARGO_PKG_VERSION"),
                option_env!("OVENLING_REVISION")
                    .or(option_env!("GITHUB_SHA"))
                    .unwrap_or("Local build"),
                Some(icon.id()),
                false,
            );
        }
    }

    fn control(&mut self, ctx: &egui::Context, request: Request) {
        let (tx, rx) = std::sync::mpsc::channel();
        self.pending = Some(rx);
        self.error = None;
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(crate::cli::settings_request(&request));
            ctx.request_repaint();
        });
    }

    fn apply(&mut self, ctx: &egui::Context, mut draft: ShortcutDraft) {
        self.recorder.close();
        let ctx = ctx.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        self.applying = Some(rx);
        std::thread::spawn(move || {
            let result = draft.save(|| crate::cli::settings_request(&Request::Reload {}));
            let _ = tx.send((draft, result));
            ctx.request_repaint();
        });
    }
}

enum Wake {
    Repaint(Instant),
    Accessibility(egui_winit::accesskit_winit::Event),
}
impl From<egui_winit::accesskit_winit::Event> for Wake {
    fn from(event: egui_winit::accesskit_winit::Event) -> Self {
        Self::Accessibility(event)
    }
}

struct App {
    form: Form,
    proxy: EventLoopProxy<Wake>,
    window: Option<Host>,
    error: Option<String>,
    repaint: Option<Instant>,
}

struct Host {
    appearance: Option<ovenling_ui::AppearanceWatcher>,
    window: Arc<Window>,
    input: egui_winit::State,
    modifiers: ModifiersState,
    ctx: egui::Context,
    #[cfg(windows)]
    gpu: Option<rolling_pin_windows::gpu::Gpu>,
    surface: softbuffer::Surface<Arc<Window>, Arc<Window>>,
    painter: software_painter::SoftwarePainter,
}

fn configure_context(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::empty();
    fonts.font_data.insert(
        "Inter".into(),
        Arc::new(egui::FontData::from_static(rolling_pin_menu::INTER_REGULAR)),
    );
    for family in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
        fonts.families.insert(family, vec!["Inter".into()]);
    }
    register_icons(&mut fonts);
    ovenling_ui::register_section_font(
        &mut fonts,
        egui::FontData::from_static(include_bytes!(
            "../../../../../assets/fonts/inter/Inter-SemiBold.ttf"
        )),
    );
    ctx.set_fonts(fonts);
    ctx.all_styles_mut(|style| ovenling_ui::settings_style(style, style.visuals.dark_mode));
}

impl Host {
    #[allow(clippy::cast_possible_truncation)]
    fn open(
        events: &ActiveEventLoop,
        proxy: EventLoopProxy<Wake>,
        shortcuts: bool,
    ) -> Result<Self> {
        let ctx = egui::Context::default();

        configure_context(&ctx);
        let access_proxy = proxy.clone();
        ctx.set_request_repaint_callback(move |request| {
            if let Some(when) = Instant::now().checked_add(request.delay) {
                let _ = proxy.send_event(Wake::Repaint(when));
            }
        });
        let options = egui::ViewportBuilder::default()
            .with_title("Rolling Pin Settings")
            .with_visible(false)
            .with_app_id("ing.ovenl.rolling_pin.settings")
            .with_inner_size(ovenling_ui::saved_size("Rolling Pin").unwrap_or_else(|| {
                if shortcuts {
                    egui::vec2(530., 350.)
                } else {
                    egui::vec2(380., 292.)
                }
            }))
            .with_min_inner_size([380., if shortcuts { 320. } else { 240. }]);
        let window = Arc::new(egui_winit::create_window(&ctx, events, &options).map_err(message)?);
        #[cfg(windows)]
        {
            use winit::platform::windows::IconExtWindows;
            window.set_window_icon(winit::window::Icon::from_resource(1, None).ok());
        }
        let display = softbuffer::Context::new(window.clone()).map_err(message)?;
        let surface = softbuffer::Surface::new(&display, window.clone()).map_err(message)?;
        let mut input = egui_winit::State::new(
            ctx.clone(),
            ViewportId::ROOT,
            events,
            Some(window.scale_factor() as f32),
            events.system_theme(),
            Some(8192),
        );
        input.init_accesskit(events, &window, access_proxy);
        input.set_clipboard_shortcuts(false);
        window.set_visible(true);
        window.request_redraw();
        Ok(Self {
            appearance: ovenling_ui::AppearanceWatcher::start(&ctx, None).ok(),
            window: window.clone(),
            input,
            modifiers: ModifiersState::default(),
            ctx,
            #[cfg(windows)]
            gpu: rolling_pin_windows::gpu::settings(window.clone()),
            surface,
            painter: software_painter::SoftwarePainter::default(),
        })
    }

    fn draw(&mut self, el: &ActiveEventLoop, form: &mut Form) -> Result<()> {
        let size = self.window.inner_size();
        let (Some(w), Some(h)) = (NonZeroU32::new(size.width), NonZeroU32::new(size.height)) else {
            return Ok(());
        };
        let mut viewport = ViewportInfo::default();
        egui_winit::update_viewport_info(&mut viewport, &self.ctx, &self.window, true);
        self.input
            .egui_input_mut()
            .viewports
            .insert(ViewportId::ROOT, viewport);
        if let Some(appearance) = &self.appearance {
            appearance.apply(&self.ctx);
        }
        let input = self.input.take_egui_input(&self.window);
        let output = self.ctx.run_ui(input, |ui| {
            #[cfg(not(windows))]
            form.show(
                ui,
                self.window.is_decorated()
                    && (ovenling_hotkeys::x11_session()
                        || self.window.inner_size() == self.window.outer_size()),
            );
            #[cfg(windows)]
            form.show(ui);
        });
        if output
            .viewport_output
            .values()
            .flat_map(|v| &v.commands)
            .any(|c| matches!(c, egui::ViewportCommand::Close))
        {
            form.request_close();
            self.window.request_redraw();
        }
        if form.exit {
            el.exit();
        }
        #[cfg(target_os = "linux")]
        form.recorder
            .recording_window(self.window.clone(), self.window.as_ref());
        self.input
            .handle_platform_output_with_event_loop(&self.window, el, output.platform_output);
        let shapes = self.ctx.tessellate(output.shapes, output.pixels_per_point);
        #[cfg(windows)]
        if let Some(gpu) = &mut self.gpu {
            use rolling_pin_windows::gpu::Frame;
            let result = gpu.paint(
                [w.get(), h.get()],
                output.pixels_per_point,
                &shapes,
                &output.textures_delta,
            );
            if matches!(result, Frame::Fallback) {
                self.gpu = None;
            } else {
                self.painter
                    .remember(output.textures_delta)
                    .map_err(message)?;
                if matches!(result, Frame::Retry) {
                    self.window.request_redraw();
                }
                return Ok(());
            }
        }
        self.surface.resize(w, h).map_err(message)?;
        let mut frame = self.surface.buffer_mut().map_err(message)?;
        frame.fill(0);
        self.painter
            .paint(
                bytemuck::cast_slice_mut(&mut frame),
                [size.width as usize, size.height as usize],
                output.pixels_per_point,
                &shapes,
                output.textures_delta,
            )
            .map_err(message)?;
        for pixel in frame.iter_mut() {
            *pixel &= 0x00ff_ffff;
        }
        self.window.pre_present_notify();
        frame.present().map_err(message)
    }
}

impl ApplicationHandler<Wake> for App {
    fn resumed(&mut self, el: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        match Host::open(el, self.proxy.clone(), self.form.draft.is_some()) {
            Ok(host) => self.window = Some(host),
            Err(e) => {
                self.error = Some(e);
                el.exit();
            }
        }
    }

    fn user_event(&mut self, _: &ActiveEventLoop, event: Wake) {
        match event {
            Wake::Repaint(when) => {
                self.repaint = Some(self.repaint.map_or(when, |old| old.min(when)));
            }
            Wake::Accessibility(event) => {
                use egui_winit::accesskit_winit::WindowEvent as Access;
                if let Some(host) = self
                    .window
                    .as_mut()
                    .filter(|h| h.window.id() == event.window_id)
                {
                    match event.window_event {
                        Access::InitialTreeRequested => host.ctx.enable_accesskit(),
                        Access::ActionRequested(action) => {
                            host.input.on_accesskit_action_request(action);
                        }
                        Access::AccessibilityDeactivated => host.ctx.disable_accesskit(),
                    }
                    host.window.request_redraw();
                }
            }
        }
    }

    fn about_to_wait(&mut self, el: &ActiveEventLoop) {
        if let Some(when) = self.repaint {
            if when > Instant::now() {
                el.set_control_flow(ControlFlow::WaitUntil(when));
                return;
            }
            self.repaint = None;
            if let Some(host) = &self.window {
                host.window.request_redraw();
            }
        }
        el.set_control_flow(ControlFlow::Wait);
    }

    fn window_event(&mut self, el: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
        let Some(host) = &mut self.window else { return };
        if let WindowEvent::ModifiersChanged(modifiers) = &event {
            host.modifiers = modifiers.state();
        }
        if matches!(event, WindowEvent::Focused(false)) {
            host.modifiers = ModifiersState::default();
            self.form.recorder.close();
        }
        // egui maps Command to Ctrl on Linux and Windows. Read the native
        // modifiers so Super also works when it was pressed before recording.
        if self.form.recorder.recording()
            && let WindowEvent::KeyboardInput {
                event: key,
                is_synthetic: false,
                ..
            } = &event
        {
            use winit::{
                keyboard::Key, platform::modifier_supplement::KeyEventExtModifierSupplement,
            };
            if key.state.is_pressed() && !key.repeat {
                let name = match key.key_without_modifiers() {
                    Key::Named(name) => format!("{name:?}"),
                    Key::Character(text) => text.to_string(),
                    _ => String::new(),
                };
                let m = host.modifiers;
                self.form.recorder.record_name(
                    &name,
                    egui::Modifiers {
                        ctrl: m.control_key(),
                        command: m.control_key(),
                        alt: m.alt_key(),
                        shift: m.shift_key(),
                        mac_cmd: m.super_key(),
                    },
                );
                host.window.request_redraw();
            }
            return;
        }
        match event {
            WindowEvent::CloseRequested => {
                self.form.request_close();
                if self.form.exit {
                    el.exit();
                } else {
                    host.window.request_redraw();
                }
            }
            WindowEvent::RedrawRequested => {
                if let Err(error) = host.draw(el, &mut self.form) {
                    self.error = Some(error);
                    el.exit();
                }
            }
            _ => {
                if host.input.on_window_event(&host.window, &event).repaint {
                    host.window.request_redraw();
                }
            }
        }
    }
}

pub(super) fn run() -> Result<()> {
    let draft = ovenling_hotkeys::supported()
        .then(|| ShortcutDraft::open(ConfigLoader::discover()))
        .transpose()?;
    let events = EventLoop::<Wake>::with_user_event()
        .build()
        .map_err(message)?;
    let mut app = App {
        form: Form {
            about: std::env::var_os("OVENLING_SHOW_ABOUT").as_deref()
                == Some(std::ffi::OsStr::new("1")),
            draft,
            recorder: Recorder::default(),
            error: None,
            applying: None,
            pending: None,
            ..Default::default()
        },
        window: None,
        proxy: events.create_proxy(),
        error: None,
        repaint: None,
    };
    events.run_app(&mut app).map_err(message)?;
    app.error.map_or(Ok(()), Err)
}

fn message(error: impl std::fmt::Display) -> String {
    error.to_string()
}

#[cfg(all(test, not(windows)))]
mod tests {
    use super::*;
    use egui::{Event, Pos2, RawInput, Rect};

    #[cfg(feature = "visual-tests")]
    #[test]
    fn settings_visual_matrix() {
        for dark in [true, false] {
            for (size, scale, layout) in
                [([380., 350.], 1., "compact"), ([620., 420.], 1.5, "wide")]
            {
                let dir = tempfile::tempdir().unwrap();
                let mut draft =
                    ShortcutDraft::open(ConfigLoader::from_roots(vec![], Some(dir.path().into())))
                        .unwrap();
                draft.overrides.insert("pin_clipboard".into(), vec![]);
                let mut form = Form {
                    draft: Some(draft),
                    ..Default::default()
                };
                let ctx = egui::Context::default();
                configure_context(&ctx);
                ctx.enable_accesskit();
                ctx.set_theme(if dark {
                    egui::Theme::Dark
                } else {
                    egui::Theme::Light
                });
                ctx.all_styles_mut(ovenling_ui::reduce_motion);
                let mut renderer = ovenling_ui::visual::Renderer::default();
                for frame in 0..4 {
                    let mut input = RawInput {
                        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, size.into())),
                        time: Some(f64::from(frame) * 0.25),
                        ..Default::default()
                    };
                    input
                        .viewports
                        .get_mut(&ViewportId::ROOT)
                        .unwrap()
                        .native_pixels_per_point = Some(scale);
                    if frame == 2 {
                        input.events.push(Event::Key {
                            key: egui::Key::Tab,
                            physical_key: None,
                            pressed: true,
                            repeat: false,
                            modifiers: egui::Modifiers::NONE,
                        });
                    }
                    let mut out = ctx.run_ui(input, |ui| form.show(ui, true));
                    if frame < 3 {
                        renderer.update(&mut out);
                        continue;
                    }
                    assert!(ctx.memory(|m| m.focused().is_some()));
                    let tree = out.platform_output.accesskit_update.as_ref().unwrap();
                    for label in [
                        "Pin from clipboard",
                        "Toggle visibility",
                        "Restore interaction",
                    ] {
                        assert!(
                            tree.nodes
                                .iter()
                                .any(|(_, node)| node.label() == Some(label)),
                            "Missing {label}"
                        );
                    }
                    for removed in ["Search settings (Ctrl+F)", "Close settings"] {
                        assert!(
                            !tree
                                .nodes
                                .iter()
                                .any(|(_, node)| node.label() == Some(removed))
                        );
                    }
                    let theme = if dark { "dark" } else { "light" };
                    renderer.render(&ctx, out, size).assert_golden(format!(
                        "{}/tests/visual/settings-{theme}-{layout}.png",
                        env!("CARGO_MANIFEST_DIR")
                    ));
                }
            }
        }
    }

    #[test]
    fn about_copies_details_and_dismisses_before_settings() {
        let ctx = egui::Context::default();
        configure_context(&ctx);
        ctx.set_theme(egui::Theme::Dark);
        let mut form = Form {
            about: true,
            ..Default::default()
        };
        let mut copy = Pos2::ZERO;
        let mut link = Pos2::ZERO;
        for frame in 0..10 {
            let mut input = RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(380., 320.))),
                time: Some(f64::from(frame) * 0.25),
                ..Default::default()
            };
            if (4..8).contains(&frame) {
                let pos = if frame < 6 { link } else { copy };
                input.events.push(Event::PointerMoved(pos));
                input.events.push(Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: matches!(frame, 4 | 6),
                    modifiers: egui::Modifiers::NONE,
                });
            } else if frame >= 8 {
                input.events.push(Event::Key {
                    key: egui::Key::Escape,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                });
            }
            let mut out = ctx.run_ui(input, |ui| form.show(ui, false));
            out.textures_delta.clear();
            if frame == 3 {
                text_center(&out, "Build");
                link = text_center(&out, "ovenl.ing/rolling-pin");
                copy = text_center(&out, "Copy system information");
            }
            if frame == 5 {
                assert!(out.platform_output.commands.iter().any(|command| matches!(command,
                    egui::OutputCommand::OpenUrl(url) if url.url == "https://ovenl.ing/rolling-pin")));
            }
            if frame == 7 {
                assert!(out.platform_output.commands.iter().any(|command| matches!(command,
                    egui::OutputCommand::CopyText(text) if text.contains("Rolling Pin") && text.contains("Display scale"))));
            }
            assert_eq!(form.about, frame < 8);
            assert_eq!(form.exit, frame == 9);
        }
    }

    fn text_center(output: &egui::FullOutput, label: &str) -> Pos2 {
        output
            .shapes
            .iter()
            .find_map(|shape| match &shape.shape {
                egui::Shape::Text(text) if text.galley.text() == label => {
                    Some(text.pos + text.galley.size() * 0.5)
                }
                _ => None,
            })
            .unwrap_or_else(|| panic!("missing {label}"))
    }

    #[test]
    fn pin_buttons_dispatch_without_a_shortcut_draft() {
        let ctx = egui::Context::default();
        let mut fonts = egui::FontDefinitions::default();
        register_icons(&mut fonts);
        ctx.set_fonts(fonts);
        let frame = |events| {
            let mut action = None;
            let mut output = ctx.run_ui(
                RawInput {
                    events,
                    ..Default::default()
                },
                |ui| {
                    action = pin_controls(ui, true, None, &mut Recorder::default()).0;
                },
            );
            output.textures_delta.clear();
            (output, action)
        };
        for (label, glyph) in [
            ("Pin from clipboard", "\u{e085}"),
            ("Toggle visibility", "\u{e0ba}"),
            ("Restore interaction", "\u{e1d7}"),
        ] {
            let output = frame(vec![]).0;
            let pos = text_center(&output, glyph);
            assert!(pos.x > text_center(&output, label).x);
            let click = |pressed| Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            };
            frame(vec![Event::PointerMoved(pos), click(true)]);
            let (_, request) = frame(vec![click(false)]);
            assert!(matches!(
                (label, request),
                ("Pin from clipboard", Some(Request::PinClipboard {}))
                    | ("Toggle visibility", Some(Request::ToggleVisibility {}))
                    | ("Restore interaction", Some(Request::Interactive {}))
            ));
        }
    }

    #[test]
    fn closing_an_edited_draft_requires_confirmation() {
        let dir = tempfile::tempdir().unwrap();
        let mut draft =
            ShortcutDraft::open(ConfigLoader::from_roots(vec![], Some(dir.path().into()))).unwrap();
        draft.overrides.insert("pin_clipboard".into(), vec![]);
        let mut form = Form {
            draft: Some(draft),
            ..Form::default()
        };
        form.request_close();
        assert!(form.confirm_close.is_some() && !form.exit);
        assert!(form.draft.unwrap().dirty());
        let mut clean = Form::default();
        clean.request_close();
        assert!(clean.exit && clean.confirm_close.is_none());
    }
    #[test]
    fn unsaved_label_is_centered_with_apply() {
        let dir = tempfile::tempdir().unwrap();
        let mut draft =
            ShortcutDraft::open(ConfigLoader::from_roots(vec![], Some(dir.path().into()))).unwrap();
        draft.overrides.insert("pin_clipboard".into(), vec![]);
        let mut form = Form {
            draft: Some(draft),
            recorder: Recorder::default(),
            error: None,
            applying: None,
            pending: None,
            ..Default::default()
        };
        let ctx = egui::Context::default();
        let mut fonts = egui::FontDefinitions::default();
        register_icons(&mut fonts);
        ctx.set_fonts(fonts);
        let mut output = ctx.run_ui(
            RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(530., 420.))),
                ..Default::default()
            },
            |ui| form.show(ui, true),
        );
        output.textures_delta.clear();
        let label = text_center(&output, "1 unsaved change");
        let apply = text_center(&output, "Apply");
        assert!((label.y - apply.y).abs() <= 1., "{label:?} {apply:?}");
    }
}
