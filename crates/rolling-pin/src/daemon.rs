//! Responsive image-only owner of the extracted presenter and clipboard service.
use crate::{
    ack::Ack,
    capture_holds::CaptureHolds,
    config::ConfigLoader,
    file::{PreparedSave, SaveTarget, SaveTimestamp, XdgSaveRoots},
    import::load_image_cancellable,
    jobs::{BudgetedPng, Job, encode_copy},
    lifecycle::{LifecycleEvent, LifecycleMonitor, LifecycleMonitorConfig},
    owner_wake::OwnerWake,
    paths::RuntimePaths,
    pins::{PinSurfaceEvent, PinSurfaceManager},
    placement::PinPlacement,
    protocol::{Request, Response, read_frame, write_frame},
    runtime::DaemonEndpoint,
    signals::{DaemonIntent, SignalMonitor},
    visibility::Visibility,
};
use ovenling_crossplatform::clipboard::{
    ClipboardBackend, ClipboardEvent, ClipboardService, ClipboardServiceConfig,
};
use rolling_pin_core::{
    Config, EventNotifier, ImageMemoryBudget, ImageMemoryReservation, PinId,
    stored_png_encoded_bytes,
};
use rolling_pin_render::{Image, encode_png_cancellable};
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use serde_json::{Value, json};
use std::{
    collections::{HashSet, VecDeque},
    io,
    os::unix::net::UnixStream,
    sync::Arc,
    time::{Duration, Instant},
};

const ACK_TIMEOUT: Duration = Duration::from_secs(3);
const JOB_TIMEOUT: Duration = Duration::from_secs(30);

struct Import {
    reply: Option<UnixStream>,
    output: Option<String>,
    placement: PinPlacement,
    job: Job<(Image, ImageMemoryReservation)>,
}
struct Presentation {
    reply: Option<UnixStream>,
    id: PinId,
    deadline: Instant,
}
struct Control {
    reply: Option<UnixStream>,
    ack: Ack,
    result: Value,
    config: Option<Config>,
    remaining: VecDeque<PinId>,
    deadline: Instant,
}
enum DestinationResult {
    Copy(BudgetedPng),
    Save(PreparedSave),
}
struct Destination {
    job: Job<DestinationResult>,
    core_copy: Option<(PinId, u64)>,
}

struct Owner {
    config: Config,
    loader: ConfigLoader,
    pins: PinSurfaceManager,
    clipboard: ClipboardService,
    budget: ImageMemoryBudget,
    wake: EventNotifier,
    ids: HashSet<PinId>,
    removing: HashSet<PinId>,
    visibility: Visibility,
    shortcuts: ovenling_hotkeys::Session<&'static str>,
    manual_hidden: bool,
    inactive: bool,
    quit: bool,
    last_error: Option<String>,
    shortcut_error: Option<String>,
    import: Option<Import>,
    presentation: Option<Presentation>,
    control: Option<Control>,
    destination: Option<Destination>,
    visibility_deadline: Option<Instant>,
    capture_holds: CaptureHolds,
}

