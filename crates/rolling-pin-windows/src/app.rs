use crate::{
    controls::{self, Crop},
    ipc::{self, Endpoint, Event},
    media::{self, Bitmap},
    message,
    platform::{self, Controller, Window},
    render,
};
use rolling_pin_core::{
    Config, OutputGeometry, Pin, PinConstraints,
    placement::PinPlacement,
    protocol::{Request, Response, write_frame},
    reference::ReferenceView,
};
use serde_json::{Value, json};
use std::{
    fs::File,
    io::{self, Read},
    path::PathBuf,
    ptr::null_mut,
};
use windows_sys::Win32::{Foundation::*, UI::WindowsAndMessaging::*};

pub(crate) struct View {
    // The presentation surface must be dropped before the owning HWND.
    pub gpu: Option<render::PinGpu>,
    pub resume_gpu: bool,
    pub window: Window,
    pub pin: Pin,
    pub image: Bitmap,
    pub view: ReferenceView,
    pub crop: Option<Crop>,
    pub drag: Option<controls::Drag>,
    pub full_buffer: bool,
    pub surface_bytes: u64,
    pub surface_limit: u64,
    pub restore: Option<Window>,
}
impl View {
    fn restore_interaction(&mut self, free: u64) -> Result<(), String> {
        self.window.transparent(false)?;
        self.restore = None;
        // Click-through temporarily uses a layered window. Keep its working
        // image if the compositor or the current memory budget prevents resuming.
        if std::mem::take(&mut self.resume_gpu)
            && let Ok(next) = Window::new(false)
        {
            let previous = std::mem::replace(&mut self.window, next);
            let old_bytes = std::mem::take(&mut self.surface_bytes);
            self.surface_limit = free + old_bytes;
            if render::paint(self, false).is_ok() {
                previous.transfer_visibility(&self.window);
            } else {
                self.window = previous;
                self.surface_bytes = old_bytes;
            }
        }
        Ok(())
    }

    fn status(&self) -> Value {
        let p = self.pin.global_origin();
        let size = self
            .pin
            .presentation_size()
            .expect("validated presentation");
        let (w, h) = self.view.dimensions();
        json!({"id":self.pin.id(),"x":p.x,"y":p.y,"width":size.width,"height":size.height,
            "pixel_width":w,"pixel_height":h,"scale":self.pin.scale(),"opacity":self.pin.opacity(),
            "renderer":if self.gpu.is_some() {"dx12"} else {"cpu"}, "flipped":self.view.mirrored(),"cropped":self.view.is_cropped(self.image.width,self.image.height),
            "click_through":self.restore.is_some(),"output":self.pin.output_id()})
    }
}

struct App {
    shortcuts: ovenling_hotkeys::Session<&'static str>,
    shortcut_error: Option<String>,
    controller: Controller,
    config: Config,
    load: fn() -> Result<Config, String>,
    outputs: Vec<OutputGeometry>,
    views: Vec<View>,
    hidden: bool,
    inactive: bool,
    holds: usize,
    quit: bool,
    high_water: u64,
}
impl App {
    fn register(&mut self, config: &Config, startup: bool) -> Result<(), String> {
        let keys = ovenling_hotkeys::settings::resolve(
            rolling_pin_core::config::SHORTCUTS,
            &config.global_shortcuts,
        )?;
        let window = self.controller.window.0 as usize;
        let wake = move || {
            // SAFETY: post a wakeup without pointers. The listener is dropped
            // and joined before the controller window is destroyed.
            unsafe {
                PostMessageW(window as HWND, platform::SHORTCUT, 0, 0);
            }
        };
        if startup {
            self.shortcuts
                .set_available("ing.ovenl.rolling_pin", keys, wake)?;
        } else {
            self.shortcuts.set("ing.ovenl.rolling_pin", keys, wake)?;
        }
        self.shortcut_error = None;
        Ok(())
    }