/// Runs the private singleton until quit, termination, or loss of a safety service.
///
/// # Errors
/// Returns startup, IPC, compositor, or logind errors after dropping owned services.
pub fn run() -> Result<(), String> {
    use ovenling_tray::{Action, Tray, launch};
    let paths = RuntimePaths::discover().map_err(message)?;
    let endpoint = DaemonEndpoint::bind(&paths).map_err(message)?;
    let _tray = Tray::start(
        "Rolling Pin",
        "ing.ovenl.rolling_pin",
        "Pin from clipboard",
        include_bytes!("../../../assets/icons/32x32/ing.ovenl.rolling_pin.png"),
        |action| match action {
            Action::Primary => launch("rolling-pin", &["--clipboard"], action),
            Action::Settings | Action::About => launch("rolling-pind", &["--settings"], action),
            Action::Quit => launch("rolling-pin", &["quit"], action),
        },
    );

    let loader = ConfigLoader::discover();
    let config = loader.load().map_err(message)?.config;
    let budget = ImageMemoryBudget::new(config.limits.maximum_image_memory_bytes());
    let wake = OwnerWake::new().map_err(message)?;
    let mut signals = SignalMonitor::new(wake.notifier()).map_err(message)?;
    let pins = PinSurfaceManager::spawn_with_budget_and_notifier(
        config.clone(),
        budget.clone(),
        wake.notifier(),
    )
    .map_err(message)?;
    let clipboard = ClipboardService::spawn_with_budget_and_notifier(
        clipboard_config(),
        budget.clone(),
        wake.notifier(),
    )
    .map_err(message)?;
    let lifecycle = LifecycleMonitor::spawn_with_notifier(
        LifecycleMonitorConfig {
            application: "Rolling Pin",
            ..LifecycleMonitorConfig::default()
        },
        wake.notifier(),
    )
    .map_err(message)?;
    let mut locked = lifecycle.initial_locked();
    let mut sleeping = false;
    endpoint.listener().set_nonblocking(true).map_err(message)?;
    let mut owner = Owner {
        config,
        loader,
        pins,
        clipboard,
        budget,
        wake: wake.notifier(),
        ids: HashSet::new(),
        removing: HashSet::new(),
        visibility: Visibility::default(),
        shortcuts: ovenling_hotkeys::Session::default(),
        manual_hidden: false,
        inactive: locked,
        quit: false,
        last_error: None,
        shortcut_error: None,
        import: None,
        presentation: None,
        control: None,
        destination: None,
        visibility_deadline: None,
        capture_holds: CaptureHolds::default(),
    };
    owner.restore_shortcuts();
    let mut sleep_ack_pending = false;
    while !owner.quit {
        match signals.poll_intent().map_err(message)? {
            Some(DaemonIntent::Shutdown) => break,
            Some(DaemonIntent::Reload) => {
                let result = owner.start_control(&Request::Reload {}, None);
                owner.record(result);
            }
            None => {}
        }
        loop {
            match lifecycle.try_recv() {
                Ok(event) => {
                    match event {
                        LifecycleEvent::Locked => locked = true,
                        LifecycleEvent::Unlocked => locked = false,
                        LifecycleEvent::SleepStarting => {
                            sleeping = true;
                            sleep_ack_pending = true;
                        }
                        LifecycleEvent::SleepFinished => sleeping = false,
                        LifecycleEvent::MonitorFailed(reason) => {
                            return Err(format!("logind lifecycle monitor failed: {reason:?}"));
                        }
                    }
                    owner.inactive = locked || sleeping;
                    if owner.inactive {
                        owner.cancel_image_work("session became inactive")?;
                    }
                    owner.request_visibility()?;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => break,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    return Err("logind lifecycle monitor disconnected".into());
                }
            }
        }
        owner.drain()?;
        owner.shortcut_events();
        owner.complete_jobs();
        owner.check_deadlines()?;
        if sleep_ack_pending
            && owner.visibility.hidden()
            && owner.visibility_deadline.is_none()
            && owner.import.is_none()
            && owner.destination.is_none()
        {
            lifecycle.acknowledge_sleep_starting().map_err(message)?;
            sleep_ack_pending = false;
        }
        if owner.pins.is_finished() {
            return Err("pin presenter stopped".into());
        }
        let mut fds = vec![
            PollFd::new(endpoint.listener(), PollFlags::IN),
            PollFd::new(&wake, PollFlags::IN),
        ];
        fds.extend(
            owner
                .capture_holds
                .sockets()
                .map(|socket| PollFd::new(socket, PollFlags::IN)),
        );
        let timeout = Timespec {
            tv_sec: 0,
            tv_nsec: 20_000_000,
        };
        let pending = owner.import.is_some()
            || owner.presentation.is_some()
            || owner.control.is_some()
            || owner.destination.is_some()
            || owner.visibility_deadline.is_some();
        match poll(&mut fds, pending.then_some(&timeout)) {
            Ok(_) => {}
            Err(rustix::io::Errno::INTR) => continue,
            Err(error) => return Err(message(error)),
        }
        let listener_ready = fds[0].revents().contains(PollFlags::IN);
        let wake_ready = fds[1].revents().contains(PollFlags::IN);
        let released: Vec<_> = fds
            .iter()
            .skip(2)
            .enumerate()
            .filter_map(|(index, fd)| (!fd.revents().is_empty()).then_some(index))
            .collect();
        drop(fds);
        if owner.capture_holds.release_ready(&released) {
            owner.request_visibility()?;
        }
        if wake_ready {
            wake.drain().map_err(message)?;
        }
        if listener_ready {
            match endpoint.listener().accept() {
                Ok((stream, _)) => owner.serve(stream),
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
                Err(error) => return Err(message(error)),
            }
        }
    }
    owner.cancel_image_work("daemon is stopping")?;
    if let Some(control) = owner.control.take() {
        respond(control.reply, Err("daemon is stopping".into()));
    }
    // Cancellation-aware workers normally finish promptly. Do not hold the process
    // alive forever for a format loader or filesystem call that cannot be interrupted.
    let deadline = Instant::now() + Duration::from_secs(1);
    while (owner.import.is_some() || owner.destination.is_some()) && Instant::now() < deadline {
        owner.complete_jobs();
        std::thread::sleep(Duration::from_millis(5));
    }
    lifecycle.shutdown().map_err(message)?;
    owner.clipboard.shutdown().map_err(message)?;
    owner.pins.shutdown().map_err(message)
}

fn clipboard_config() -> ClipboardServiceConfig {
    // The shared, reloadable budget is authoritative; this independent transport
    // limit must not freeze the memory ceiling at daemon startup.
    ClipboardServiceConfig {
        x11: ovenling_hotkeys::x11_session(),
        maximum_png_bytes: usize::MAX,
        ..ClipboardServiceConfig::default()
    }
}

impl Owner {
    fn register(&mut self, bindings: &ovenling_hotkeys::settings::Overrides) -> Result<(), String> {
        let keys =
            ovenling_hotkeys::settings::resolve(rolling_pin_core::config::SHORTCUTS, bindings)?;
        let wake = self.wake.clone();
        self.shortcuts
            .set(crate::paths::APP_RUNTIME_DIR, keys, move || wake.notify())
    }

    fn restore_shortcuts(&mut self) {
        let keys = ovenling_hotkeys::settings::resolve(
            rolling_pin_core::config::SHORTCUTS,
            &self.config.global_shortcuts,
        );
        let wake = self.wake.clone();
        self.shortcut_error = keys
            .and_then(|keys| {
                self.shortcuts
                    .set_available(crate::paths::APP_RUNTIME_DIR, keys, move || wake.notify())
            })
            .err();
        if let Some(error) = &self.shortcut_error {
            eprintln!("rolling-pind: {error}");
        }
    }

    fn shortcut_events(&mut self) {
        use ovenling_hotkeys::Activation;
        while let Some(event) = self.shortcuts.poll() {
            let result = match event {
                Activation::Revoked(_, error) | Activation::Disconnected(error) => Err(error),
                Activation::Pressed(_, action)
                    if !self.inactive && self.capture_holds.is_empty() =>
                {
                    match action {
                        "pin_clipboard" => {
                            self.start_import(None, None, PinPlacement::default(), None)
                        }
                        "toggle_visibility" => {
                            self.start_control(&Request::ToggleVisibility {}, None)
                        }
                        "restore_interaction" => self
                            .pins
                            .restore_interaction(Duration::from_secs(1))
                            .map(|_| ())
                            .map_err(message),
                        _ => continue,
                    }
                }
                _ => continue,
            };
            self.record(result);
        }
    }