    fn shortcut_events(&mut self) -> Result<(), String> {
        use ovenling_hotkeys::Activation;
        while let Some(event) = self.shortcuts.poll() {
            match event {
                Activation::Pressed(_, action) if !self.inactive && self.holds == 0 => match action
                {
                    "pin_clipboard" => {
                        self.request(Request::PinClipboard {})?;
                    }
                    "toggle_visibility" => {
                        self.request(Request::ToggleVisibility {})?;
                    }
                    "restore_interaction" => {
                        self.request(Request::Interactive {})?;
                    }
                    _ => {}
                },
                Activation::Revoked(_, error) | Activation::Disconnected(error) => {
                    self.shortcut_error = Some(error)
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn hidden(&self) -> bool {
        self.hidden || self.inactive || self.holds > 0
    }
    fn visibility(&mut self) {
        let visible = !self.hidden();
        for v in &mut self.views {
            if !visible {
                controls::cancel(v);
            }
            v.window.show(visible);
            if let Some(handle) = &v.restore {
                handle.show(visible);
            }
        }
    }
    fn used_bytes(&self) -> u64 {
        self.views
            .iter()
            .map(|v| v.pin.source_memory_bytes() + v.surface_bytes)
            .sum()
    }
    fn remaining(&self) -> u64 {
        self.config
            .limits
            .maximum_image_memory_bytes()
            .saturating_sub(self.used_bytes())
    }
    fn pin(
        &mut self,
        path: Option<PathBuf>,
        name: Option<String>,
        place: PinPlacement,
    ) -> Result<Value, String> {
        if self.inactive || self.holds > 0 {
            return Err("Pins are temporarily hidden for the session or a capture".into());
        }
        if self.views.len() >= self.config.pin.maximum_count {
            return Err("Pin count limit reached".into());
        }
        place.validate()?;
        let output = match name {
            Some(ref name) => self
                .outputs
                .iter()
                .find(|o| {
                    o.stable_id.eq_ignore_ascii_case(name)
                        || o.stable_id
                            .trim_start_matches(r"\\.\")
                            .eq_ignore_ascii_case(name)
                })
                .ok_or("Unknown display")?,
            None => &self.outputs[0],
        };
        let limits = &self.config.limits;
        let remaining = self.remaining();
        let max = limits.maximum_image_pixels().min(remaining / 4);
        if max == 0 {
            return Err("Image memory limit reached".into());
        }
        let image = if let Some(path) = path {
            let file = File::open(&path).map_err(message)?;
            let meta = file.metadata().map_err(message)?;
            let limit = media::MAX_INPUT_BYTES.min(remaining);
            if !meta.is_file() || meta.len() == 0 || meta.len() > limit {
                return Err(
                    "Expected a regular nonempty image within the configured byte limit".into(),
                );
            }
            let mut bytes = Vec::new();
            file.take(limit + 1)
                .read_to_end(&mut bytes)
                .map_err(message)?;
            if bytes.len() as u64 > limit {
                return Err("Image file is too large".into());
            }
            let room = remaining.saturating_sub(bytes.len() as u64);
            media::decode(&bytes, max.min(room / 4))?
        } else {
            media::clipboard(self.controller.window.0, max, remaining)?
        };
        if image.width.max(image.height) > limits.maximum_image_dimension
            || image.rgba.len() as u64 > remaining
        {
            return Err("Image exceeds the configured size limit".into());
        }
        let pin = place.create_pin(
            (image.width, image.height),
            output,
            &self.outputs,
            &self.config,
        )?;
        let id = pin.id();
        let mut view = View {
            gpu: None,
            resume_gpu: false,
            window: Window::new(false)?,
            pin,
            view: ReferenceView::new(image.width, image.height),
            surface_limit: remaining - image.rgba.len() as u64,
            surface_bytes: 0,
            image,
            restore: None,
            full_buffer: false,
            crop: None,
            drag: None,
        };
        render::paint(&mut view, false)?;
        view.window.show(!self.hidden());
        self.views.push(view);
        self.high_water = self.high_water.max(self.used_bytes());
        Ok(json!({"pin_id":id}))
    }
    fn request(&mut self, request: Request) -> Result<Value, String> {
        match request {
            Request::PinClipboard {} => self.pin(None, None, PinPlacement::default()),
            Request::Pin {
                path,
                clipboard,
                output,
                width,
                height,
                x,
                y,
            } => {
                if clipboard != path.as_os_str().is_empty() || (!clipboard && !path.is_absolute()) {
                    return Err("Expected a local absolute path or clipboard input".into());
                }
                self.pin(
                    (!clipboard).then_some(path),
                    output,
                    PinPlacement {
                        width,
                        height,
                        x,
                        y,
                    },
                )
            }
            Request::Status {} => Ok(json!({
                "running":true,"state":"idle","pin_count":self.views.len(),
                "pins":self.views.iter().map(|v|v.pin.id()).collect::<Vec<_>>(),
                "views":self.views.iter().map(View::status).collect::<Vec<_>>(),
                "outputs":self.outputs.iter().map(|o|&o.stable_id).collect::<Vec<_>>(),
                "hidden":self.hidden(),"inactive":self.inactive,"importing":false,
                "pin_service":{"usable":true},"clipboard":{"backend":"Win32"},
                "image_memory":{"in_use_bytes":self.used_bytes(),"limit_bytes":self.config.limits.maximum_image_memory_bytes(),"high_water_bytes":self.high_water},
                "global_shortcuts":self.shortcuts.count(), "last_error":self.shortcut_error
            })),
            Request::Close { id } => {
                let i = self
                    .views
                    .iter()
                    .position(|v| v.pin.id().as_uuid() == id)
                    .ok_or("Unknown pin ID")?;
                self.views.remove(i);
                Ok(json!({"closed":id}))
            }
            Request::CloseAll {} => {
                self.views.clear();
                Ok(json!({"pin_count":0}))
            }
            Request::Interactive {} => {
                let mut restored = 0;
                for i in 0..self.views.len() {
                    if self.views[i].restore.is_some() {
                        let free = self.remaining();
                        self.views[i].restore_interaction(free)?;
                        restored += 1;
                    }
                }
                Ok(json!({"restored":restored}))
            }
            Request::Hide {} | Request::Show {} | Request::ToggleVisibility {} => {
                self.hidden = matches!(request, Request::Hide {})
                    || (matches!(request, Request::ToggleVisibility {}) && !self.hidden);
                self.visibility();
                Ok(json!({"hidden":self.hidden()}))
            }
            Request::Reload {} => {
                let config = (self.load)()?;
                let policy = PinConstraints::from_config(&config).map_err(message)?;
                if self.views.len() > config.pin.maximum_count
                    || self.used_bytes() > config.limits.maximum_image_memory_bytes()
                {
                    return Err(
                        "Close pins before reducing the active count or memory limit".into(),
                    );
                }
                for v in &self.views {
                    if v.image.width.max(v.image.height) > config.limits.maximum_image_dimension
                        || v.pin.source_memory_bytes() / 4 > config.limits.maximum_image_pixels()
                    {
                        return Err("A current pin exceeds the new image limits".into());
                    }
                    v.pin.validate(policy).map_err(message)?;
                }
                self.register(&config, false)?;
                self.config = config;
                Ok(json!({"reloaded":true}))
            }
            Request::Quit {} => {
                self.quit = true;
                Ok(json!({"quitting":true}))
            }
            Request::CaptureHold {} => {
                if self.holds >= 16 {
                    return Err("Too many active capture holds".into());
                }
                self.holds += 1;
                self.visibility();
                if let Err(e) = platform::confirm_hidden() {
                    self.release_hold();
                    return Err(e);
                }
                Ok(json!({"hidden":true}))
            }
        }
    }
    fn release_hold(&mut self) {
        self.holds = self.holds.saturating_sub(1);
        self.visibility();
    }
    fn incoming(&mut self, event: Event, endpoint: &Endpoint) {
        match event {
            Event::Released => self.release_hold(),
            Event::Incoming(request, mut stream) => {
                let hold = matches!(request, Request::CaptureHold {});
                let response = Response::from_result(self.request(request));
                let sent = write_frame(&mut stream, &response).is_ok();
                if hold
                    && response.ok
                    && (!sent
                        || endpoint
                            .watch_hold(stream, self.controller.window.0)
                            .is_err())
                {
                    self.release_hold();
                }
                if !sent && let Some(id) = response.result["pin_id"].as_str() {
                    self.views.retain(|v| v.pin.id().to_string() != id);
                }
            }
        }
    }
    fn tray(&mut self, event: u32) -> Result<(), String> {
        let window = self.controller.window.0;
        let action = match event {
            WM_LBUTTONUP => controls::OPEN,
            WM_RBUTTONUP | WM_CONTEXTMENU => controls::tray_menu(window, self.hidden),
            _ => return Ok(()),
        };
        match action {
            controls::OPEN => {
                if let Some(path) = platform::choose_file(window)? {
                    self.pin(Some(path), None, PinPlacement::default())?;
                }
            }
            controls::PASTE => {
                self.pin(None, None, PinPlacement::default())?;
            }
            controls::RESTORE => {
                self.request(Request::Interactive {})?;
            }
            controls::HIDE => {
                self.hidden = !self.hidden;
                self.visibility();
            }
            controls::CLOSE_ALL => self.views.clear(),
            action @ (controls::SETTINGS | controls::ABOUT) => {
                let mut command =
                    std::process::Command::new(std::env::current_exe().map_err(message)?);
                if action == controls::ABOUT {
                    command.env("OVENLING_SHOW_ABOUT", "1");
                }
                command.arg("--settings").spawn().map_err(message)?;
            }
            controls::QUIT => self.quit = true,
            _ => {}
        }
        Ok(())
    }
    fn event(&mut self, msg: &MSG, endpoint: &Endpoint) -> Result<(), String> {
        let control = msg.hwnd == self.controller.window.0;
        match msg.message {
            platform::SHORTCUT if control => self.shortcut_events()?,
            ipc::INCOMING => {
                while let Some(event) = endpoint.next() {
                    self.incoming(event, endpoint);
                    if self.quit {
                        break;
                    }
                }
            }
            platform::TRAY if control => self.tray(msg.lParam as u32)?,
            platform::CLOSE if control => self.quit = true,
            platform::SESSION if control => {
                match msg.wParam as u32 {
                    WTS_SESSION_LOCK | WTS_CONSOLE_DISCONNECT | WTS_REMOTE_DISCONNECT => {
                        self.inactive = true
                    }
                    WTS_SESSION_UNLOCK | WTS_CONSOLE_CONNECT | WTS_REMOTE_CONNECT => {
                        self.inactive = false
                    }
                    _ => return Ok(()),
                }
                self.visibility();
            }
            platform::DISPLAYS => {
                self.outputs = platform::outputs()?;
                let policy = PinConstraints::from_config(&self.config).map_err(message)?;
                for index in 0..self.views.len() {
                    let free = self.remaining();
                    let view = &mut self.views[index];
                    view.surface_limit = free + view.surface_bytes;
                    controls::cancel(view);
                    view.pin
                        .clamp_to_outputs(&self.outputs, policy)
                        .map_err(message)?;
                    view.pin
                        .select_output_for_position(&self.outputs)
                        .map_err(message)?;
                    render::paint(view, false)?;
                    if let Some(handle) = &view.restore {
                        render::paint_handle(view, handle, &self.outputs)?;
                    }
                }
            }
            platform::DROP => {
                for path in platform::dropped(msg.wParam) {
                    self.pin(Some(path), None, PinPlacement::default())?;
                }
            }
            msg_id if control && msg_id == self.controller.taskbar_created && msg_id != 0 => {
                self.controller.restore_icon()
            }
            _ => {
                if msg.message == WM_LBUTTONDOWN
                    && let Some(i) = self
                        .views
                        .iter()
                        .position(|v| v.restore.as_ref().is_some_and(|h| h.0 == msg.hwnd))
                {
                    let free = self.remaining();
                    return self.views[i].restore_interaction(free);
                }
                if let Some(index) = self.views.iter().position(|v| v.window.0 == msg.hwnd) {
                    let policy = PinConstraints::from_config(&self.config).map_err(message)?;
                    let free = self.remaining();
                    let view = &mut self.views[index];
                    view.surface_limit = free + view.surface_bytes;
                    if msg.message == WM_RBUTTONUP && view.crop.is_none() && view.restore.is_none()
                    {
                        // Give the modal menu exclusive ownership for live adjustments.
                        let (view, selection) =
                            crate::pin_menu::show(self.views.remove(index), &self.outputs, policy);
                        let hwnd = view.window.0;
                        self.views.insert(index, view);
                        if let Some(action) = selection? {
                            platform::defer_menu_action(controls::menu_action(hwnd, action));
                        }
                        return Ok(());
                    }
                    match controls::event(view, msg, &self.outputs, policy)? {
                        controls::ResultKind::Close => {
                            self.views.remove(index);
                            return Ok(());
                        }
                        controls::ResultKind::Done => return Ok(()),
                        controls::ResultKind::Pass => {}
                    }
                }
                // SAFETY: message came from GetMessage on this thread.
                unsafe {
                    TranslateMessage(msg);
                    DispatchMessageW(msg);
                }
            }
        }
        Ok(())
    }
}

pub fn serve(load: fn() -> Result<Config, String>) -> Result<(), String> {
    let Some(mut endpoint) = Endpoint::bind()? else {
        return Ok(());
    };
    let mut app = App {
        shortcuts: ovenling_hotkeys::Session::default(),
        shortcut_error: None,
        config: load()?,
        load,
        outputs: platform::outputs()?,
        controller: Controller::new()?,
        views: Vec::new(),
        hidden: false,
        inactive: false,
        holds: 0,
        quit: false,
        high_water: 0,
    };
    if let Err(error) = app.register(&app.config.clone(), true) {
        app.shortcut_error = Some(error);
    }
    endpoint.listen(app.controller.window.0)?;
    let mut msg = MSG::default();
    while !app.quit {
        if let Some(pending) = platform::deferred() {
            msg = pending;
        } else {
            // SAFETY: msg is a valid MSG buffer for all windows on this thread.
            match unsafe { GetMessageW(&mut msg, null_mut(), 0, 0) } {
                -1 => return Err(message(io::Error::last_os_error())),
                0 => break,
                _ => {}
            }
        }
        if let Err(e) = app.event(&msg, &endpoint) {
            platform::show_error(&e);
        }
        app.high_water = app.high_water.max(app.used_bytes());
    }
    Ok(())
}