    fn serve(&mut self, mut stream: UnixStream) {
        let request = (|| {
            stream
                .set_read_timeout(Some(Duration::from_millis(200)))
                .map_err(message)?;
            stream
                .set_write_timeout(Some(Duration::from_millis(200)))
                .map_err(message)?;
            let bytes = read_frame(&mut stream).map_err(message)?;
            serde_json::from_slice::<Request>(&bytes).map_err(message)
        })();
        let request = match request {
            Ok(request) => request,
            Err(error) => {
                respond(Some(stream), Err(error));
                return;
            }
        };
        let reply = match stream.try_clone() {
            Ok(reply) => reply,
            Err(error) => {
                respond(Some(stream), Err(message(error)));
                return;
            }
        };
        let result = match request {
            Request::PinClipboard {} => {
                self.start_import(None, None, PinPlacement::default(), Some(reply))
            }
            Request::Pin {
                path,
                output,
                width,
                height,
                x,
                y,
            } => self.start_import(
                Some(path),
                output,
                PinPlacement {
                    width,
                    height,
                    x,
                    y,
                },
                Some(reply),
            ),
            Request::CaptureHold {} => self.start_capture_hold(reply),
            Request::Status {} => {
                let status = self.clipboard.status();
                respond(
                    Some(reply),
                    Ok(json!({"state":"idle", "pin_count":self.ids.len(),
                    "pins":self.ids.iter().map(ToString::to_string).collect::<Vec<_>>(),
                    "hidden":self.visibility.hidden(), "inactive":self.inactive, "importing":self.import.is_some() || self.presentation.is_some(),
                    "global_shortcuts":self.shortcuts.count(),
                    "pin_service":{"usable":!self.pins.is_finished()},
                    "clipboard":{"state":format!("{:?}",status.lifecycle),"backend":format!("{:?}",status.backend),"last_failure":status.last_failure.map(|f|format!("{f:?}"))},
                    "image_memory":{"in_use_bytes":self.budget.in_use(),"limit_bytes":self.budget.limit(),"high_water_bytes":self.budget.high_water()},"last_error":self.shortcut_error.as_ref().or(self.last_error.as_ref())})),
                );
                Ok(())
            }
            Request::Interactive {} => self
                .pins
                .restore_interaction(Duration::from_secs(1))
                .map_err(message)
                .map(|restored| {
                    respond(Some(reply), Ok(json!({"restored":restored})));
                }),
            Request::Quit {} => {
                self.quit = true;
                respond(Some(reply), Ok(json!({"stopping":true})));
                Ok(())
            }
            request => self.start_control(&request, Some(reply)),
        };
        if let Err(error) = result {
            respond(Some(stream), Err(error));
        }
    }

    fn start_import(
        &mut self,
        path: Option<std::path::PathBuf>,
        output: Option<String>,
        placement: PinPlacement,
        reply: Option<UnixStream>,
    ) -> Result<(), String> {
        placement.validate()?;
        if self.should_hide() {
            return Err("pins are hidden or capture exclusion is active".into());
        }
        if self.import.is_some() || self.presentation.is_some() || self.control.is_some() {
            return Err("another pin operation is still pending".into());
        }
        if self.ids.len() >= self.config.pin.maximum_count {
            return Err("maximum pin count reached".into());
        }
        let config = self.config.clone();
        let budget = self.budget.clone();
        let job = Job::spawn("rolling-pin-import", self.wake.clone(), move |cancel| {
            // Keep private clipboard staging alive only through decoding.
            let staging;
            let path = if let Some(path) = path {
                path
            } else {
                let paths = RuntimePaths::discover().map_err(message)?;
                let file = tempfile::NamedTempFile::new_in(paths.socket_dir()).map_err(message)?;
                let (mut out, guard) = file.into_parts();
                staging = guard;
                crate::clipboard::write_image(
                    &mut out,
                    config
                        .limits
                        .maximum_image_memory_bytes()
                        .min(1024 * 1024 * 1024),
                    &staging,
                )?;
                staging.to_path_buf()
            };
            load_image_cancellable(&path, &config, &budget, cancel).map_err(message)
        })?;
        self.import = Some(Import {
            reply,
            output,
            placement,
            job,
        });
        Ok(())
    }

    fn start_control(
        &mut self,
        request: &Request,
        reply: Option<UnixStream>,
    ) -> Result<(), String> {
        if self.control.is_some() {
            return Err("another control operation is still pending".into());
        }
        let (ack, result, config, remaining) = match request {
            Request::Close { id } => {
                let id = PinId::from_uuid(*id);
                if !self.ids.contains(&id) {
                    return Err("pin not found".into());
                }
                self.issue_remove(id)?;
                (Ack::Remove(id), json!({"closed":id}), None, VecDeque::new())
            }
            Request::CloseAll {} => {
                self.cancel_image_work("pins were closed")?;
                let mut ids: VecDeque<_> = self.ids.iter().copied().collect();
                let Some(first) = ids.pop_front() else {
                    respond(reply, Ok(json!({"pin_count":0})));
                    return Ok(());
                };
                self.issue_remove(first)?;
                (Ack::Remove(first), json!({"pin_count":0}), None, ids)
            }
            Request::Hide {} | Request::Show {} | Request::ToggleVisibility {} => {
                let hide = matches!(request, Request::Hide {})
                    || (matches!(request, Request::ToggleVisibility {}) && !self.manual_hidden);
                if !hide && self.inactive {
                    return Err("session is locked or suspending".into());
                }
                if hide {
                    self.cancel_image_work("pins were hidden")?;
                }
                let previous = self.manual_hidden;
                self.manual_hidden = hide;
                if let Err(error) = self.request_visibility() {
                    self.manual_hidden = previous;
                    return Err(error);
                }
                let effective = self.should_hide();
                if self.visibility.hidden() == effective && self.visibility_deadline.is_none() {
                    respond(reply, Ok(json!({"hidden":effective})));
                    return Ok(());
                }
                (
                    Ack::Visibility(effective),
                    json!({"hidden":effective}),
                    None,
                    VecDeque::new(),
                )
            }
            Request::Reload {} => {
                let config = self.loader.load().map_err(message)?.config;
                self.register(&config.global_shortcuts)?;
                if let Err(error) = self.pins.try_update_config(config.clone()) {
                    self.restore_shortcuts();
                    return Err(message(error));
                }
                (
                    Ack::Config,
                    json!({"reloaded":true}),
                    Some(config),
                    VecDeque::new(),
                )
            }
            _ => return Err("unsupported control request".into()),
        };
        self.control = Some(Control {
            reply,
            ack,
            result,
            config,
            remaining,
            deadline: Instant::now() + ACK_TIMEOUT,
        });
        Ok(())
    }

    fn should_hide(&self) -> bool {
        self.manual_hidden || self.inactive || !self.capture_holds.is_empty()
    }

    fn start_capture_hold(&mut self, reply: UnixStream) -> Result<(), String> {
        self.capture_holds.insert(reply)?;
        let result = self
            .cancel_image_work("capture exclusion is active")
            .and_then(|()| self.request_visibility());
        if let Err(error) = result {
            self.capture_holds.rollback_last();
            return Err(error);
        }
        if self.visibility.hidden()
            && self.visibility_deadline.is_none()
            && self.capture_holds.acknowledge_hidden()
        {
            self.request_visibility()?;
        }
        Ok(())
    }

    fn request_visibility(&mut self) -> Result<(), String> {
        let hide = self.should_hide();
        // A new policy can supersede an outstanding manual visibility request.
        // Never let an old compositor ack publish an obsolete hidden result.
        if self
            .control
            .as_ref()
            .is_some_and(|control| matches!(control.ack, Ack::Visibility(target) if target != hide))
        {
            let control = self.control.take().expect("superseded visibility control");
            respond(
                control.reply,
                Err("pin visibility changed before acknowledgement".into()),
            );
        }
        if self.visibility.next_request(hide).is_none() {
            return Ok(());
        }
        if hide {
            self.pins.try_hide_all()
        } else {
            self.pins.try_show_all()
        }
        .map_err(message)?;
        self.visibility_deadline = Some(Instant::now() + ACK_TIMEOUT);
        self.visibility.requested(hide);
        Ok(())
    }

    fn issue_remove(&mut self, id: PinId) -> Result<(), String> {
        if self.removing.insert(id) {
            self.pins.try_remove(id).map_err(message)?;
        }
        Ok(())
    }

    fn cancel_image_work(&mut self, reason: &str) -> Result<(), String> {
        if let Some(import) = &self.import {
            import.job.cancel();
        }
        if let Some(destination) = &self.destination {
            destination.job.cancel();
        }
        if let Some(presentation) = self.presentation.take() {
            self.issue_remove(presentation.id)?;
            respond(presentation.reply, Err(reason.into()));
        }
        // A lifecycle transition supersedes a pending explicit show.
        if self.inactive
            && self
                .control
                .as_ref()
                .is_some_and(|c| matches!(c.ack, Ack::Visibility(false)))
        {
            let control = self.control.take().expect("checked pending show");
            respond(control.reply, Err(reason.into()));
        }
        Ok(())
    }

    fn complete_jobs(&mut self) {
        if let Some(result) = self.import.as_mut().and_then(|import| import.job.poll()) {
            let import = self.import.take().expect("completed import");
            let result = if import.job.cancelled() || self.should_hide() || self.quit {
                Err("image import cancelled".into())
            } else {
                result
            };
            let presented = result.and_then(|(image, memory)| {
                let outputs = self.pins.outputs(Duration::from_secs(1)).map_err(message)?;
                let output = match import.output {
                    Some(name) => outputs
                        .iter()
                        .find(|o| o.stable_id == name)
                        .ok_or_else(|| format!("output {name} is unavailable"))?,
                    None => outputs.first().ok_or("no outputs available")?,
                };
                let pin = import.placement.create_pin(
                    (image.width(), image.height()),
                    output,
                    &outputs,
                    &self.config,
                )?;
                let id = pin.id();
                self.pins
                    .try_add_budgeted(pin, Arc::new(image), memory)
                    .map_err(message)?;
                Ok(id)
            });
            match presented {
                Ok(id) => {
                    self.presentation = Some(Presentation {
                        reply: import.reply,
                        id,
                        deadline: Instant::now() + ACK_TIMEOUT,
                    });
                }
                Err(error) => {
                    if import.reply.is_none() {
                        self.record(Err(error));
                    } else {
                        respond(import.reply, Err(error));
                    }
                }
            }
        }
        if let Some(result) = self.destination.as_mut().and_then(|job| job.job.poll()) {
            let destination = self.destination.take().expect("completed destination");
            let result = if destination.job.cancelled() || self.inactive || self.quit {
                Err("pin destination cancelled".into())
            } else {
                result
            };
            let result = result.and_then(|result| match result {
                DestinationResult::Copy(png) => {
                    if self.clipboard.status().backend == Some(ClipboardBackend::CoreDataDevice) {
                        let (id, serial) = destination
                            .core_copy
                            .ok_or("no input serial for clipboard copy")?;
                        let request = self
                            .clipboard
                            .prepare_core_png_budgeted(png.bytes, png.memory)
                            .map_err(message)?;
                        self.pins
                            .try_claim_core_clipboard(id, serial, request)
                            .map_err(message)
                    } else {
                        self.clipboard
                            .claim_png_budgeted(png.bytes, png.memory)
                            .map_err(message)?;
                        if let Some((_, serial)) = destination.core_copy {
                            self.pins
                                .try_discard_core_clipboard(serial)
                                .map_err(message)?;
                        }
                        Ok(())
                    }
                }
                DestinationResult::Save(prepared) => {
                    prepared.publish().map(|_| ()).map_err(message)
                }
            });
            if result.is_err()
                && let Some((_, serial)) = destination.core_copy
            {
                let _ = self.pins.try_discard_core_clipboard(serial);
            }
            self.record(result);
        }
    }

    fn check_deadlines(&mut self) -> Result<(), String> {
        let now = Instant::now();
        if self
            .import
            .as_ref()
            .is_some_and(|job| job.job.expired(JOB_TIMEOUT))
            || self
                .destination
                .as_ref()
                .is_some_and(|job| job.job.expired(JOB_TIMEOUT))
        {
            return Err("image worker exceeded its bounded deadline".into());
        }
        if self.control.as_ref().is_some_and(|c| now >= c.deadline)
            || self
                .visibility_deadline
                .is_some_and(|deadline| now >= deadline)
        {
            // Applied state is unknown. Stop rather than retain a stale config or visibility policy.
            return Err("pin control acknowledgement timed out".into());
        }
        if self
            .presentation
            .as_ref()
            .is_some_and(|p| now >= p.deadline)
        {
            let presentation = self.presentation.take().expect("expired presentation");
            self.issue_remove(presentation.id)?;
            respond(
                presentation.reply,
                Err("pin's first frame timed out".into()),
            );
        }
        Ok(())
    }

    fn drain(&mut self) -> Result<(), String> {
        for _ in 0..128 {
            let Some(event) = self.pins.try_next_event().map_err(message)? else {
                break;
            };
            self.event(event)?;
        }
        while let Some(event) = self.clipboard.try_event() {
            match event {
                ClipboardEvent::Failure { failure, .. } => {
                    self.record(Err(format!("clipboard operation failed: {failure:?}")));
                }
                ClipboardEvent::Stopped => self.record(Err("clipboard service stopped".into())),
                _ => {}
            }
        }
        Ok(())
    }

    fn visibility_changed(&mut self, hidden: bool) -> Result<(), String> {
        if !self.visibility.acknowledge(hidden) {
            return Ok(());
        }
        self.visibility_deadline = None;
        self.request_visibility()?;
        if self.visibility_deadline.is_none() {
            if self.control.as_ref().is_some_and(
                |control| matches!(control.ack, Ack::Visibility(target) if target == hidden),
            ) {
                let control = self
                    .control
                    .take()
                    .expect("acknowledged visibility control");
                respond(control.reply, Ok(control.result));
            }
            if hidden && self.capture_holds.acknowledge_hidden() {
                self.request_visibility()?;
            }
        }
        Ok(())
    }

    fn event(&mut self, event: PinSurfaceEvent) -> Result<(), String> {
        if let PinSurfaceEvent::VisibilityChanged { hidden } = &event {
            return self.visibility_changed(*hidden);
        }
        // Only matching errors may fail a request. Explicit add failures already
        // rolled back their model/surfaces; never enqueue a second removal.
        if let Some(error) = self
            .presentation
            .as_ref()
            .and_then(|p| Ack::Add(p.id).failure(&event))
        {
            let presentation = self.presentation.take().expect("matched presentation");
            respond(presentation.reply, Err(error));
        }
        if let Some(error) = self.control.as_ref().and_then(|c| c.ack.failure(&event)) {
            let control = self.control.take().expect("matched control");
            if control.config.is_some() {
                self.restore_shortcuts();
            }
            respond(control.reply, Err(error));
        }
        if self.control.as_ref().is_some_and(|c| c.ack.matches(&event)) {
            let mut control = self.control.take().expect("matched control");
            if let Some(next) = control.remaining.pop_front() {
                self.issue_remove(next)?;
                control.ack = Ack::Remove(next);
                self.control = Some(control);
            } else {
                if let Some(config) = control.config {
                    self.config = config;
                    self.shortcut_error = None;
                }
                respond(control.reply, Ok(control.result));
            }
        }
        match event {
            PinSurfaceEvent::Added { pin_id } => {
                self.ids.insert(pin_id);
                if self.presentation.as_ref().is_some_and(|p| p.id == pin_id) {
                    let presentation = self.presentation.take().expect("matched first frame");
                    if !respond(presentation.reply, Ok(json!({"pin_id":pin_id}))) {
                        self.issue_remove(pin_id)?;
                    }
                }
            }
            PinSurfaceEvent::Removed { pin_id } => {
                self.ids.remove(&pin_id);
                self.removing.remove(&pin_id);
            }
            PinSurfaceEvent::CloseRequested { pin_id } => {
                self.issue_remove(pin_id)?;
            }
            PinSurfaceEvent::CopyRequested {
                pin_id,
                source,
                source_memory,
                core_copy_request_id,
            } => {
                let core_copy = core_copy_request_id.map(|serial| (pin_id, serial));
                if self.inactive || self.destination.is_some() {
                    if let Some((_, serial)) = core_copy {
                        self.pins
                            .try_discard_core_clipboard(serial)
                            .map_err(message)?;
                    }
                    return Ok(());
                }
                let budget = self.budget.clone();
                let result = Job::spawn("rolling-pin-copy", self.wake.clone(), move |cancel| {
                    let _source_memory = source_memory;
                    encode_copy(&source, &budget, cancel).map(DestinationResult::Copy)
                });
                match result {
                    Ok(job) => self.destination = Some(Destination { job, core_copy }),
                    Err(error) => {
                        if let Some((_, serial)) = core_copy {
                            let _ = self.pins.try_discard_core_clipboard(serial);
                        }
                        self.record(Err(error));
                    }
                }
            }
            PinSurfaceEvent::SaveRequested {
                source,
                source_memory,
                ..
            } => {
                if self.inactive || self.destination.is_some() {
                    return Ok(());
                }
                let budget = self.budget.clone();
                let config = self.config.save.clone();
                let result = Job::spawn("rolling-pin-save", self.wake.clone(), move |cancel| {
                    let _source_memory = source_memory;
                    let _png_memory = budget
                        .try_reserve(
                            stored_png_encoded_bytes(source.width(), source.height())
                                .map_err(message)?,
                        )
                        .map_err(message)?;
                    let bytes = encode_png_cancellable(&source, cancel).map_err(message)?;
                    let target = SaveTarget::from_config(
                        &config,
                        &XdgSaveRoots::discover().map_err(message)?,
                        SaveTimestamp::now_utc().map_err(message)?,
                    )
                    .map_err(message)?;
                    target
                        .stage_cancellable(&bytes, cancel)
                        .map(DestinationResult::Save)
                        .map_err(message)
                });
                match result {
                    Ok(job) => {
                        self.destination = Some(Destination {
                            job,
                            core_copy: None,
                        });
                    }
                    Err(error) => self.record(Err(error)),
                }
            }
            PinSurfaceEvent::Disconnected { reason } => return Err(reason),
            PinSurfaceEvent::Stopped => return Err("pin presenter stopped".into()),
            PinSurfaceEvent::CommandFailed {
                pin_id,
                operation,
                reason,
            } => {
                if operation == "remove"
                    && let Some(id) = pin_id
                {
                    self.removing.remove(&id);
                }
                self.record(Err(reason));
            }
            PinSurfaceEvent::VisibilityChanged { .. }
            | PinSurfaceEvent::ConfigurationUpdated
            | PinSurfaceEvent::PresentationChanged { .. } => {}
        }
        Ok(())
    }

    fn record(&mut self, result: Result<(), String>) {
        if let Err(error) = result {
            eprintln!("rolling-pind: {error}");
            self.last_error = Some(error);
        }
    }
}

fn respond(reply: Option<UnixStream>, result: Result<Value, String>) -> bool {
    reply.is_none_or(|mut reply| write_frame(&mut reply, &Response::from_result(result)).is_ok())
}
fn message(error: impl std::fmt::Display) -> String {
    error.to_string()
}
