//! Thread-owned Wayland and X11 presentation for independent screenshot pins.
//!
//! This module deliberately owns a separate display connection. Commands and
//! events cross the thread boundary through bounded queues; immutable source
//! images are shared with `Arc` and are never modified during presentation.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    fs,
    fs::{File, OpenOptions},
    io::{self, Read, Write},
    os::fd::OwnedFd,
    os::unix::net::UnixStream,
    os::unix::{
        ffi::OsStrExt,
        fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    },
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc::{self, Receiver, SyncSender, TryRecvError, TrySendError},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use ovenling_crossplatform::clipboard::{
    ClipboardFailure, CoreClipboardConnection, CoreClipboardRequest,
};
use ovenling_wayland::{
    DiscoveryError, WaylandSetupWatchdog, WaylandSetupWatchdogError, WaylandSetupWatchdogOutcome,
    connect_wayland_to_env_cancellable,
};
use rolling_pin_core::restore::{self, Handle};
use rolling_pin_core::{
    Config, CoreError, EventNotifier, GlobalLogical, ImageMemoryBudget, ImageMemoryReservation,
    OutputGeometry, Pin, PinId, PinStore, Point, stored_png_encoded_bytes,
};
use rolling_pin_menu::{Action as HoverControl, Page, Painter};
use rolling_pin_render::{Image, PngError, encode_png_cancellable};
use rustix::{
    event::{PollFd, PollFlags, poll},
    fs::{OFlags, fcntl_getfl, fcntl_setfl, sendfile},
    io::Errno,
    time::Timespec,
};
use smithay_client_toolkit::{
    compositor::{CompositorHandler, CompositorState, FrameCallbackData, Region},
    data_device_manager::{
        DataDeviceManagerState, WritePipe,
        data_device::{DataDevice, DataDeviceHandler},
        data_offer::{DataOfferHandler, DragOffer},
        data_source::{DataSourceHandler, DragSource},
    },
    delegate_registry,
    output::{OutputHandler, OutputState},
    registry::{ProvidesRegistryState, RegistryState},
    registry_handlers,
    seat::{
        Capability, SeatHandler, SeatState,
        keyboard::{KeyEvent, KeyboardHandler, Keysym, Modifiers, RawModifiers},
        pointer::{
            AxisScroll, BTN_LEFT, BTN_RIGHT, CursorIcon, PointerEvent, PointerEventKind,
            PointerHandler, ThemeSpec, ThemedPointer,
        },
    },
    shell::{
        WaylandSurface,
        wlr_layer::{
            Anchor, KeyboardInteractivity, Layer, LayerShellHandler, LayerSurface,
            LayerSurfaceConfigure,
        },
    },
    shm::{
        Shm, ShmHandler,
        slot::{Buffer, Slot, SlotPool},
    },
    subcompositor::SubcompositorState,
};
use thiserror::Error;
use uuid::Uuid;
use wayland_client::{
    Connection, Dispatch, EventQueue, QueueHandle,
    backend::WaylandError,
    globals::registry_queue_init,
    protocol::{
        wl_callback, wl_data_device, wl_data_device_manager::DndAction, wl_data_source,
        wl_keyboard, wl_output, wl_pointer, wl_seat, wl_shm, wl_subsurface, wl_surface,
    },
};
use wayland_protocols::wp::viewporter::client::{
    wp_viewport::WpViewport, wp_viewporter::WpViewporter,
};

mod controls;
#[cfg(feature = "gnome")]
mod gnome;
mod gpu;
mod reference;
mod x11;
use controls::CropSelection;
use reference::{ReferenceView, ViewedImage};
#[cfg(test)]
mod reference_tests;
#[cfg(feature = "gnome")]
use gnome::{PinShell, PinShellSurface};
#[cfg(not(feature = "gnome"))]
type PinShell = smithay_client_toolkit::shell::wlr_layer::LayerShell;
#[cfg(not(feature = "gnome"))]
type PinShellSurface = LayerSurface;

const NAMESPACE: &str = "ing.ovenl.rolling_pin.pin";
const MENU_NAMESPACE: &str = "ing.ovenl.rolling_pin.pin_menu";
const COMMAND_CAPACITY: usize = 64;
const EVENT_CAPACITY: usize = 128;
const STARTUP_TIMEOUT: Duration = Duration::from_secs(5);
const CONTEXT_MENU_LOGICAL_WIDTH: f64 = rolling_pin_menu::WIDTH as f64;

const SMOOTH_SCROLL_LOGICAL_PER_STEP: f64 = 15.0;
const PAINT_CANCELLATION_TILE_PIXELS: usize = 4 * 1024;
const PAINT_CANCELLATION_TILE_PIXELS_U32: u32 = 4 * 1024;
const PIN_BORDER_RGB: [u8; 3] = [112, 158, 230];
const PIN_BORDER_LOGICAL_PIXELS: u32 = 2;
const PIN_BUFFER_COUNT: usize = 2;
const PIN_TRANSPARENT_POOL_BYTES: usize = 64;
const MAX_PENDING_CORE_COPY_REQUESTS: usize = 16;
const MAX_INPUT_REGION_RECTANGLES: usize = 256;
const PIN_BORDER_INPUT_RECTANGLE_BUDGET: usize = 4;
const INPUT_REGION_ALPHA_RECTANGLE_BUDGET: usize =
    MAX_INPUT_REGION_RECTANGLES - PIN_BORDER_INPUT_RECTANGLE_BUDGET;
const INPUT_REGION_DILATION_LOGICAL: i32 = 1;
const PIN_DRAG_PNG_MIME_TYPE: &str = "image/png";
const PIN_DRAG_URI_MIME_TYPE: &str = "text/uri-list";
const PIN_DRAG_TRANSFER_CAPACITY: usize = 4;
const PIN_DRAG_TRANSFER_TIMEOUT: Duration = Duration::from_secs(5);
const PIN_DRAG_TRANSFER_POLL_INTERVAL: Duration = Duration::from_millis(50);

/// Commands accepted by the pin presentation thread.
#[derive(Debug)]
enum PinSurfaceCommand {
    Outputs {
        reply: SyncSender<Vec<OutputGeometry>>,
    },
    Add {
        pin: Pin,
        source: Arc<Image>,
        source_memory: ImageMemoryReservation,
    },
    Remove {
        pin_id: PinId,
    },
    HideAll,
    ShowAll,
    UpdateConfig {
        config: Box<Config>,
    },
    ClaimCoreClipboard {
        pin_id: PinId,
        copy_request_id: u64,
        request: CoreClipboardRequest,
    },
    RestoreInteraction {
        reply: SyncSender<Result<u32, String>>,
    },
    Shutdown,
}

/// Events emitted by the pin presentation thread.
#[derive(Debug, Clone)]
pub enum PinSurfaceEvent {
    /// The compositor configured the surface, accepted its first buffer, and
    /// delivered the corresponding frame callback.
    Added {
        pin_id: PinId,
    },
    Removed {
        pin_id: PinId,
    },
    /// For `hidden: true`, the compositor has processed every preceding pin
    /// unmap before this event is emitted.
    VisibilityChanged {
        hidden: bool,
    },
    ConfigurationUpdated,
    PresentationChanged {
        pin_id: PinId,
        scale: f64,
        opacity: f64,
    },
    CopyRequested {
        pin_id: PinId,
        source: Arc<Image>,
        source_memory: ImageMemoryReservation,
        core_copy_request_id: Option<u64>,
    },
    SaveRequested {
        pin_id: PinId,
        source: Arc<Image>,
        source_memory: ImageMemoryReservation,
    },
    CloseRequested {
        pin_id: PinId,
    },
    CommandFailed {
        pin_id: Option<PinId>,
        operation: &'static str,
        reason: String,
    },
    Disconnected {
        reason: String,
    },
    Stopped,
}

/// Failure to start, command, or join the pin presentation thread.
#[derive(Debug, Error)]
pub enum PinSurfaceManagerError {
    #[error("pin manager configuration is invalid: {0}")]
    Configuration(#[from] CoreError),
    #[error("could not spawn the pin presentation thread: {0}")]
    Spawn(#[source] io::Error),
    #[error("pin presentation startup failed: {reason}")]
    Startup { reason: String },
    #[error("pin presentation startup timed out")]
    StartupTimeout,
    #[error("the bounded pin command queue is full")]
    CommandQueueFull,
    #[error("the pin presentation command timed out")]
    CommandTimeout,
    #[error("the pin presentation command failed: {reason}")]
    CommandFailed { reason: String },
    #[error("the pin presentation thread is disconnected")]
    Disconnected,
    #[error("the pin presentation thread panicked")]
    ThreadPanicked,
    #[error("the pin presentation thread stopped with an error: {reason}")]
    ThreadFailed { reason: String },
}

#[derive(Debug, Clone, Error, PartialEq, Eq)]
enum PinStartupFailure {
    #[error("pin presentation startup timed out")]
    Timeout,
    #[error("pin presentation startup was cancelled")]
    Cancelled,
    #[error("{0}")]
    Failed(String),
}

/// Owner of the bounded command/event API and its Wayland thread.
#[derive(Debug)]
pub struct PinSurfaceManager {
    commands: SyncSender<PinSurfaceCommand>,
    events: Receiver<PinSurfaceEvent>,
    wake: Arc<UnixStream>,
    core_copy_correlations: Arc<Mutex<CoreCopyCorrelations<CoreCopyTrigger>>>,
    stop: Arc<AtomicBool>,
    pending_draw_invalidations: Arc<AtomicUsize>,
    completion_published: Arc<AtomicBool>,
    memory_budget: ImageMemoryBudget,
    thread: Option<JoinHandle<Result<(), String>>>,
}

impl PinSurfaceManager {
    /// Returns the presenter's current outputs without a capture connection.
    ///
    /// # Errors
    /// Returns an error if the command cannot be queued, the presenter disconnects,
    /// or no reply arrives before the timeout.
    pub fn outputs(
        &self,
        timeout: Duration,
    ) -> Result<Vec<OutputGeometry>, PinSurfaceManagerError> {
        let (reply, response) = mpsc::sync_channel(1);
        self.try_command(PinSurfaceCommand::Outputs { reply })?;
        response.recv_timeout(timeout).map_err(|error| match error {
            mpsc::RecvTimeoutError::Timeout => PinSurfaceManagerError::CommandTimeout,
            mpsc::RecvTimeoutError::Disconnected => PinSurfaceManagerError::Disconnected,
        })
    }
    /// Returns whether the presentation worker has already exited.
    ///
    /// This is an authoritative thread-liveness check and does not consume the
    /// pending terminal event or join result.
    #[must_use]
    pub fn is_finished(&self) -> bool {
        self.completion_published.load(Ordering::Acquire)
            || self.thread.as_ref().is_none_or(JoinHandle::is_finished)
    }

    /// Starts the bounded pin presentation worker and completes initial Wayland
    /// output discovery before returning.
    ///
    /// # Errors
    ///
    /// Returns an error for invalid configuration, connection/startup failure,
    /// startup timeout, or a worker panic during startup.
    pub fn spawn(config: Config) -> Result<Self, PinSurfaceManagerError> {
        let memory_budget = ImageMemoryBudget::new(config.limits.maximum_image_memory_bytes());
        Self::spawn_with_budget(config, memory_budget)
    }

    /// Starts pin presentation against a process-wide image-payload budget.
    ///
    /// # Errors
    ///
    /// Returns an error for invalid configuration, connection/startup failure,
    /// startup timeout, or a worker panic during startup.
    pub fn spawn_with_budget(
        config: Config,
        memory_budget: ImageMemoryBudget,
    ) -> Result<Self, PinSurfaceManagerError> {
        Self::spawn_with_budget_and_notifier(config, memory_budget, EventNotifier::default())
    }

    /// Starts pin presentation and wakes `owner_wake` after each event is
    /// successfully published by the presentation thread.
    ///
    /// # Errors
    ///
    /// Returns an error for invalid configuration, connection/startup failure,
    /// startup timeout, or a worker panic during startup.
    pub fn spawn_with_budget_and_notifier(
        config: Config,
        memory_budget: ImageMemoryBudget,
        owner_wake: EventNotifier,
    ) -> Result<Self, PinSurfaceManagerError> {
        config.validate()?;
        let (commands_tx, commands_rx) = mpsc::sync_channel(COMMAND_CAPACITY);
        let (events_tx, events_rx) = mpsc::sync_channel(EVENT_CAPACITY);
        let events_tx = PinEventSender {
            sender: events_tx,
            owner_wake: owner_wake.clone(),
        };
        let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<(), PinStartupFailure>>(1);
        let (wake_reader, wake_writer) =
            UnixStream::pair().map_err(PinSurfaceManagerError::Spawn)?;
        wake_reader
            .set_nonblocking(true)
            .map_err(PinSurfaceManagerError::Spawn)?;
        wake_writer
            .set_nonblocking(true)
            .map_err(PinSurfaceManagerError::Spawn)?;
        let wake = Arc::new(wake_writer);
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = Arc::clone(&stop);
        let pending_draw_invalidations = Arc::new(AtomicUsize::new(0));
        let completion_published = Arc::new(AtomicBool::new(false));
        let thread_completion_published = Arc::clone(&completion_published);
        let thread_pending_draw_invalidations = Arc::clone(&pending_draw_invalidations);
        let thread_memory_budget = memory_budget.clone();
        let core_copy_correlations = Arc::new(Mutex::new(CoreCopyCorrelations::default()));
        let thread_core_copy_correlations = Arc::clone(&core_copy_correlations);
        let thread = thread::Builder::new()
            .name("rolling-pin-pins".to_owned())
            .spawn(move || {
                let _completion_wake = PinCompletionWake {
                    published: thread_completion_published,
                    owner_wake,
                };
                pin_thread_main(
                    &config,
                    commands_rx,
                    events_tx,
                    &ready_tx,
                    &wake_reader,
                    thread_stop,
                    thread_pending_draw_invalidations,
                    thread_memory_budget,
                    thread_core_copy_correlations,
                )
            })
            .map_err(PinSurfaceManagerError::Spawn)?;

        match ready_rx.recv_timeout(STARTUP_TIMEOUT) {
            Ok(Ok(())) => Ok(Self {
                commands: commands_tx,
                events: events_rx,
                wake,
                core_copy_correlations,
                stop,
                pending_draw_invalidations,
                completion_published,
                memory_budget,
                thread: Some(thread),
            }),
            Ok(Err(PinStartupFailure::Timeout)) => {
                let _ = thread.join();
                Err(PinSurfaceManagerError::StartupTimeout)
            }
            Ok(Err(reason)) => {
                let _ = thread.join();
                Err(PinSurfaceManagerError::Startup {
                    reason: reason.to_string(),
                })
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                stop.store(true, Ordering::Release);
                wake_stream(&wake);
                let _ = thread.join();
                Err(PinSurfaceManagerError::StartupTimeout)
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                let result = thread.join();
                match result {
                    Ok(Err(reason)) => Err(PinSurfaceManagerError::Startup { reason }),
                    Ok(Ok(())) => Err(PinSurfaceManagerError::Disconnected),
                    Err(_) => Err(PinSurfaceManagerError::ThreadPanicked),
                }
            }
        }
    }

    /// Queues one immutable image for presentation.
    ///
    /// # Errors
    ///
    /// Returns an error if the bounded command queue is full or disconnected.
    pub fn try_add(&self, pin: Pin, source: Arc<Image>) -> Result<(), PinSurfaceManagerError> {
        let bytes = u64::try_from(source.allocation_bytes()).map_err(|_| {
            PinSurfaceManagerError::Configuration(CoreError::ResourceLimit {
                resource: "image_memory_bytes",
                required: u64::MAX,
                limit: self.memory_budget.limit(),
            })
        })?;
        let source_memory = self
            .memory_budget
            .try_reserve(bytes)
            .map_err(|error| PinSurfaceManagerError::Configuration(error.into()))?;
        self.try_add_budgeted(pin, source, source_memory)
    }

    /// Queues an immutable image whose allocation is already charged to the
    /// manager's process-wide budget.
    ///
    /// # Errors
    ///
    /// Returns an error for an invalid reservation or unavailable command queue.
    pub fn try_add_budgeted(
        &self,
        pin: Pin,
        source: Arc<Image>,
        source_memory: ImageMemoryReservation,
    ) -> Result<(), PinSurfaceManagerError> {
        let required = u64::try_from(source.allocation_bytes()).unwrap_or(u64::MAX);
        if !self.memory_budget.owns(&source_memory) {
            return Err(PinSurfaceManagerError::Configuration(
                CoreError::InvalidCommand("pin source belongs to a different image-memory budget"),
            ));
        }
        if source_memory.bytes() < required {
            return Err(PinSurfaceManagerError::Configuration(
                CoreError::ResourceLimit {
                    resource: "image_memory_bytes",
                    required,
                    limit: source_memory.bytes(),
                },
            ));
        }
        self.try_command(PinSurfaceCommand::Add {
            pin,
            source,
            source_memory,
        })
    }

    /// Queues removal of a pin.
    ///
    /// # Errors
    ///
    /// Returns an error if the bounded command queue is full or disconnected.
    pub fn try_remove(&self, pin_id: PinId) -> Result<(), PinSurfaceManagerError> {
        self.try_command(PinSurfaceCommand::Remove { pin_id })
    }

    /// Queues unmapping of every pin surface.
    ///
    /// # Errors
    ///
    /// Returns an error if the bounded command queue is full or disconnected.
    pub fn try_hide_all(&self) -> Result<(), PinSurfaceManagerError> {
        self.try_command(PinSurfaceCommand::HideAll)
    }

    /// Queues remapping of every retained pin.
    ///
    /// # Errors
    ///
    /// Returns an error if the bounded command queue is full or disconnected.
    pub fn try_show_all(&self) -> Result<(), PinSurfaceManagerError> {
        self.try_command(PinSurfaceCommand::ShowAll)
    }

    /// Applies reloaded allocation and presentation policy without changing
    /// any existing pin's current presentation.
    ///
    /// A reload that cannot account for every existing pin under the new
    /// limits is rejected through [`PinSurfaceEvent::CommandFailed`].
    ///
    /// # Errors
    ///
    /// Returns an error if the bounded command queue is full or disconnected.
    pub fn try_update_config(&self, config: Config) -> Result<(), PinSurfaceManagerError> {
        self.try_command(PinSurfaceCommand::UpdateConfig {
            config: Box::new(config),
        })
    }

    /// Restores pointer interaction for every pin made click-through through
    /// its context menu.
    ///
    /// Returns the number of pins whose input regions were restored. Calling
    /// this when every pin is already interactive succeeds with zero.
    ///
    /// # Errors
    ///
    /// Returns an error if the bounded command queue is unavailable, the
    /// presentation update fails, or the acknowledgement misses `timeout`.
    pub fn restore_interaction(&self, timeout: Duration) -> Result<u32, PinSurfaceManagerError> {
        let (reply, response) = mpsc::sync_channel(1);
        self.try_command(PinSurfaceCommand::RestoreInteraction { reply })?;
        match response.recv_timeout(timeout) {
            Ok(Ok(restored)) => Ok(restored),
            Ok(Err(reason)) => Err(PinSurfaceManagerError::CommandFailed { reason }),
            Err(mpsc::RecvTimeoutError::Timeout) => Err(PinSurfaceManagerError::CommandTimeout),
            Err(mpsc::RecvTimeoutError::Disconnected) => Err(PinSurfaceManagerError::Disconnected),
        }
    }

    /// Activates a prepared core clipboard claim with the exact pointer
    /// release serial retained for `copy_request_id`.
    ///
    /// # Errors
    ///
    /// Returns an error if the bounded command queue is full or disconnected.
    pub fn try_claim_core_clipboard(
        &self,
        pin_id: PinId,
        copy_request_id: u64,
        request: CoreClipboardRequest,
    ) -> Result<(), PinSurfaceManagerError> {
        let command = PinSurfaceCommand::ClaimCoreClipboard {
            pin_id,
            copy_request_id,
            request,
        };
        match self.commands.try_send(command) {
            Ok(()) => {
                wake_stream(&self.wake);
                Ok(())
            }
            Err(TrySendError::Full(command)) => {
                self.reject_unqueued_core_claim(command);
                Err(PinSurfaceManagerError::CommandQueueFull)
            }
            Err(TrySendError::Disconnected(command)) => {
                self.reject_unqueued_core_claim(command);
                Err(PinSurfaceManagerError::Disconnected)
            }
        }
    }

    /// Discards an unused one-shot core clipboard serial correlation.
    ///
    /// # Errors
    ///
    /// Returns an error if the bounded command queue is full or disconnected.
    pub fn try_discard_core_clipboard(
        &self,
        copy_request_id: u64,
    ) -> Result<(), PinSurfaceManagerError> {
        lock_core_copy_correlations(&self.core_copy_correlations).discard(copy_request_id);
        Ok(())
    }

    /// Polls one manager event without waiting.
    ///
    /// # Errors
    ///
    /// Returns an error if the presentation thread disconnected.
    pub fn try_next_event(&self) -> Result<Option<PinSurfaceEvent>, PinSurfaceManagerError> {
        match self.events.try_recv() {
            Ok(event) => Ok(Some(event)),
            Err(TryRecvError::Empty) => Ok(None),
            Err(TryRecvError::Disconnected) => Err(PinSurfaceManagerError::Disconnected),
        }
    }

    /// Waits up to `timeout` for one manager event.
    ///
    /// # Errors
    ///
    /// Returns an error if the presentation thread disconnected.
    pub fn recv_event_timeout(
        &self,
        timeout: Duration,
    ) -> Result<Option<PinSurfaceEvent>, PinSurfaceManagerError> {
        match self.events.recv_timeout(timeout) {
            Ok(event) => Ok(Some(event)),
            Err(mpsc::RecvTimeoutError::Timeout) => Ok(None),
            Err(mpsc::RecvTimeoutError::Disconnected) => Err(PinSurfaceManagerError::Disconnected),
        }
    }

    /// Requests teardown and joins the presentation thread.
    ///
    /// # Errors
    ///
    /// Returns an error if the worker failed or panicked during teardown.
    pub fn shutdown(mut self) -> Result<(), PinSurfaceManagerError> {
        self.signal_shutdown();
        self.join_thread()
    }

    fn try_command(&self, command: PinSurfaceCommand) -> Result<(), PinSurfaceManagerError> {
        let invalidates_draw = matches!(
            &command,
            PinSurfaceCommand::Remove { .. } | PinSurfaceCommand::HideAll
        );
        if invalidates_draw {
            self.pending_draw_invalidations
                .fetch_add(1, Ordering::AcqRel);
        }
        match self.commands.try_send(command) {
            Ok(()) => {
                wake_stream(&self.wake);
                Ok(())
            }
            Err(TrySendError::Full(_)) => {
                if invalidates_draw {
                    self.pending_draw_invalidations
                        .fetch_sub(1, Ordering::AcqRel);
                }
                Err(PinSurfaceManagerError::CommandQueueFull)
            }
            Err(TrySendError::Disconnected(_)) => {
                if invalidates_draw {
                    self.pending_draw_invalidations
                        .fetch_sub(1, Ordering::AcqRel);
                }
                Err(PinSurfaceManagerError::Disconnected)
            }
        }
    }

    fn reject_unqueued_core_claim(&self, command: PinSurfaceCommand) {
        let PinSurfaceCommand::ClaimCoreClipboard {
            copy_request_id,
            request,
            ..
        } = command
        else {
            unreachable!("only core clipboard claims use the specialized queue path");
        };
        lock_core_copy_correlations(&self.core_copy_correlations).discard(copy_request_id);
        request.reject(ClipboardFailure::InvalidCoreClaim);
    }

    fn signal_shutdown(&self) {
        self.stop.store(true, Ordering::Release);
        let _ = self.commands.try_send(PinSurfaceCommand::Shutdown);
        wake_stream(&self.wake);
    }

    fn join_thread(&mut self) -> Result<(), PinSurfaceManagerError> {
        let Some(thread) = self.thread.take() else {
            return Ok(());
        };
        match thread.join() {
            Ok(Ok(())) => Ok(()),
            Ok(Err(reason)) => Err(PinSurfaceManagerError::ThreadFailed { reason }),
            Err(_) => Err(PinSurfaceManagerError::ThreadPanicked),
        }
    }
}

impl Drop for PinSurfaceManager {
    fn drop(&mut self) {
        self.signal_shutdown();
        let _ = self.join_thread();
    }
}

fn wake_stream(stream: &UnixStream) {
    let mut stream = stream;
    let _ = stream.write_all(&[1]);
}

#[derive(Debug, Clone, Copy)]
struct MenuRow {
    control: Option<HoverControl>,
    top: f64,
    height: f64,
}

fn menu_logical_height() -> f64 {
    f64::from(Page::Main.height())
}

fn reset_control_for_key(keysym: Keysym, control: bool) -> Option<HoverControl> {
    // XKB keysyms for the main-row and keypad zero keys.
    if !matches!(keysym.raw(), 0x0030 | 0xffb0) {
        return None;
    }
    Some(if control {
        HoverControl::ResetSize
    } else {
        HoverControl::ResetOpacity
    })
}

impl PinContextMenu {
    fn at(x: f64, y: f64, presentation_width: f64, presentation_height: f64) -> Option<Self> {
        if !x.is_finite()
            || !y.is_finite()
            || !presentation_width.is_finite()
            || !presentation_height.is_finite()
            || presentation_width <= 0.0
            || presentation_height <= 0.0
        {
            return None;
        }
        let width = CONTEXT_MENU_LOGICAL_WIDTH;
        let height = menu_logical_height();
        let left = x;
        let top = y;
        let mut menu = Self {
            left,
            top,
            width,
            height,
            page: Page::Main,
            main_height: height,
            hovered_control: None,
        };
        menu.hovered_control = menu.control_at(x, y);
        Some(menu)
    }

    fn contains(self, x: f64, y: f64) -> bool {
        x.is_finite()
            && y.is_finite()
            && x >= self.left
            && x < self.left + self.width
            && y >= self.top
            && y < self.top + self.height
    }

    fn rows(self) -> impl Iterator<Item = MenuRow> {
        let scale = self.height / f64::from(self.page.height());
        self.page
            .rows()
            .iter()
            .copied()
            .scan(self.top, move |top, control| {
                let height = f64::from(if control.is_some() {
                    rolling_pin_menu::ROW
                } else {
                    rolling_pin_menu::SEPARATOR
                }) * scale;
                let row = MenuRow {
                    control,
                    top: *top,
                    height,
                };
                *top += height;
                Some(row)
            })
    }

    fn control_at(self, x: f64, y: f64) -> Option<HoverControl> {
        if !self.contains(x, y) {
            return None;
        }
        self.rows()
            .find(|row| y >= row.top && y < row.top + row.height)
            .and_then(|row| row.control)
    }
}

#[derive(Debug, Clone)]
struct PinPayload {
    upload: gpu::Upload,
    source: Arc<Image>,
    source_memory: ImageMemoryReservation,
    context_menu: Option<PinContextMenu>,
    drag_file: Option<Arc<PinDragFile>>,
    clickthrough: bool,
    view: ReferenceView,
    crop: Option<CropSelection>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct PinContextMenu {
    left: f64,
    top: f64,
    width: f64,
    height: f64,
    hovered_control: Option<HoverControl>,
    page: Page,
    main_height: f64,
}

struct PinDragFile {
    path: PathBuf,
    uri_list: Box<[u8]>,
    encoded_bytes: u64,
    _memory: ImageMemoryReservation,
}

impl std::fmt::Debug for PinDragFile {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PinDragFile")
            .field("encoded_bytes", &self.encoded_bytes)
            .finish_non_exhaustive()
    }
}

impl PinDragFile {
    fn create(
        source: &Image,
        memory_budget: &ImageMemoryBudget,
        cancelled: &AtomicBool,
    ) -> Result<Arc<Self>, String> {
        let directory = pin_drag_runtime_directory()?;
        Self::create_in(&directory, source, memory_budget, cancelled)
    }

    fn create_in(
        directory: &Path,
        source: &Image,
        memory_budget: &ImageMemoryBudget,
        cancelled: &AtomicBool,
    ) -> Result<Arc<Self>, String> {
        let encoded_bytes = stored_png_encoded_bytes(source.width(), source.height())
            .map_err(|error| format!("could not size the pin drag PNG: {error}"))?;
        let memory = memory_budget
            .try_reserve(encoded_bytes)
            .map_err(|error| error.to_string())?;
        let encoded = encode_png_cancellable(source, cancelled).map_err(|error| match error {
            PngError::Cancelled => "pin file drag was cancelled while encoding".to_owned(),
            error => format!("could not encode the pin drag PNG: {error}"),
        })?;
        if u64::try_from(encoded.len()).ok() != Some(encoded_bytes) {
            return Err("pin drag PNG violated its exact-size contract".to_owned());
        }

        let path = directory.join(format!("rolling-pin-pin-{}.png", Uuid::new_v4()));
        let write_result = (|| {
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&path)
                .map_err(|error| format!("could not create the private pin drag file: {error}"))?;
            file.write_all(&encoded)
                .map_err(|error| format!("could not write the private pin drag file: {error}"))?;
            Ok::<(), String>(())
        })();
        if let Err(error) = write_result {
            let _ = fs::remove_file(&path);
            return Err(error);
        }
        drop(encoded);

        Ok(Arc::new(Self {
            uri_list: file_uri_list(&path)?.into_boxed_slice(),
            path,
            encoded_bytes,
            _memory: memory,
        }))
    }
}

impl Drop for PinDragFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
        if let Some(directory) = self.path.parent() {
            let _ = fs::remove_dir(directory);
        }
    }
}

fn pin_drag_runtime_directory() -> Result<PathBuf, String> {
    let runtime = crate::paths::RuntimePaths::discover().map_err(|error| error.to_string())?;
    runtime
        .ensure_socket_dir()
        .map_err(|error| error.to_string())?;
    let directory = runtime.socket_dir().join("drag");
    let mut builder = fs::DirBuilder::new();
    builder.mode(0o700);
    match builder.create(&directory) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => {
            return Err(format!(
                "could not create the private pin drag directory: {error}"
            ));
        }
    }
    let metadata = fs::symlink_metadata(&directory)
        .map_err(|error| format!("could not inspect the private pin drag directory: {error}"))?;
    if !metadata.file_type().is_dir()
        || metadata.file_type().is_symlink()
        || metadata.permissions().mode() & 0o077 != 0
    {
        return Err("the private pin drag directory is not a private real directory".to_owned());
    }
    Ok(directory)
}

fn file_uri_list(path: &Path) -> Result<Vec<u8>, String> {
    if !path.is_absolute() {
        return Err("pin drag file path is not absolute".to_owned());
    }
    let mut uri = b"file://".to_vec();
    for byte in path.as_os_str().as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'/' | b'-' | b'_' | b'.' | b'~') {
            uri.push(*byte);
        } else {
            const HEX: &[u8; 16] = b"0123456789ABCDEF";
            uri.push(b'%');
            uri.push(HEX[usize::from(byte >> 4)]);
            uri.push(HEX[usize::from(byte & 0x0f)]);
        }
    }
    uri.extend_from_slice(b"\r\n");
    Ok(uri)
}

#[derive(Debug, Clone, Copy)]
enum PinDragTransferKind {
    Png,
    UriList,
}

struct PinDragWriteJob {
    pin_id: PinId,
    file: Arc<PinDragFile>,
    kind: PinDragTransferKind,
    fd: OwnedFd,
}

impl std::fmt::Debug for PinDragWriteJob {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PinDragWriteJob")
            .field("pin_id", &self.pin_id)
            .field("kind", &self.kind)
            .field("encoded_bytes", &self.file.encoded_bytes)
            .finish_non_exhaustive()
    }
}

#[derive(Debug)]
enum PinDragWriterCommand {
    Write(PinDragWriteJob),
    Shutdown,
}

#[derive(Debug)]
struct PinDragWriter {
    commands: SyncSender<PinDragWriterCommand>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl PinDragWriter {
    fn spawn(events: PinEventSender) -> Result<Self, PinStartupFailure> {
        let (commands, receiver) = mpsc::sync_channel(PIN_DRAG_TRANSFER_CAPACITY);
        let stop = Arc::new(AtomicBool::new(false));
        let worker_stop = Arc::clone(&stop);
        let thread = thread::Builder::new()
            .name("rolling-pin-pin-drag-writer".to_owned())
            .spawn(move || pin_drag_writer_loop(&receiver, &events, &worker_stop))
            .map_err(|error| {
                PinStartupFailure::Failed(format!("could not spawn the pin drag writer: {error}"))
            })?;
        Ok(Self {
            commands,
            stop,
            thread: Some(thread),
        })
    }

    fn try_write(&self, job: PinDragWriteJob) -> Result<(), String> {
        self.commands
            .try_send(PinDragWriterCommand::Write(job))
            .map_err(|error| match error {
                TrySendError::Full(_) => "the pin drag transfer queue is full".to_owned(),
                TrySendError::Disconnected(_) => "the pin drag transfer writer stopped".to_owned(),
            })
    }

    fn shutdown(&mut self) {
        self.stop.store(true, Ordering::Release);
        let _ = self.commands.try_send(PinDragWriterCommand::Shutdown);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for PinDragWriter {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn pin_drag_writer_loop(
    receiver: &Receiver<PinDragWriterCommand>,
    events: &PinEventSender,
    stop: &AtomicBool,
) {
    while !stop.load(Ordering::Acquire) {
        let Ok(command) = receiver.recv() else {
            break;
        };
        match command {
            PinDragWriterCommand::Write(job) => {
                let pin_id = job.pin_id;
                if let Err(reason) = bounded_pin_drag_write(&job, stop) {
                    let _ = events.try_send(PinSurfaceEvent::CommandFailed {
                        pin_id: Some(pin_id),
                        operation: "drag screenshot",
                        reason,
                    });
                }
            }
            PinDragWriterCommand::Shutdown => break,
        }
    }
}

fn bounded_pin_drag_write(job: &PinDragWriteJob, stop: &AtomicBool) -> Result<(), String> {
    let flags = fcntl_getfl(&job.fd)
        .map_err(|error| format!("could not inspect the pin drag pipe: {error}"))?;
    fcntl_setfl(&job.fd, flags | OFlags::NONBLOCK)
        .map_err(|error| format!("could not make the pin drag pipe nonblocking: {error}"))?;
    let deadline = Instant::now()
        .checked_add(PIN_DRAG_TRANSFER_TIMEOUT)
        .ok_or_else(|| "the pin drag transfer deadline overflowed".to_owned())?;
    match job.kind {
        PinDragTransferKind::Png => {
            let source = File::open(&job.file.path)
                .map_err(|error| format!("could not open the private pin drag file: {error}"))?;
            let mut offset = 0_u64;
            while offset < job.file.encoded_bytes {
                if stop.load(Ordering::Acquire) {
                    return Err("the pin drag transfer was cancelled".to_owned());
                }
                let remaining = job.file.encoded_bytes - offset;
                let count = usize::try_from(remaining).unwrap_or(usize::MAX);
                match sendfile(&job.fd, &source, Some(&mut offset), count) {
                    Ok(0) => return Err("the pin drag PNG ended early".to_owned()),
                    Ok(_) | Err(Errno::INTR) => {}
                    Err(Errno::AGAIN) => wait_for_pin_drag_pipe(&job.fd, deadline, stop)?,
                    Err(error) => {
                        return Err(format!("could not stream the pin drag PNG: {error}"));
                    }
                }
            }
        }
        PinDragTransferKind::UriList => {
            let mut offset = 0;
            while offset < job.file.uri_list.len() {
                if stop.load(Ordering::Acquire) {
                    return Err("the pin drag transfer was cancelled".to_owned());
                }
                match rustix::io::write(&job.fd, &job.file.uri_list[offset..]) {
                    Ok(0) => return Err("the pin drag URI transfer ended early".to_owned()),
                    Ok(written) => offset += written,
                    Err(Errno::INTR) => {}
                    Err(Errno::AGAIN) => wait_for_pin_drag_pipe(&job.fd, deadline, stop)?,
                    Err(error) => {
                        return Err(format!("could not write the pin drag URI: {error}"));
                    }
                }
            }
        }
    }
    Ok(())
}

fn wait_for_pin_drag_pipe(
    fd: &OwnedFd,
    deadline: Instant,
    stop: &AtomicBool,
) -> Result<(), String> {
    if stop.load(Ordering::Acquire) {
        return Err("the pin drag transfer was cancelled".to_owned());
    }
    let remaining = deadline
        .checked_duration_since(Instant::now())
        .ok_or_else(|| "the pin drag transfer timed out".to_owned())?;
    let timeout = remaining.min(PIN_DRAG_TRANSFER_POLL_INTERVAL);
    let mut descriptors = [PollFd::new(fd, PollFlags::OUT)];
    let ready = poll(&mut descriptors, Some(&duration_to_timespec(timeout)))
        .map_err(|error| format!("the pin drag transfer poll failed: {error}"))?;
    if ready == 0 {
        if Instant::now() >= deadline {
            return Err("the pin drag transfer timed out".to_owned());
        }
        return Ok(());
    }
    if descriptors[0]
        .revents()
        .intersects(PollFlags::ERR | PollFlags::HUP | PollFlags::NVAL)
    {
        return Err("the pin drag recipient closed its pipe".to_owned());
    }
    Ok(())
}

fn duration_to_timespec(duration: Duration) -> Timespec {
    Timespec {
        tv_sec: i64::try_from(duration.as_secs()).unwrap_or(i64::MAX),
        tv_nsec: i64::from(duration.subsec_nanos()),
    }
}

struct PinFileDrag {
    pin_id: PinId,
    source: DragSource,
    file: Arc<PinDragFile>,
}

impl std::fmt::Debug for PinFileDrag {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PinFileDrag")
            .field("pin_id", &self.pin_id)
            .field("encoded_bytes", &self.file.encoded_bytes)
            .finish_non_exhaustive()
    }
}

#[derive(Debug)]
struct PinDataDevice {
    seat: wl_seat::WlSeat,
    device: DataDevice,
}

#[derive(Debug, Clone, Copy)]
struct DragState {
    pin_id: PinId,
    last_global: Point<GlobalLogical>,
}

#[derive(Debug, Clone, Copy)]
struct PressedControl {
    pin_id: PinId,
    control: HoverControl,
}

#[derive(Debug)]
struct PinModel {
    renderer: gpu::Renderer,
    store: PinStore,
    payloads: HashMap<PinId, PinPayload>,
    hidden: bool,
    drag: Option<DragState>,
    pressed_control: Option<PressedControl>,
}

#[derive(Debug)]
enum ModelEffect {
    Redraw(PinId),
    RefreshInputRegion(PinId),
    Reposition(PinId),
    Unavailable(PinId),
    CopyRequested {
        pin_id: PinId,
        source: Arc<Image>,
        source_memory: ImageMemoryReservation,
    },
    SaveRequested {
        pin_id: PinId,
        source: Arc<Image>,
        source_memory: ImageMemoryReservation,
    },
    CloseRequested(PinId),
}

#[derive(Debug, Clone, Copy)]
enum ModelPointerEvent {
    Enter {
        x: f64,
        y: f64,
    },
    Leave,
    Motion {
        x: f64,
        y: f64,
    },
    Press {
        x: f64,
        y: f64,
        button: u32,
    },
    Release {
        x: f64,
        y: f64,
        button: u32,
    },
    Wheel {
        x: f64,
        y: f64,
        steps: f64,
        control: bool,
    },
}

impl PinModel {
    fn input_rectangles_for(
        &self,
        pin_id: PinId,
        geometry: PinSliceGeometry,
        handle: Option<Handle>,
    ) -> Result<Vec<InputRect>, String> {
        let payload = self.payload(pin_id).map_err(|error| error.to_string())?;
        let full_geometry = SurfaceGeometry {
            logical_width: checked_rounded_u32(
                geometry.presentation_width,
                "pin presentation input width",
            )?
            .max(1),
            logical_height: checked_rounded_u32(
                geometry.presentation_height,
                "pin presentation input height",
            )?
            .max(1),
            buffer_width: 1,
            buffer_height: 1,
            buffer_scale: 1,
            margin_left: 0,
            margin_top: 0,
        };
        if let Some(handle) = handle {
            let side = i32::try_from(handle.edge).map_err(|e| e.to_string())?;
            return pin_layer_input_rectangles(
                &[InputRect {
                    x: handle.left,
                    y: handle.top,
                    width: side,
                    height: side,
                }],
                geometry,
            );
        }
        let rectangles = pin_view_input_rectangles(
            ViewedImage {
                source: &payload.source,
                view: payload.view,
            },
            full_geometry,
            self.drag.is_some_and(|drag| drag.pin_id == pin_id) || payload.crop.is_some(),
            payload.clickthrough,
        )?;
        pin_layer_input_rectangles(&rectangles, geometry)
    }

    fn ensure_pin_drag_file(
        &mut self,
        pin_id: PinId,
        budget: &ImageMemoryBudget,
        stop: &AtomicBool,
    ) -> Result<Arc<PinDragFile>, String> {
        if let Some(file) = self
            .payload(pin_id)
            .map_err(|error| error.to_string())?
            .drag_file
            .as_ref()
        {
            return Ok(Arc::clone(file));
        }
        let source = Arc::clone(
            &self
                .payload(pin_id)
                .map_err(|error| error.to_string())?
                .source,
        );
        let file = PinDragFile::create(&source, budget, stop)?;
        self.payload_mut(pin_id)
            .map_err(|error| error.to_string())?
            .drag_file = Some(Arc::clone(&file));
        Ok(file)
    }

    fn new(config: &Config) -> Result<Self, CoreError> {
        Ok(Self {
            renderer: gpu::Renderer::default(),
            store: PinStore::from_config(config)?,
            payloads: HashMap::new(),
            hidden: false,
            drag: None,
            pressed_control: None,
        })
    }

    #[cfg(test)]
    fn add(&mut self, pin: Pin, source: Arc<Image>) -> Result<PinId, CoreError> {
        let bytes =
            u64::try_from(source.as_rgba().len()).map_err(|_| CoreError::ResourceLimit {
                resource: "image_memory_bytes",
                required: u64::MAX,
                limit: u64::MAX - 1,
            })?;
        let budget = ImageMemoryBudget::new(bytes);
        let source_memory = budget.try_reserve(bytes)?;
        self.add_budgeted(pin, source, source_memory)
    }

    fn add_budgeted(
        &mut self,
        pin: Pin,
        source: Arc<Image>,
        source_memory: ImageMemoryReservation,
    ) -> Result<PinId, CoreError> {
        validate_source(&pin, &source)?;
        let id = pin.id();
        self.store.insert(pin)?;
        if self
            .payloads
            .insert(
                id,
                PinPayload {
                    upload: gpu::Upload::default(),
                    view: ReferenceView::new(source.width(), source.height()),
                    crop: None,
                    source,
                    source_memory,
                    context_menu: None,
                    drag_file: None,
                    clickthrough: false,
                },
            )
            .is_some()
        {
            let _ = self.store.remove(id);
            return Err(CoreError::DuplicateId);
        }
        Ok(id)
    }

    fn remove(&mut self, pin_id: PinId) -> Result<Arc<Image>, CoreError> {
        self.store.remove(pin_id)?;
        if self.drag.is_some_and(|drag| drag.pin_id == pin_id) {
            self.drag = None;
        }
        if self
            .pressed_control
            .is_some_and(|pressed| pressed.pin_id == pin_id)
        {
            self.pressed_control = None;
        }
        self.payloads
            .remove(&pin_id)
            .map(|payload| payload.source)
            .ok_or_else(|| CoreError::MissingPin(pin_id.to_string()))
    }

    fn set_hidden(&mut self, hidden: bool) {
        self.hidden = hidden;
        self.drag = None;
        self.pressed_control = None;
        for payload in self.payloads.values_mut() {
            payload.context_menu = None;
            payload.crop = None;
        }
    }

    fn cancel_pointer_interaction(&mut self) -> Vec<ModelEffect> {
        self.pressed_control = None;
        let mut effects = Vec::new();
        for (pin_id, payload) in &mut self.payloads {
            let cropped = payload.crop.take().is_some();
            if payload.context_menu.take().is_some() || cropped {
                effects.push(ModelEffect::Redraw(*pin_id));
                effects.push(ModelEffect::RefreshInputRegion(*pin_id));
            }
        }
        if let Some(drag) = self.drag.take() {
            effects.push(ModelEffect::RefreshInputRegion(drag.pin_id));
        }
        effects
    }

    fn restore_interaction(&mut self) -> (u32, Vec<ModelEffect>) {
        let mut restored = 0_u32;
        let mut effects = Vec::new();
        for (pin_id, payload) in &mut self.payloads {
            if payload.clickthrough {
                payload.clickthrough = false;
                restored = restored.saturating_add(1);
                effects.push(ModelEffect::Redraw(*pin_id));
            }
        }
        (restored, effects)
    }

    fn replacement_store(&self, config: &Config) -> Result<PinStore, CoreError> {
        let mut replacement = PinStore::from_config(config)?;
        for pin in self.store.pins().iter().cloned() {
            replacement.insert(pin)?;
        }
        Ok(replacement)
    }

    fn reconcile_outputs(
        &mut self,
        outputs: &[OutputGeometry],
    ) -> Result<Vec<ModelEffect>, CoreError> {
        let ids = self.store.pins().iter().map(Pin::id).collect::<Vec<_>>();
        let constraints = self.store.constraints();
        let mut effects = self.cancel_pointer_interaction();
        effects.reserve(ids.len());
        if outputs.is_empty() {
            for id in ids {
                effects.push(ModelEffect::Unavailable(id));
            }
            self.drag = None;
            self.pressed_control = None;
            return Ok(effects);
        }
        for id in ids {
            let before = self.store.get(id)?.global_origin();
            let pin = self.store.get_mut(id)?;
            let output_changed = pin.select_output_for_position(outputs)?;
            pin.clamp_to_outputs(outputs, constraints)?;
            keep_pin_visible(pin, outputs, constraints)?;
            if self.payloads.get(&id).is_some_and(|p| p.clickthrough) {
                effects.push(ModelEffect::Redraw(id));
            } else if before != pin.global_origin() || output_changed {
                effects.push(ModelEffect::Reposition(id));
            }
        }
        Ok(effects)
    }

    fn pointer_event(
        &mut self,
        pin_id: PinId,
        event: ModelPointerEvent,
        outputs: &[OutputGeometry],
    ) -> Result<Vec<ModelEffect>, CoreError> {
        if self.payload(pin_id)?.clickthrough {
            // Only the visible lock is in the compositor's input region.
            if let ModelPointerEvent::Press {
                button: BTN_LEFT, ..
            } = event
            {
                self.payload_mut(pin_id)?.clickthrough = false;
                return Ok(vec![ModelEffect::Redraw(pin_id)]);
            }
            return Ok(Vec::new());
        }
        match event {
            ModelPointerEvent::Enter { x, y } => self.enter(pin_id, x, y),
            ModelPointerEvent::Leave => self.leave(pin_id),
            ModelPointerEvent::Motion { x, y } => self.motion(pin_id, x, y, outputs),
            ModelPointerEvent::Press { x, y, button } => {
                let effects = self.press(pin_id, x, y, button)?;
                let pointer = self.global_pointer(pin_id, x, y)?;
                if let Some(output) = outputs
                    .iter()
                    .find(|output| output.logical_rect.contains(pointer))
                    .or_else(|| outputs.first())
                    && let Some(menu) = self.payload_mut(pin_id)?.context_menu.as_mut()
                {
                    menu.width = menu.width.min(output.logical_rect.width());
                    menu.main_height = menu.main_height.min(output.logical_rect.height());
                    menu.height = menu.height.min(menu.main_height);
                }
                Ok(effects)
            }
            ModelPointerEvent::Release { x, y, button } => {
                self.release(pin_id, x, y, button, outputs)
            }
            ModelPointerEvent::Wheel {
                x,
                y,
                steps,
                control,
            } => self.wheel(pin_id, x, y, steps, control, outputs),
        }
    }

    fn pointer_frame_event(
        &mut self,
        pin_id: PinId,
        event: ModelPointerEvent,
        frame_origin: Point<GlobalLogical>,
        outputs: &[OutputGeometry],
    ) -> Result<Vec<ModelEffect>, CoreError> {
        let current_origin = self.store.get(pin_id)?.global_origin();
        let event = translate_surface_event(event, frame_origin, current_origin);
        self.pointer_event(pin_id, event, outputs)
    }

    fn enter(&mut self, pin_id: PinId, x: f64, y: f64) -> Result<Vec<ModelEffect>, CoreError> {
        let payload = self.payload_mut(pin_id)?;
        let Some(menu) = payload.context_menu.as_mut() else {
            return Ok(Vec::new());
        };
        let control = menu.control_at(x, y);
        if menu.hovered_control == control {
            return Ok(Vec::new());
        }
        menu.hovered_control = control;
        Ok(vec![ModelEffect::Redraw(pin_id)])
    }

    fn leave(&mut self, pin_id: PinId) -> Result<Vec<ModelEffect>, CoreError> {
        // The menu has its own surface. Leaving either surface can be part of
        // the path to a menu item, including across transparent pin pixels.
        let hover_cleared = self
            .payload_mut(pin_id)?
            .context_menu
            .as_mut()
            .is_some_and(|menu| menu.hovered_control.take().is_some());
        let drag_cancelled = self.drag.is_some_and(|drag| drag.pin_id == pin_id);
        if drag_cancelled {
            self.drag = None;
        }
        if self
            .pressed_control
            .is_some_and(|pressed| pressed.pin_id == pin_id)
        {
            self.pressed_control = None;
        }
        let mut effects = Vec::new();
        if hover_cleared {
            effects.push(ModelEffect::Redraw(pin_id));
        }
        if drag_cancelled {
            effects.push(ModelEffect::RefreshInputRegion(pin_id));
        }
        Ok(effects)
    }

    fn motion(
        &mut self,
        pin_id: PinId,
        x: f64,
        y: f64,
        outputs: &[OutputGeometry],
    ) -> Result<Vec<ModelEffect>, CoreError> {
        if self.payload(pin_id)?.crop.is_some() {
            return self.crop_motion(pin_id, x, y);
        }
        if self.drag.is_some_and(|drag| drag.pin_id == pin_id) {
            let pointer = self.global_pointer(pin_id, x, y)?;
            let drag = self
                .drag
                .ok_or(CoreError::InvalidCommand("missing pin drag state"))?;
            self.store.drag_across_outputs(
                pin_id,
                pointer.x - drag.last_global.x,
                pointer.y - drag.last_global.y,
                outputs,
            )?;
            self.drag = Some(DragState {
                pin_id,
                last_global: pointer,
            });
            return Ok(vec![ModelEffect::Reposition(pin_id)]);
        }

        let payload = self.payload_mut(pin_id)?;
        let Some(menu) = payload.context_menu.as_mut() else {
            return Ok(Vec::new());
        };
        let control = menu.control_at(x, y);
        if menu.hovered_control == control {
            return Ok(Vec::new());
        }
        menu.hovered_control = control;
        Ok(vec![ModelEffect::Redraw(pin_id)])
    }

    fn press(
        &mut self,
        pin_id: PinId,
        x: f64,
        y: f64,
        button: u32,
    ) -> Result<Vec<ModelEffect>, CoreError> {
        if self.payload(pin_id)?.crop.is_some() {
            if button == BTN_RIGHT {
                return self.cancel_crop(pin_id);
            }
            if button == BTN_LEFT {
                let point = self.crop_point(pin_id, x, y)?;
                self.payload_mut(pin_id)?.crop = Some(CropSelection {
                    start: Some(point),
                    current: point,
                });
                return Ok(vec![
                    ModelEffect::Redraw(pin_id),
                    ModelEffect::RefreshInputRegion(pin_id),
                ]);
            }
            return Ok(Vec::new());
        }
        if button == BTN_RIGHT {
            self.drag = None;
            self.pressed_control = None;
            let size = self.store.get(pin_id)?.presentation_size()?;
            let menu = PinContextMenu::at(x, y, size.width, size.height);
            let mut effects = Vec::new();
            for (id, payload) in &mut self.payloads {
                let replacement = (*id == pin_id).then_some(menu).flatten();
                if payload.context_menu != replacement {
                    payload.context_menu = replacement;
                    effects.push(ModelEffect::Redraw(*id));
                    effects.push(ModelEffect::RefreshInputRegion(*id));
                }
            }
            return Ok(effects);
        }
        if button != BTN_LEFT {
            return Ok(Vec::new());
        }
        if let Some(menu) = self.payload(pin_id)?.context_menu {
            self.pressed_control = None;
            if let Some(control) = menu.control_at(x, y) {
                self.pressed_control = Some(PressedControl { pin_id, control });
                return Ok(Vec::new());
            }
            if menu.contains(x, y) {
                return Ok(Vec::new());
            }
            self.payload_mut(pin_id)?.context_menu = None;
            return Ok(vec![
                ModelEffect::Redraw(pin_id),
                ModelEffect::RefreshInputRegion(pin_id),
            ]);
        }
        let mut closed_menu_effects = Vec::new();
        for (id, payload) in &mut self.payloads {
            if payload.context_menu.take().is_some() {
                closed_menu_effects.push(ModelEffect::Redraw(*id));
                closed_menu_effects.push(ModelEffect::RefreshInputRegion(*id));
            }
        }
        if !closed_menu_effects.is_empty() {
            return Ok(closed_menu_effects);
        }
        self.drag = Some(DragState {
            pin_id,
            last_global: self.global_pointer(pin_id, x, y)?,
        });
        Ok(vec![ModelEffect::RefreshInputRegion(pin_id)])
    }

    fn release(
        &mut self,
        pin_id: PinId,
        x: f64,
        y: f64,
        button: u32,
        outputs: &[OutputGeometry],
    ) -> Result<Vec<ModelEffect>, CoreError> {
        if button != BTN_LEFT {
            return Ok(Vec::new());
        }
        if self.payload(pin_id)?.crop.is_some() {
            return self.finish_crop(pin_id, x, y, outputs);
        }
        if self.drag.is_some_and(|drag| drag.pin_id == pin_id) {
            let mut effects = self.motion(pin_id, x, y, outputs)?;
            self.drag = None;
            let constraints = self.store.constraints();
            let pin = self.store.get_mut(pin_id)?;
            pin.select_output_for_position(outputs)?;
            keep_pin_visible(pin, outputs, constraints)?;
            if !effects
                .iter()
                .any(|effect| matches!(effect, ModelEffect::Reposition(id) if *id == pin_id))
            {
                effects.push(ModelEffect::Reposition(pin_id));
            }
            return Ok(effects);
        }

        let pressed = self.pressed_control.take();
        let released = self
            .payload(pin_id)?
            .context_menu
            .and_then(|menu| menu.control_at(x, y));
        let Some(PressedControl { control, .. }) =
            pressed.filter(|pressed| pressed.pin_id == pin_id && Some(pressed.control) == released)
        else {
            return Ok(Vec::new());
        };
        self.select_menu(pin_id, control, outputs)
    }

    fn select_menu(
        &mut self,
        pin_id: PinId,
        control: HoverControl,
        outputs: &[OutputGeometry],
    ) -> Result<Vec<ModelEffect>, CoreError> {
        self.pressed_control = None;
        if let Some(page) = control.page() {
            if let Some(menu) = self.payload_mut(pin_id)?.context_menu.as_mut() {
                let previous = menu.page;
                menu.page = page;
                menu.height = f64::from(page.height()).min(menu.main_height);
                menu.hovered_control = match page {
                    Page::Main => Some(if previous == Page::Size {
                        HoverControl::Size
                    } else {
                        HoverControl::Opacity
                    }),
                    _ => page.rows()[2],
                };
            }
            return Ok(vec![ModelEffect::Redraw(pin_id)]);
        }
        let origin = self.store.get(pin_id)?.global_origin();
        if !control.keeps_menu_open() {
            self.payload_mut(pin_id)?.context_menu = None;
        }
        let mut effects = self.activate_control(pin_id, control, outputs)?;
        if control.keeps_menu_open() {
            // The menu is pin-relative. Keep it stationary as the pin zooms.
            let next = self.store.get(pin_id)?.global_origin();
            if let Some(menu) = self.payload_mut(pin_id)?.context_menu.as_mut() {
                menu.left += origin.x - next.x;
                menu.top += origin.y - next.y;
            }
        }
        if !matches!(control, HoverControl::Close) {
            if !effects
                .iter()
                .any(|effect| matches!(effect, ModelEffect::Redraw(id) if *id == pin_id))
            {
                effects.push(ModelEffect::Redraw(pin_id));
            }
            if !effects.iter().any(
                |effect| matches!(effect, ModelEffect::RefreshInputRegion(id) if *id == pin_id),
            ) {
                effects.push(ModelEffect::RefreshInputRegion(pin_id));
            }
        }
        Ok(effects)
    }

    fn wheel(
        &mut self,
        pin_id: PinId,
        x: f64,
        y: f64,
        steps: f64,
        control: bool,
        outputs: &[OutputGeometry],
    ) -> Result<Vec<ModelEffect>, CoreError> {
        if steps == 0.0 || self.payload(pin_id)?.crop.is_some() {
            return Ok(Vec::new());
        }
        if self
            .payload(pin_id)?
            .context_menu
            .is_some_and(|menu| menu.control_at(x, y).is_some())
        {
            return Ok(Vec::new());
        }
        let before = self.model_presentation(pin_id)?;
        if control {
            let pointer = self.global_pointer(pin_id, x, y)?;
            self.store
                .zoom_across_outputs(pin_id, pointer, steps, outputs)?;
        } else {
            let opacity = self.store.get(pin_id)?.opacity() + steps * 0.1;
            self.store.set_opacity(pin_id, opacity)?;
        }
        self.redraw_if_changed(pin_id, before)
    }

    fn model_presentation(
        &self,
        pin_id: PinId,
    ) -> Result<(Point<GlobalLogical>, f64, f64), CoreError> {
        let pin = self.store.get(pin_id)?;
        Ok((pin.global_origin(), pin.scale(), pin.opacity()))
    }

    fn redraw_if_changed(
        &self,
        pin_id: PinId,
        before: (Point<GlobalLogical>, f64, f64),
    ) -> Result<Vec<ModelEffect>, CoreError> {
        Ok(if self.model_presentation(pin_id)? == before {
            Vec::new()
        } else {
            vec![ModelEffect::Redraw(pin_id)]
        })
    }

    fn activate_control(
        &mut self,
        pin_id: PinId,
        control: HoverControl,
        outputs: &[OutputGeometry],
    ) -> Result<Vec<ModelEffect>, CoreError> {
        match control {
            HoverControl::Size | HoverControl::Opacity | HoverControl::Back => {
                self.select_menu(pin_id, control, outputs)
            }
            HoverControl::FlipHorizontal
            | HoverControl::RotateClockwise
            | HoverControl::RotateCounterclockwise
            | HoverControl::CropView
            | HoverControl::ResetView => self.reference_control(pin_id, control, outputs),
            HoverControl::OpacityDown => {
                let opacity = self.store.get(pin_id)?.opacity() - 0.1;
                self.store.set_opacity(pin_id, opacity)?;
                Ok(vec![ModelEffect::Redraw(pin_id)])
            }
            HoverControl::OpacityUp => {
                let opacity = self.store.get(pin_id)?.opacity() + 0.1;
                self.store.set_opacity(pin_id, opacity)?;
                Ok(vec![ModelEffect::Redraw(pin_id)])
            }
            HoverControl::ResetOpacity => {
                let before = self.model_presentation(pin_id)?;
                self.store.reset_opacity(pin_id)?;
                self.redraw_if_changed(pin_id, before)
            }
            HoverControl::SizeDown | HoverControl::SizeUp => {
                let before = self.model_presentation(pin_id)?;
                let center = self.store.get(pin_id)?.center()?;
                let steps = if control == HoverControl::SizeUp {
                    1.0
                } else {
                    -1.0
                };
                self.store
                    .zoom_across_outputs(pin_id, center, steps, outputs)?;
                let constraints = self.store.constraints();
                let pin = self.store.get_mut(pin_id)?;
                pin.select_output_for_position(outputs)?;
                keep_pin_visible(pin, outputs, constraints)?;
                self.redraw_if_changed(pin_id, before)
            }
            HoverControl::ResetSize => {
                let before = self.model_presentation(pin_id)?;
                self.store.reset_size_across_outputs(pin_id, outputs)?;
                self.redraw_if_changed(pin_id, before)
            }
            HoverControl::Copy => Ok(vec![ModelEffect::CopyRequested {
                pin_id,
                source: Arc::clone(&self.payload(pin_id)?.source),
                source_memory: self.payload(pin_id)?.source_memory.clone(),
            }]),
            HoverControl::Save => Ok(vec![ModelEffect::SaveRequested {
                pin_id,
                source: Arc::clone(&self.payload(pin_id)?.source),
                source_memory: self.payload(pin_id)?.source_memory.clone(),
            }]),
            HoverControl::ClickThrough => {
                self.payload_mut(pin_id)?.clickthrough = true;
                Ok(vec![ModelEffect::Redraw(pin_id)])
            }
            HoverControl::Close => {
                self.remove(pin_id)?;
                Ok(vec![ModelEffect::CloseRequested(pin_id)])
            }
        }
    }

    fn global_pointer(
        &self,
        pin_id: PinId,
        x: f64,
        y: f64,
    ) -> Result<Point<GlobalLogical>, CoreError> {
        let origin = self.store.get(pin_id)?.global_origin();
        Point::new(origin.x + x, origin.y + y).validate()
    }

    fn payload(&self, pin_id: PinId) -> Result<&PinPayload, CoreError> {
        self.payloads
            .get(&pin_id)
            .ok_or_else(|| CoreError::MissingPin(pin_id.to_string()))
    }

    fn payload_mut(&mut self, pin_id: PinId) -> Result<&mut PinPayload, CoreError> {
        self.payloads
            .get_mut(&pin_id)
            .ok_or_else(|| CoreError::MissingPin(pin_id.to_string()))
    }
}

fn keep_pin_visible(
    pin: &mut Pin,
    outputs: &[OutputGeometry],
    constraints: rolling_pin_core::PinConstraints,
) -> Result<(), CoreError> {
    let rect = pin.presentation_rect()?;
    if outputs
        .iter()
        .any(|output| output.logical_rect.intersection(rect).is_some())
    {
        return Ok(());
    }
    let output = outputs
        .iter()
        .find(|output| output.stable_id == pin.output_id())
        .ok_or(CoreError::NoOutput)?;
    pin.clamp_to_output(output, constraints)?;
    Ok(())
}

fn translate_surface_event(
    event: ModelPointerEvent,
    frame_origin: Point<GlobalLogical>,
    current_origin: Point<GlobalLogical>,
) -> ModelPointerEvent {
    let stabilize = |x: f64, y: f64| {
        (
            frame_origin.x + x - current_origin.x,
            frame_origin.y + y - current_origin.y,
        )
    };
    match event {
        ModelPointerEvent::Enter { x, y } => {
            let (x, y) = stabilize(x, y);
            ModelPointerEvent::Enter { x, y }
        }
        ModelPointerEvent::Motion { x, y } => {
            let (x, y) = stabilize(x, y);
            ModelPointerEvent::Motion { x, y }
        }
        ModelPointerEvent::Press { x, y, button } => {
            let (x, y) = stabilize(x, y);
            ModelPointerEvent::Press { x, y, button }
        }
        ModelPointerEvent::Release { x, y, button } => {
            let (x, y) = stabilize(x, y);
            ModelPointerEvent::Release { x, y, button }
        }
        ModelPointerEvent::Wheel {
            x,
            y,
            steps,
            control,
        } => {
            let (x, y) = stabilize(x, y);
            ModelPointerEvent::Wheel {
                x,
                y,
                steps,
                control,
            }
        }
        event @ ModelPointerEvent::Leave => event,
    }
}

fn validate_source(pin: &Pin, source: &Image) -> Result<(), CoreError> {
    let actual = u64::try_from(source.as_rgba().len()).map_err(|_| CoreError::ResourceLimit {
        resource: "pin_source_memory_bytes",
        required: u64::MAX,
        limit: pin.source_memory_bytes(),
    })?;
    if actual != pin.source_memory_bytes() {
        return Err(CoreError::InvalidCommand(
            "pin source memory accounting does not match its image payload",
        ));
    }
    let logical = pin.source_logical_size();
    let horizontal_scale = f64::from(source.width()) / logical.width;
    let vertical_scale = f64::from(source.height()) / logical.height;
    // Export bounds conservatively floor one edge and ceil the other. Two
    // physical pixels of scale disagreement therefore remain valid while a
    // materially stretched payload is rejected.
    let tolerance = 2.0 / logical.width.min(logical.height);
    if (horizontal_scale - vertical_scale).abs() > tolerance {
        return Err(CoreError::InvalidGeometry(
            "pin source pixels and logical size have inconsistent aspect ratios",
        ));
    }
    Ok(())
}

fn wheel_steps(scroll: AxisScroll) -> f64 {
    if scroll.value120 != 0 {
        -f64::from(scroll.value120) / 120.0
    } else if scroll.discrete != 0 {
        -f64::from(scroll.discrete)
    } else if scroll.absolute != 0.0 {
        -scroll.absolute / SMOOTH_SCROLL_LOGICAL_PER_STEP
    } else {
        0.0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PaintOutcome {
    Completed,
    Cancelled,
}

#[derive(Debug)]
struct PaintCancellation<'a> {
    stop: &'a AtomicBool,
    pending_draw_invalidations: &'a AtomicUsize,
    #[cfg(test)]
    checks_until_cancel: AtomicUsize,
}

impl<'a> PaintCancellation<'a> {
    fn new(stop: &'a AtomicBool, pending_draw_invalidations: &'a AtomicUsize) -> Self {
        Self {
            stop,
            pending_draw_invalidations,
            #[cfg(test)]
            checks_until_cancel: AtomicUsize::new(usize::MAX),
        }
    }

    #[cfg(test)]
    fn cancelling_after(
        stop: &'a AtomicBool,
        pending_draw_invalidations: &'a AtomicUsize,
        completed_checks: usize,
    ) -> Self {
        Self {
            stop,
            pending_draw_invalidations,
            checks_until_cancel: AtomicUsize::new(completed_checks),
        }
    }

    fn is_cancelled(&self) -> bool {
        #[cfg(test)]
        if self.checks_until_cancel.load(Ordering::Relaxed) != usize::MAX
            && self
                .checks_until_cancel
                .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |left| {
                    left.checked_sub(1)
                })
                .is_err()
        {
            return true;
        }

        self.stop.load(Ordering::Acquire)
            || self.pending_draw_invalidations.load(Ordering::Acquire) != 0
    }
}

#[allow(clippy::too_many_arguments)]
#[cfg(test)]
fn paint_pin(
    target: &mut [u8],
    target_width: u32,
    target_height: u32,
    source: &Image,
    opacity: f64,
    context_menu: Option<PinContextMenu>,
    buffer_scale: u32,
    cancellation: &PaintCancellation<'_>,
) -> Result<PaintOutcome, &'static str> {
    let logical_width = target_width / buffer_scale.max(1);
    let logical_height = target_height / buffer_scale.max(1);
    paint_pin_slice(
        target,
        target_width,
        target_height,
        source,
        opacity,
        context_menu,
        PinSliceGeometry {
            surface: SurfaceGeometry {
                logical_width,
                logical_height,
                buffer_width: target_width,
                buffer_height: target_height,
                buffer_scale,
                margin_left: 0,
                margin_top: 0,
            },
            pin_offset_x: 0.0,
            pin_offset_y: 0.0,
            slice_width: f64::from(logical_width),
            slice_height: f64::from(logical_height),
            presentation_width: f64::from(logical_width),
            presentation_height: f64::from(logical_height),
        },
        cancellation,
    )
}

#[allow(
    clippy::too_many_arguments,
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "validated image and buffer dimensions bound all sampling casts"
)]
#[cfg(test)]
fn paint_pin_slice(
    target: &mut [u8],
    target_width: u32,
    target_height: u32,
    source: &Image,
    opacity: f64,
    _context_menu: Option<PinContextMenu>,
    geometry: PinSliceGeometry,
    cancellation: &PaintCancellation<'_>,
) -> Result<PaintOutcome, &'static str> {
    paint_pin_slice_view(
        target,
        target_width,
        target_height,
        source,
        opacity,
        ReferenceView::new(source.width(), source.height()),
        None,
        None,
        geometry,
        cancellation,
        None,
    )
}

#[allow(
    clippy::too_many_arguments,
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]
fn paint_pin_slice_view(
    target: &mut [u8],
    target_width: u32,
    target_height: u32,
    source: &Image,
    opacity: f64,
    view: ReferenceView,
    crop: Option<CropSelection>,
    handle: Option<Handle>,
    geometry: PinSliceGeometry,
    cancellation: &PaintCancellation<'_>,
    frame: Option<gpu::Frame<'_>>,
) -> Result<PaintOutcome, &'static str> {
    let buffer_scale = geometry.surface.buffer_scale;
    let required = u64::from(target_width)
        .checked_mul(u64::from(target_height))
        .and_then(|pixels| pixels.checked_mul(4))
        .and_then(|bytes| usize::try_from(bytes).ok())
        .ok_or("pin render size overflowed")?;
    if target.len() != required || target_width == 0 || target_height == 0 || buffer_scale == 0 {
        return Err("pin render target has an invalid length");
    }
    let opacity = opacity.clamp(0.0, 1.0);
    let target_width_usize =
        usize::try_from(target_width).map_err(|_| "target width overflowed")?;
    let target_height_usize =
        usize::try_from(target_height).map_err(|_| "target height overflowed")?;
    if cancellation.is_cancelled() {
        return Ok(PaintOutcome::Cancelled);
    }
    // A full, untransformed pin at source resolution needs no interpolation.
    // Compare buffer pixels so this also works on high-DPI outputs.
    #[allow(clippy::float_cmp, reason = "only exact full slices qualify")]
    let direct = view == ReferenceView::new(source.width(), source.height())
        && target_width == source.width()
        && target_height == source.height()
        && geometry.pin_offset_x == 0.0
        && geometry.pin_offset_y == 0.0
        && geometry.slice_width == geometry.presentation_width
        && geometry.slice_height == geometry.presentation_height;
    // X coordinates repeat on every row. This table contains only sampling
    // metadata, not another copy of image pixels.
    let sampler = PinSampler::new(source, view, opacity);
    let horizontal = (!direct).then(|| {
        (0..target_width_usize)
            .map(|x| sampler.column(x, target_width_usize, geometry))
            .collect::<Vec<_>>()
    });
    let workers = if required >= 4 * 1024 * 1024 {
        thread::available_parallelism()
            .map_or(1, |count| count.get().min(4))
            .min(target_height_usize)
    } else {
        1
    };
    let paint_rows = |band: &mut [u8], first_row| {
        let Some(horizontal) = &horizontal else {
            let start = first_row * target_width_usize * 4;
            return paint_unscaled(
                band,
                &sampler.pixels[start..start + band.len()],
                sampler.opacity,
                cancellation,
            );
        };
        paint_image_rows(
            band,
            first_row,
            target_height_usize,
            horizontal,
            &sampler,
            geometry,
            cancellation,
        )
    };
    let accelerated = frame
        .zip(horizontal.as_deref())
        .is_some_and(|(frame, horizontal)| {
            frame.paint(target, &sampler, horizontal, geometry, cancellation)
        });
    let outcome = if accelerated {
        if cancellation.is_cancelled() {
            return Ok(PaintOutcome::Cancelled);
        }
        PaintOutcome::Completed
    } else if workers <= 1 {
        paint_rows(target, 0)
    } else {
        let stride = target_width_usize * 4;
        let rows_per_band = target_height_usize.div_ceil(workers);
        let background_rows = (target_height_usize - 1) / rows_per_band * rows_per_band;
        let (background, foreground) = target.split_at_mut(background_rows * stride);
        let (outcome, spawn_failed) = thread::scope(|scope| {
            let mut handles = Vec::with_capacity(workers - 1);
            let mut spawn_failed = false;
            for (index, band) in background.chunks_mut(rows_per_band * stride).enumerate() {
                let paint_rows = &paint_rows;
                match thread::Builder::new()
                    .name("pin-paint".to_owned())
                    .spawn_scoped(scope, move || paint_rows(band, index * rows_per_band))
                {
                    Ok(handle) => handles.push(handle),
                    Err(_) => spawn_failed = true,
                }
            }
            let mut outcome = paint_rows(foreground, background_rows);
            let mut panicked = false;
            for handle in handles {
                match handle.join() {
                    Ok(PaintOutcome::Completed) => {}
                    Ok(PaintOutcome::Cancelled) => outcome = PaintOutcome::Cancelled,
                    Err(_) => panicked = true,
                }
            }
            if panicked {
                Err("pin render worker panicked")
            } else {
                Ok((outcome, spawn_failed))
            }
        })?;
        // A failed thread launch must not publish a partly unpainted buffer.
        // All successful workers are joined before this in-place fallback.
        if spawn_failed && outcome == PaintOutcome::Completed {
            paint_rows(target, 0)
        } else {
            outcome
        }
    };
    if outcome == PaintOutcome::Cancelled {
        return Ok(outcome);
    }
    let border_alpha = scaled_alpha(u8::MAX, opacity);
    let border = argb_bytes(
        premultiply(PIN_BORDER_RGB[0], border_alpha),
        premultiply(PIN_BORDER_RGB[1], border_alpha),
        premultiply(PIN_BORDER_RGB[2], border_alpha),
        border_alpha,
    );
    let x_scale = f64::from(target_width) / geometry.slice_width;
    let y_scale = f64::from(target_height) / geometry.slice_height;
    let edge_x = |value| menu_edge_to_buffer(value, geometry.pin_offset_x, x_scale, target_width);
    let edge_y = |value| menu_edge_to_buffer(value, geometry.pin_offset_y, y_scale, target_height);
    let thickness = f64::from(PIN_BORDER_LOGICAL_PIXELS);
    for (left, top, right, bottom) in [
        (edge_x(0.0), 0, edge_x(thickness), target_height),
        (
            edge_x(geometry.presentation_width - thickness),
            0,
            edge_x(geometry.presentation_width),
            target_height,
        ),
        (0, edge_y(0.0), target_width, edge_y(thickness)),
        (
            0,
            edge_y(geometry.presentation_height - thickness),
            target_width,
            edge_y(geometry.presentation_height),
        ),
    ] {
        if fill_argb_rect(
            target,
            target_width,
            target_height,
            left,
            top,
            right,
            bottom,
            border,
            cancellation,
        ) == PaintOutcome::Cancelled
        {
            return Ok(PaintOutcome::Cancelled);
        }
    }
    if let Some(handle) = handle {
        let left = edge_x(f64::from(handle.left));
        let top = edge_y(f64::from(handle.top));
        let right = edge_x(f64::from(handle.left) + f64::from(handle.edge));
        let bottom = edge_y(f64::from(handle.top) + f64::from(handle.edge));
        restore::paint(
            target,
            target_width as usize * 4,
            left as usize,
            top as usize,
            (right - left) as usize,
            (bottom - top) as usize,
        );
    }
    if let Some(crop) = crop {
        return Ok(controls::paint_crop_overlay(
            target,
            target_width,
            target_height,
            crop,
            geometry,
            cancellation,
        ));
    }
    Ok(PaintOutcome::Completed)
}

type SampleAxis = rolling_pin_core::reference::SampleAxis<f32>;

#[allow(
    clippy::cast_possible_truncation,
    reason = "fractional weight is in the unit interval"
)]
fn sample_weight(value: f64) -> f32 {
    value as f32
}

#[derive(Debug)]
struct PinSampler<'a> {
    pixels: &'a [u8],
    source_width: usize,
    view: ReferenceView,
    height: usize,
    opacity: f32,
}

impl<'a> PinSampler<'a> {
    #[allow(
        clippy::cast_possible_truncation,
        reason = "opacity is in the unit interval"
    )]
    fn new(source: &'a Image, view: ReferenceView, opacity: f64) -> Self {
        Self {
            pixels: source.as_rgba(),
            source_width: source.width() as usize,
            view,
            height: view.dimensions().1 as usize,
            opacity: opacity.clamp(0.0, 1.0) as f32,
        }
    }

    fn column(&self, index: usize, width: usize, geometry: PinSliceGeometry) -> SampleAxis {
        self.view.sample_column(
            source_sample_coordinate(
                index,
                width,
                geometry.pin_offset_x,
                geometry.slice_width,
                geometry.presentation_width,
                self.view.dimensions().0 as usize,
            ),
            self.source_width,
            sample_weight,
        )
    }

    fn row(&self, index: usize, target_height: usize, geometry: PinSliceGeometry) -> SampleAxis {
        self.view.sample_row(
            source_sample_coordinate(
                index,
                target_height,
                geometry.pin_offset_y,
                geometry.slice_height,
                geometry.presentation_height,
                self.height,
            ),
            self.source_width,
            sample_weight,
        )
    }

    #[inline]
    fn premultiplied(&self, x: usize, y: usize) -> [f32; 4] {
        let pixel = &self.pixels.as_chunks::<4>().0[x + y];
        let alpha = f32::from(pixel[3]);
        let factor = alpha / 255.0;
        [
            f32::from(pixel[0]) * factor,
            f32::from(pixel[1]) * factor,
            f32::from(pixel[2]) * factor,
            alpha,
        ]
    }

    #[inline]
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "premultiplied interpolation and opacity keep channels nonnegative and within u8"
    )]
    fn sample(&self, x: SampleAxis, y: SampleAxis) -> [u8; 4] {
        let top_left = self.premultiplied(x.first, y.first);
        let top_right = self.premultiplied(x.second, y.first);
        let bottom_left = self.premultiplied(x.first, y.second);
        let bottom_right = self.premultiplied(x.second, y.second);
        // Independent RGBA lanes let LLVM vectorize without unsafe SIMD or
        // architecture-specific code. Positive channels use +0.5 rounding.
        let rgba: [u8; 4] = std::array::from_fn(|channel| {
            let top = top_left[channel] + (top_right[channel] - top_left[channel]) * x.blend;
            let bottom =
                bottom_left[channel] + (bottom_right[channel] - bottom_left[channel]) * x.blend;
            ((top + (bottom - top) * y.blend) * self.opacity + 0.5) as u8
        });
        argb_bytes(rgba[0], rgba[1], rgba[2], rgba[3])
    }
}

#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "premultiplied channels and opacity stay within the byte range"
)]
fn paint_unscaled(
    target: &mut [u8],
    source: &[u8],
    opacity: f32,
    cancellation: &PaintCancellation<'_>,
) -> PaintOutcome {
    const TILE_BYTES: usize = PAINT_CANCELLATION_TILE_PIXELS * 4;
    for (dst, src) in target.chunks_mut(TILE_BYTES).zip(source.chunks(TILE_BYTES)) {
        if cancellation.is_cancelled() {
            return PaintOutcome::Cancelled;
        }
        let pixels = dst
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(src.as_chunks::<4>().0);
        if opacity >= 1.0 {
            for (out, &[r, g, b, a]) in pixels {
                *out = argb_bytes(premultiply(r, a), premultiply(g, a), premultiply(b, a), a);
            }
        } else {
            for (out, &[r, g, b, a]) in pixels {
                // Keep the sampler's multiplication order and round only once.
                let alpha = f32::from(a);
                let factor = alpha / 255.0;
                let channel = |c| (f32::from(c) * factor * opacity + 0.5) as u8;
                *out = argb_bytes(
                    channel(r),
                    channel(g),
                    channel(b),
                    (alpha * opacity + 0.5) as u8,
                );
            }
        }
    }
    PaintOutcome::Completed
}

fn paint_image_rows(
    target: &mut [u8],
    first_row: usize,
    target_height: usize,
    horizontal: &[SampleAxis],
    sampler: &PinSampler<'_>,
    geometry: PinSliceGeometry,
    cancellation: &PaintCancellation<'_>,
) -> PaintOutcome {
    for (row_index, row) in target.chunks_exact_mut(horizontal.len() * 4).enumerate() {
        if cancellation.is_cancelled() {
            return PaintOutcome::Cancelled;
        }
        let vertical = sampler.row(first_row + row_index, target_height, geometry);
        for (x, (pixel, &sample)) in row.chunks_exact_mut(4).zip(horizontal).enumerate() {
            if x != 0
                && x.is_multiple_of(PAINT_CANCELLATION_TILE_PIXELS)
                && cancellation.is_cancelled()
            {
                return PaintOutcome::Cancelled;
            }
            pixel.copy_from_slice(&sampler.sample(sample, vertical));
        }
    }
    PaintOutcome::Completed
}

#[allow(
    clippy::cast_precision_loss,
    reason = "all extents originate from validated u32 image and buffer dimensions"
)]
fn source_sample_coordinate(
    target_index: usize,
    target_extent: usize,
    slice_offset: f64,
    slice_extent: f64,
    presentation_extent: f64,
    source_extent: usize,
) -> f64 {
    let slice_position = (target_index as f64 + 0.5) / target_extent as f64 * slice_extent;
    (((slice_offset + slice_position) / presentation_extent) * source_extent as f64 - 0.5)
        .clamp(0.0, source_extent.saturating_sub(1) as f64)
}

/// Resamples straight-alpha RGBA in premultiplied space so transparent export
/// edges do not acquire dark or colored fringes when a pin's capture scale and
/// Wayland buffer scale differ.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss,
    reason = "sample coordinates are finite and clamped inside validated image dimensions"
)]
#[cfg(test)]
fn sample_bilinear_premultiplied(
    source: &Image,
    source_x: f64,
    source_y: f64,
    opacity: f64,
) -> [u8; 4] {
    let width = usize::try_from(source.width()).expect("validated source width fits usize");
    let height = usize::try_from(source.height()).expect("validated source height fits usize");
    let x0 = source_x.floor() as usize;
    let y0 = source_y.floor() as usize;
    let x1 = x0.saturating_add(1).min(width - 1);
    let y1 = y0.saturating_add(1).min(height - 1);
    let horizontal = source_x - x0 as f64;
    let vertical = source_y - y0 as f64;
    let weights = [
        (1.0 - horizontal) * (1.0 - vertical),
        horizontal * (1.0 - vertical),
        (1.0 - horizontal) * vertical,
        horizontal * vertical,
    ];
    let offsets = [
        (y0 * width + x0) * 4,
        (y0 * width + x1) * 4,
        (y1 * width + x0) * 4,
        (y1 * width + x1) * 4,
    ];
    let mut premultiplied = [0.0; 3];
    let mut alpha = 0.0;
    for (weight, offset) in weights.into_iter().zip(offsets) {
        let rgba = &source.as_rgba()[offset..offset + 4];
        let sample_alpha = f64::from(rgba[3]);
        alpha += weight * sample_alpha;
        for channel in 0..3 {
            premultiplied[channel] += weight * f64::from(rgba[channel]) * sample_alpha / 255.0;
        }
    }
    let opacity = opacity.clamp(0.0, 1.0);
    argb_bytes(
        rounded_u8(premultiplied[0] * opacity),
        rounded_u8(premultiplied[1] * opacity),
        rounded_u8(premultiplied[2] * opacity),
        rounded_u8(alpha * opacity),
    )
}

#[cfg(test)]
fn rounded_u8(value: f64) -> u8 {
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "the finite inclusive u8 range clamp proves this cast"
    )]
    {
        value.round().clamp(0.0, 255.0) as u8
    }
}

fn premultiply(channel: u8, alpha: u8) -> u8 {
    u8::try_from((u16::from(channel) * u16::from(alpha) + 127) / 255).unwrap_or(u8::MAX)
}

fn scaled_alpha(alpha: u8, opacity: f64) -> u8 {
    let scaled = (f64::from(alpha) * opacity).round().clamp(0.0, 255.0);
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "the finite inclusive u8 range clamp proves this cast"
    )]
    {
        scaled as u8
    }
}

fn argb_bytes(red: u8, green: u8, blue: u8, alpha: u8) -> [u8; 4] {
    ((u32::from(alpha) << 24) | (u32::from(red) << 16) | (u32::from(green) << 8) | u32::from(blue))
        .to_ne_bytes()
}

#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "finite menu coordinates are clamped to the buffer edge before conversion"
)]
fn menu_edge_to_buffer(value: f64, offset: f64, scale: f64, limit: u32) -> u32 {
    ((value - offset) * scale)
        .round()
        .clamp(0.0, f64::from(limit)) as u32
}

#[allow(clippy::too_many_arguments)]
fn fill_argb_rect(
    target: &mut [u8],
    width: u32,
    height: u32,
    left: u32,
    top: u32,
    right: u32,
    bottom: u32,
    color: [u8; 4],
    cancellation: &PaintCancellation<'_>,
) -> PaintOutcome {
    let clipped_left = left.min(width);
    let clipped_right = right.min(width);
    for y in top.min(height)..bottom.min(height) {
        if cancellation.is_cancelled() {
            return PaintOutcome::Cancelled;
        }
        for x in clipped_left..clipped_right {
            if x != clipped_left
                && (x - clipped_left).is_multiple_of(PAINT_CANCELLATION_TILE_PIXELS_U32)
                && cancellation.is_cancelled()
            {
                return PaintOutcome::Cancelled;
            }
            put_argb(target, width, height, x, y, color);
        }
    }
    PaintOutcome::Completed
}

fn put_argb(target: &mut [u8], width: u32, height: u32, x: u32, y: u32, color: [u8; 4]) {
    if x >= width || y >= height {
        return;
    }
    let offset = (y as usize * width as usize + x as usize) * 4;
    target[offset..offset + 4].copy_from_slice(&color);
}

#[derive(Debug, Clone)]
struct OutputBinding {
    geometry: OutputGeometry,
    output: wl_output::WlOutput,
    buffer_scale: u32,
}

#[derive(Debug, Clone, Copy)]
struct PresentationLimits {
    maximum_dimension: u32,
    maximum_buffer_bytes: u64,
}

impl PresentationLimits {
    fn from_config(config: &Config) -> Self {
        Self {
            maximum_dimension: config.limits.maximum_image_dimension,
            maximum_buffer_bytes: config.limits.maximum_image_memory_bytes(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SurfaceGeometry {
    logical_width: u32,
    logical_height: u32,
    buffer_width: u32,
    buffer_height: u32,
    buffer_scale: u32,
    margin_left: i32,
    margin_top: i32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct PinSliceGeometry {
    surface: SurfaceGeometry,
    /// Offset of this output-local slice from the pin's global top-left.
    pin_offset_x: f64,
    pin_offset_y: f64,
    slice_width: f64,
    slice_height: f64,
    /// Unclipped logical size of the complete pin presentation.
    presentation_width: f64,
    presentation_height: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct InputRect {
    x: i32,
    y: i32,
    width: i32,
    height: i32,
}

impl InputRect {
    fn from_edges(left: i32, top: i32, right: i32, bottom: i32) -> Result<Self, String> {
        let width = right
            .checked_sub(left)
            .ok_or_else(|| "pin input rectangle width overflowed".to_owned())?;
        let height = bottom
            .checked_sub(top)
            .ok_or_else(|| "pin input rectangle height overflowed".to_owned())?;
        if left < 0 || top < 0 || width <= 0 || height <= 0 {
            return Err("pin input rectangle is empty or outside the surface".to_owned());
        }
        Ok(Self {
            x: left,
            y: top,
            width,
            height,
        })
    }

    fn right(self) -> i32 {
        self.x + self.width
    }

    fn bottom(self) -> i32 {
        self.y + self.height
    }

    fn contains(self, other: Self) -> bool {
        self.x <= other.x
            && self.y <= other.y
            && self.right() >= other.right()
            && self.bottom() >= other.bottom()
    }
}

fn full_input_rect(geometry: SurfaceGeometry) -> Result<InputRect, String> {
    let width = i32::try_from(geometry.logical_width)
        .map_err(|_| "pin input width exceeds Wayland limits".to_owned())?;
    let height = i32::try_from(geometry.logical_height)
        .map_err(|_| "pin input height exceeds Wayland limits".to_owned())?;
    InputRect::from_edges(0, 0, width, height)
}

#[cfg(test)]
fn pin_input_rectangles(
    source: &Image,
    geometry: SurfaceGeometry,
    _context_menu: Option<PinContextMenu>,
    dragging: bool,
    clickthrough: bool,
) -> Result<Vec<InputRect>, String> {
    pin_view_input_rectangles(
        ViewedImage {
            source,
            view: ReferenceView::new(source.width(), source.height()),
        },
        geometry,
        dragging,
        clickthrough,
    )
}

fn pin_view_input_rectangles(
    source: ViewedImage<'_>,
    geometry: SurfaceGeometry,
    dragging: bool,
    clickthrough: bool,
) -> Result<Vec<InputRect>, String> {
    if clickthrough {
        return Ok(Vec::new());
    }
    let bounds = full_input_rect(geometry)?;
    if dragging {
        return Ok(vec![bounds]);
    }

    let mut rectangles = match fine_alpha_input_rectangles_view(
        source,
        geometry,
        INPUT_REGION_ALPHA_RECTANGLE_BUDGET,
    )? {
        Some(rectangles) => rectangles,
        None => coarse_alpha_input_rectangles_view(
            source,
            geometry,
            INPUT_REGION_ALPHA_RECTANGLE_BUDGET,
        )?,
    };
    for rectangle in pin_border_input_rectangles(geometry)? {
        insert_input_rect(&mut rectangles, rectangle);
    }
    if rectangles.len() > MAX_INPUT_REGION_RECTANGLES {
        return Err(format!(
            "pin input region needs {} rectangles, above the fixed {} rectangle ceiling",
            rectangles.len(),
            MAX_INPUT_REGION_RECTANGLES
        ));
    }
    Ok(rectangles)
}

fn pin_border_input_rectangles(geometry: SurfaceGeometry) -> Result<Vec<InputRect>, String> {
    let bounds = full_input_rect(geometry)?;
    let thickness = i32::try_from(PIN_BORDER_LOGICAL_PIXELS)
        .map_err(|_| "pin border thickness exceeds Wayland limits".to_owned())?
        .min(bounds.width)
        .min(bounds.height);
    let inner_top = thickness;
    let inner_right = bounds.right().saturating_sub(thickness);
    let inner_bottom = bounds.bottom().saturating_sub(thickness);
    let mut rectangles = Vec::with_capacity(PIN_BORDER_INPUT_RECTANGLE_BUDGET);
    insert_input_rect(
        &mut rectangles,
        InputRect::from_edges(0, 0, bounds.right(), thickness)?,
    );
    insert_input_rect(
        &mut rectangles,
        InputRect::from_edges(0, inner_bottom, bounds.right(), bounds.bottom())?,
    );
    if inner_top < inner_bottom {
        insert_input_rect(
            &mut rectangles,
            InputRect::from_edges(0, inner_top, thickness, inner_bottom)?,
        );
        insert_input_rect(
            &mut rectangles,
            InputRect::from_edges(inner_right, inner_top, bounds.right(), inner_bottom)?,
        );
    }
    Ok(rectangles)
}

#[cfg(test)]
fn fine_alpha_input_rectangles(
    source: &Image,
    geometry: SurfaceGeometry,
    rectangle_budget: usize,
) -> Result<Option<Vec<InputRect>>, String> {
    fine_alpha_input_rectangles_view(
        ViewedImage {
            source,
            view: ReferenceView::new(source.width(), source.height()),
        },
        geometry,
        rectangle_budget,
    )
}

#[allow(
    clippy::cast_possible_truncation,
    reason = "loop indices are strictly bounded by validated u32 image extents"
)]
fn fine_alpha_input_rectangles_view(
    source: ViewedImage<'_>,
    geometry: SurfaceGeometry,
    rectangle_budget: usize,
) -> Result<Option<Vec<InputRect>>, String> {
    let source_width = usize::try_from(source.width())
        .map_err(|_| "pin source width does not fit usize".to_owned())?;
    let source_height = usize::try_from(source.height())
        .map_err(|_| "pin source height does not fit usize".to_owned())?;
    if source_width == 0 || source_height == 0 {
        return Err("pin source dimensions must be non-zero".to_owned());
    }
    let mut rectangles = Vec::new();
    let mut active = HashMap::<(i32, i32), usize>::new();
    for source_y in 0..source_height {
        let mut row_rectangles = Vec::<InputRect>::new();
        let mut source_x = 0;
        while source_x < source_width {
            while source_x < source_width && source.pixel(source_x as u32, source_y as u32)[3] == 0
            {
                source_x += 1;
            }
            let run_start = source_x;
            while source_x < source_width && source.pixel(source_x as u32, source_y as u32)[3] != 0
            {
                source_x += 1;
            }
            if run_start == source_x {
                continue;
            }
            let rectangle = mapped_dilated_input_rect(
                u32::try_from(run_start)
                    .map_err(|_| "pin alpha run start does not fit u32".to_owned())?,
                u32::try_from(source_y).map_err(|_| "pin alpha row does not fit u32".to_owned())?,
                u32::try_from(source_x)
                    .map_err(|_| "pin alpha run end does not fit u32".to_owned())?,
                u32::try_from(source_y + 1)
                    .map_err(|_| "pin alpha row end does not fit u32".to_owned())?,
                source.width(),
                source.height(),
                geometry,
            )?;
            append_horizontal_input_rect(&mut row_rectangles, rectangle)?;
            if row_rectangles.len() > rectangle_budget {
                return Ok(None);
            }
        }
        if !append_vertical_input_rectangles(
            &mut rectangles,
            &mut active,
            row_rectangles,
            rectangle_budget,
        )? {
            return Ok(None);
        }
    }
    Ok(Some(rectangles))
}

#[allow(
    clippy::cast_possible_truncation,
    reason = "loop indices are strictly bounded by validated u32 image extents"
)]
fn coarse_alpha_input_rectangles_view(
    source: ViewedImage<'_>,
    geometry: SurfaceGeometry,
    rectangle_budget: usize,
) -> Result<Vec<InputRect>, String> {
    let source_width = usize::try_from(source.width())
        .map_err(|_| "pin source width does not fit usize".to_owned())?;
    let source_height = usize::try_from(source.height())
        .map_err(|_| "pin source height does not fit usize".to_owned())?;
    if source_width == 0 || source_height == 0 || rectangle_budget == 0 {
        return Err("pin coarse input mask has invalid dimensions".to_owned());
    }
    let (grid_width, grid_height) = input_grid_dimensions(
        geometry.logical_width,
        geometry.logical_height,
        rectangle_budget,
    );
    let grid_len = grid_width
        .checked_mul(grid_height)
        .ok_or_else(|| "pin input grid length overflowed".to_owned())?;
    let mut occupied = vec![false; grid_len];
    for pixel_index in 0..source_width * source_height {
        if source.pixel(
            (pixel_index % source_width) as u32,
            (pixel_index / source_width) as u32,
        )[3] == 0
        {
            continue;
        }
        let source_x = pixel_index % source_width;
        let source_y = pixel_index / source_width;
        let grid_x = source_x
            .checked_mul(grid_width)
            .ok_or_else(|| "pin input grid x mapping overflowed".to_owned())?
            / source_width;
        let grid_y = source_y
            .checked_mul(grid_height)
            .ok_or_else(|| "pin input grid y mapping overflowed".to_owned())?
            / source_height;
        occupied[grid_y * grid_width + grid_x] = true;
    }

    let grid_width_u32 = u32::try_from(grid_width)
        .map_err(|_| "pin input grid width does not fit u32".to_owned())?;
    let grid_height_u32 = u32::try_from(grid_height)
        .map_err(|_| "pin input grid height does not fit u32".to_owned())?;
    let mut rectangles = Vec::new();
    let mut active = HashMap::<(i32, i32), usize>::new();
    for grid_y in 0..grid_height {
        let row = &occupied[grid_y * grid_width..(grid_y + 1) * grid_width];
        let mut row_rectangles = Vec::<InputRect>::new();
        let mut grid_x = 0;
        while grid_x < grid_width {
            while grid_x < grid_width && !row[grid_x] {
                grid_x += 1;
            }
            let run_start = grid_x;
            while grid_x < grid_width && row[grid_x] {
                grid_x += 1;
            }
            if run_start == grid_x {
                continue;
            }
            let rectangle = mapped_dilated_input_rect(
                u32::try_from(run_start)
                    .map_err(|_| "pin grid run start does not fit u32".to_owned())?,
                u32::try_from(grid_y).map_err(|_| "pin grid row does not fit u32".to_owned())?,
                u32::try_from(grid_x)
                    .map_err(|_| "pin grid run end does not fit u32".to_owned())?,
                u32::try_from(grid_y + 1)
                    .map_err(|_| "pin grid row end does not fit u32".to_owned())?,
                grid_width_u32,
                grid_height_u32,
                geometry,
            )?;
            append_horizontal_input_rect(&mut row_rectangles, rectangle)?;
        }
        let within_budget = append_vertical_input_rectangles(
            &mut rectangles,
            &mut active,
            row_rectangles,
            rectangle_budget,
        )?;
        debug_assert!(within_budget, "bounded input grid exceeded its cell count");
        if !within_budget {
            return Err("bounded pin input grid exceeded its rectangle budget".to_owned());
        }
    }
    Ok(rectangles)
}

fn input_grid_dimensions(width: u32, height: u32, cell_budget: usize) -> (usize, usize) {
    let mut best = (1, cell_budget.max(1));
    let mut best_score = (u64::MAX, usize::MAX);
    for columns in 1..=cell_budget.max(1) {
        let rows = (cell_budget / columns).max(1);
        let columns_u64 = u64::try_from(columns).unwrap_or(u64::MAX);
        let rows_u64 = u64::try_from(rows).unwrap_or(u64::MAX);
        let widest_cell = u64::from(width).div_ceil(columns_u64);
        let tallest_cell = u64::from(height).div_ceil(rows_u64);
        let score = (
            widest_cell.max(tallest_cell),
            cell_budget.saturating_sub(columns.saturating_mul(rows)),
        );
        if score < best_score {
            best = (columns, rows);
            best_score = score;
        }
    }
    best
}

fn mapped_dilated_input_rect(
    left: u32,
    top: u32,
    right: u32,
    bottom: u32,
    coordinate_width: u32,
    coordinate_height: u32,
    geometry: SurfaceGeometry,
) -> Result<InputRect, String> {
    let bounds = full_input_rect(geometry)?;
    let left = scaled_axis_floor(left, geometry.logical_width, coordinate_width)?;
    let top = scaled_axis_floor(top, geometry.logical_height, coordinate_height)?;
    let right = scaled_axis_ceil(right, geometry.logical_width, coordinate_width)?;
    let bottom = scaled_axis_ceil(bottom, geometry.logical_height, coordinate_height)?;
    InputRect::from_edges(
        left.saturating_sub(INPUT_REGION_DILATION_LOGICAL).max(0),
        top.saturating_sub(INPUT_REGION_DILATION_LOGICAL).max(0),
        right
            .saturating_add(INPUT_REGION_DILATION_LOGICAL)
            .min(bounds.right()),
        bottom
            .saturating_add(INPUT_REGION_DILATION_LOGICAL)
            .min(bounds.bottom()),
    )
}

fn scaled_axis_floor(value: u32, logical: u32, source: u32) -> Result<i32, String> {
    if source == 0 || value > source {
        return Err("pin input coordinate is outside its source axis".to_owned());
    }
    let scaled = u64::from(value) * u64::from(logical) / u64::from(source);
    i32::try_from(scaled).map_err(|_| "pin input coordinate exceeds Wayland limits".to_owned())
}

fn scaled_axis_ceil(value: u32, logical: u32, source: u32) -> Result<i32, String> {
    if source == 0 || value > source {
        return Err("pin input coordinate is outside its source axis".to_owned());
    }
    let numerator = u64::from(value) * u64::from(logical);
    let denominator = u64::from(source);
    let scaled = numerator / denominator + u64::from(numerator % denominator != 0);
    i32::try_from(scaled).map_err(|_| "pin input coordinate exceeds Wayland limits".to_owned())
}

fn append_horizontal_input_rect(
    row_rectangles: &mut Vec<InputRect>,
    rectangle: InputRect,
) -> Result<(), String> {
    if let Some(previous) = row_rectangles.last_mut()
        && previous.y == rectangle.y
        && previous.height == rectangle.height
        && rectangle.x <= previous.right()
    {
        let right = previous.right().max(rectangle.right());
        previous.width = right
            .checked_sub(previous.x)
            .ok_or_else(|| "pin input row merge overflowed".to_owned())?;
    } else {
        row_rectangles.push(rectangle);
    }
    Ok(())
}

fn append_vertical_input_rectangles(
    rectangles: &mut Vec<InputRect>,
    active: &mut HashMap<(i32, i32), usize>,
    row_rectangles: Vec<InputRect>,
    rectangle_budget: usize,
) -> Result<bool, String> {
    for rectangle in row_rectangles {
        let key = (rectangle.x, rectangle.right());
        if let Some(index) = active.get(&key).copied()
            && let Some(previous) = rectangles.get_mut(index)
            && rectangle.y <= previous.bottom()
        {
            let bottom = previous.bottom().max(rectangle.bottom());
            previous.height = bottom
                .checked_sub(previous.y)
                .ok_or_else(|| "pin input column merge overflowed".to_owned())?;
            continue;
        }
        if rectangles.len() >= rectangle_budget {
            return Ok(false);
        }
        let index = rectangles.len();
        rectangles.push(rectangle);
        active.insert(key, index);
    }
    Ok(true)
}

fn insert_input_rect(rectangles: &mut Vec<InputRect>, rectangle: InputRect) {
    if rectangles
        .iter()
        .any(|existing| existing.contains(rectangle))
    {
        return;
    }
    rectangles.retain(|existing| !rectangle.contains(*existing));
    rectangles.push(rectangle);
}

fn clip_input_rectangles_to_slice(
    rectangles: &[InputRect],
    geometry: PinSliceGeometry,
) -> Result<Vec<InputRect>, String> {
    let offset_x = checked_rounded_i32(geometry.pin_offset_x, "pin slice input x offset")?;
    let offset_y = checked_rounded_i32(geometry.pin_offset_y, "pin slice input y offset")?;
    let width = i32::try_from(geometry.surface.logical_width)
        .map_err(|_| "pin slice input width exceeds Wayland limits".to_owned())?;
    let height = i32::try_from(geometry.surface.logical_height)
        .map_err(|_| "pin slice input height exceeds Wayland limits".to_owned())?;
    let slice_right = offset_x
        .checked_add(width)
        .ok_or_else(|| "pin slice input right edge overflowed".to_owned())?;
    let slice_bottom = offset_y
        .checked_add(height)
        .ok_or_else(|| "pin slice input bottom edge overflowed".to_owned())?;
    let mut clipped = Vec::with_capacity(rectangles.len());
    for rectangle in rectangles {
        let left = rectangle.x.max(offset_x);
        let top = rectangle.y.max(offset_y);
        let right = rectangle.right().min(slice_right);
        let bottom = rectangle.bottom().min(slice_bottom);
        if left >= right || top >= bottom {
            continue;
        }
        clipped.push(InputRect::from_edges(
            left - offset_x,
            top - offset_y,
            right - offset_x,
            bottom - offset_y,
        )?);
    }
    Ok(clipped)
}

fn pin_layer_input_rectangles(
    rectangles: &[InputRect],
    geometry: PinSliceGeometry,
) -> Result<Vec<InputRect>, String> {
    clip_input_rectangles_to_slice(rectangles, geometry)?
        .into_iter()
        .map(|rectangle| {
            Ok(InputRect {
                x: rectangle
                    .x
                    .checked_add(geometry.surface.margin_left)
                    .ok_or_else(|| "pin input x overflowed".to_owned())?,
                y: rectangle
                    .y
                    .checked_add(geometry.surface.margin_top)
                    .ok_or_else(|| "pin input y overflowed".to_owned())?,
                ..rectangle
            })
        })
        .collect()
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct FramePacer {
    frame_pending: bool,
    redraw_pending: bool,
}

impl FramePacer {
    fn request_draw(&mut self, buffer_available: bool) -> bool {
        if self.frame_pending || !buffer_available {
            self.redraw_pending = true;
            return false;
        }
        self.redraw_pending = false;
        true
    }

    fn committed(&mut self) {
        self.frame_pending = true;
    }

    fn draw_cancelled(&mut self) {
        self.redraw_pending = true;
    }

    fn frame_done(&mut self) {
        self.frame_pending = false;
    }

    fn needs_retry(self) -> bool {
        self.redraw_pending && !self.frame_pending
    }
}

impl SurfaceGeometry {
    fn viewport_destination(self) -> Result<[i32; 2], String> {
        Ok([
            i32::try_from(self.logical_width)
                .map_err(|_| "pin viewport width exceeds i32".to_owned())?,
            i32::try_from(self.logical_height)
                .map_err(|_| "pin viewport height exceeds i32".to_owned())?,
        ])
    }

    fn buffer_len(self) -> Result<usize, String> {
        u64::from(self.buffer_width)
            .checked_mul(u64::from(self.buffer_height))
            .and_then(|pixels| pixels.checked_mul(4))
            .and_then(|bytes| usize::try_from(bytes).ok())
            .ok_or_else(|| "pin presentation buffer length overflowed".to_owned())
    }

    fn pool_len(self) -> Result<usize, String> {
        self.buffer_len()?
            .checked_add(63)
            .map(|length| length & !63)
            .ok_or_else(|| "pin presentation pool length overflowed".to_owned())
    }
}

#[derive(Debug)]
struct PinBuffer {
    pool: SlotPool,
    memory: ImageMemoryReservation,
    buffer: Option<Buffer>,
    // Separate release tracking for a second attachment of the same pixels.
    crop_buffer: Option<Buffer>,
}

#[derive(Debug)]
struct PinTransparentBacking {
    pool: SlotPool,
    slot: Slot,
    memory: ImageMemoryReservation,
}

impl PinTransparentBacking {
    fn new(shm: &Shm, budget: &ImageMemoryBudget) -> Result<Self, String> {
        let memory = budget
            .try_reserve(PIN_TRANSPARENT_POOL_BYTES as u64)
            .map_err(|error| error.to_string())?;
        let mut pool = SlotPool::new(PIN_TRANSPARENT_POOL_BYTES, shm)
            .map_err(|error| format!("could not create transparent pin backing: {error}"))?;
        let slot = pool
            .new_slot(4)
            .map_err(|error| format!("could not allocate transparent pin pixel: {error}"))?;
        pool.canvas(&slot)
            .ok_or_else(|| "transparent pin backing is unavailable".to_owned())?
            .fill(0);
        Ok(Self { pool, slot, memory })
    }

    fn create_buffer(&mut self) -> Result<Buffer, String> {
        // Each surface has its own wl_buffer release tracking, but all refer
        // to the same immutable pixel. Never write this slot after mapping.
        self.pool
            .create_buffer_in(&self.slot, 1, 1, 4, wl_shm::Format::Argb8888)
            .map_err(|error| format!("could not create transparent pin buffer: {error}"))
    }
}

impl PinBuffer {
    fn compositor_is_using(&self) -> bool {
        self.buffer
            .as_ref()
            .is_some_and(|buffer| buffer.slot().has_active_buffers())
    }

    fn reattach(&self, image: &wl_surface::WlSurface) -> bool {
        [&self.buffer, &self.crop_buffer]
            .into_iter()
            .flatten()
            .any(|buffer| buffer.attach_to(image).is_ok())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PinKeyboardState {
    AwaitingMap,
    Passive,
    OnDemand,
}

#[derive(Debug)]
struct PinLayer {
    layer: PinShellSurface,
    viewport: WpViewport,
    root_buffer: Buffer,
    output: wl_output::WlOutput,
    configured: bool,
    mapped: bool,
    keyboard_state: PinKeyboardState,
    geometry: SurfaceGeometry,
    input_rectangles: Vec<InputRect>,
}

impl Drop for PinLayer {
    fn drop(&mut self) {
        self.viewport.destroy();
    }
}

// The source is immutable for the lifetime of a pin. Track the remaining
// paint inputs separately from its placement: menu hover, keyboard focus and
// layer configuration must not allocate or repaint a second full-size image.
#[derive(Debug, Clone, Copy, PartialEq)]
struct PinPaintState {
    opacity: f64,
    view: ReferenceView,
    crop: Option<CropSelection>,
    handle: Option<Handle>,
}

#[derive(Debug)]
struct PinView {
    swapchain: gpu::Swapchain,
    image: wl_surface::WlSurface,
    subsurface: wl_subsurface::WlSubsurface,
    viewport: WpViewport,
    // Only allocate the second pool if a repaint overlaps compositor use.
    // Admission still checks the worst case on every intersecting output.
    buffers: [Option<PinBuffer>; PIN_BUFFER_COUNT],
    image_mapped: bool,
    presented: bool,
    frame_generation: u64,
    pacer: FramePacer,
    geometry: Option<PinSliceGeometry>,
    displayed_geometry: Option<PinSliceGeometry>,
    displayed_complete_image: bool,
    displayed_paint: Option<PinPaintState>,
    // Only valid while the slot still contains the last committed pixels.
    displayed_buffer: Option<usize>,
    input_rectangles: Vec<InputRect>,
}

impl PinView {
    fn discard_idle_back_buffer(&mut self) {
        let Some(front) = self.displayed_buffer else {
            return;
        };
        // Reuse both slots during a stream of redraws. The displayed slot may
        // be needed for a viewport-only reattach even after wl_buffer.release.
        if self.pacer.frame_pending || self.pacer.redraw_pending {
            return;
        }
        for (index, slot) in self.buffers.iter_mut().enumerate() {
            if index != front && slot.as_ref().is_some_and(|b| !b.compositor_is_using()) {
                *slot = None;
            }
        }
    }

    fn set_crop_and_position(
        &self,
        geometry: PinSliceGeometry,
        backing: SurfaceGeometry,
        complete_image: bool,
        [width, height]: [i32; 2],
    ) {
        if complete_image {
            let [x, y, width, height] = pin_viewport_source(geometry, backing);
            self.viewport.set_source(x, y, width, height);
        } else {
            self.viewport.set_source(-1.0, -1.0, -1.0, -1.0);
        }
        self.viewport.set_destination(width, height);
        self.subsurface
            .set_position(geometry.surface.margin_left, geometry.surface.margin_top);
    }
}

impl Drop for PinView {
    fn drop(&mut self) {
        self.swapchain.release();
        self.viewport.destroy();
        self.subsurface.destroy();
        self.image.destroy();
    }
}

#[derive(Debug)]
struct PinMenuView {
    pin_id: PinId,
    layer: PinShellSurface,
    pool: SlotPool,
    _pool_memory: ImageMemoryReservation,
    buffer: Option<Buffer>,
    #[cfg(feature = "gnome")]
    placeholder: Option<Buffer>,
    #[cfg(feature = "gnome")]
    placeholder_mapped: bool,
    configured: bool,
    pacer: FramePacer,
    geometry: SurfaceGeometry,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct PinViewKey {
    pin_id: PinId,
    output_id: String,
}

#[derive(Debug, Default)]
struct PendingAdds {
    ids: HashSet<PinId>,
}

#[derive(Debug, Clone, Copy)]
struct VisibilityBarrier {
    generation: u64,
    hidden: bool,
}

#[derive(Debug, Clone)]
struct CoreCopyTrigger {
    seat: wl_seat::WlSeat,
    serial: u32,
}

#[derive(Debug)]
struct PendingCoreCopy<T> {
    pin_id: PinId,
    trigger: T,
}

#[derive(Debug)]
struct CoreCopyCorrelations<T> {
    pending: HashMap<u64, PendingCoreCopy<T>>,
    next_request_id: u64,
}

impl<T> Default for CoreCopyCorrelations<T> {
    fn default() -> Self {
        Self {
            pending: HashMap::new(),
            next_request_id: 1,
        }
    }
}

impl<T> CoreCopyCorrelations<T> {
    fn retain(&mut self, pin_id: PinId, trigger: T) -> Option<u64> {
        if self.pending.len() >= MAX_PENDING_CORE_COPY_REQUESTS {
            return None;
        }
        let request_id = self.next_request_id;
        self.next_request_id = request_id.checked_add(1)?;
        self.pending
            .insert(request_id, PendingCoreCopy { pin_id, trigger });
        Some(request_id)
    }

    fn take(&mut self, request_id: u64, pin_id: PinId) -> Option<T> {
        let pending = self.pending.remove(&request_id)?;
        (pending.pin_id == pin_id).then_some(pending.trigger)
    }

    fn discard(&mut self, request_id: u64) {
        self.pending.remove(&request_id);
    }
}

fn retain_core_copy_correlation<T>(
    correlations: &mut CoreCopyCorrelations<T>,
    pin_id: PinId,
    trigger: Option<T>,
    core_context_available: bool,
) -> Option<u64> {
    if !core_context_available {
        return None;
    }
    correlations.retain(pin_id, trigger?)
}

fn core_copy_release_serial(kind: &PointerEventKind) -> Option<u32> {
    match kind {
        PointerEventKind::Release { serial, .. } => Some(*serial),
        _ => None,
    }
}

fn pin_file_drag_serial(
    control_modifier: bool,
    context_menu_open: bool,
    kind: &PointerEventKind,
) -> Option<u32> {
    match kind {
        PointerEventKind::Press {
            button: BTN_LEFT,
            serial,
            ..
        } if control_modifier && !context_menu_open => Some(*serial),
        _ => None,
    }
}

fn lock_core_copy_correlations<T>(
    correlations: &Mutex<CoreCopyCorrelations<T>>,
) -> std::sync::MutexGuard<'_, CoreCopyCorrelations<T>> {
    correlations
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// A terminal pin event whose preceding surface unmap must have reached the
/// compositor before the event is exposed to the daemon owner.
#[derive(Debug, Clone)]
struct SurfaceAcknowledgementBarrier {
    event: PinSurfaceEvent,
}

impl SurfaceAcknowledgementBarrier {
    fn acknowledged(&self) -> PinSurfaceEvent {
        self.event.clone()
    }
}

fn next_surface_acknowledgement_barrier(
    deferred: &mut VecDeque<PinSurfaceEvent>,
) -> Option<SurfaceAcknowledgementBarrier> {
    deferred
        .pop_front()
        .map(|event| SurfaceAcknowledgementBarrier { event })
}

impl PendingAdds {
    fn start(&mut self, pin_id: PinId) {
        self.ids.insert(pin_id);
    }

    fn cancel(&mut self, pin_id: PinId) -> bool {
        self.ids.remove(&pin_id)
    }

    fn contains(&self, pin_id: PinId) -> bool {
        self.ids.contains(&pin_id)
    }

    fn presented(&mut self, pin_id: PinId, configured: bool, buffer_committed: bool) -> bool {
        configured && buffer_committed && self.cancel(pin_id)
    }
}

struct PinRuntime {
    registry_state: RegistryState,
    seat_state: SeatState,
    output_state: OutputState,
    compositor: CompositorState,
    subcompositor: SubcompositorState,
    viewporter: WpViewporter,
    layer_shell: PinShell,
    shm: Shm,
    model: PinModel,
    limits: PresentationLimits,
    memory_budget: ImageMemoryBudget,
    transparent_backing: Option<PinTransparentBacking>,
    outputs: Vec<OutputBinding>,
    layers: HashMap<String, PinLayer>,
    views: HashMap<PinViewKey, PinView>,
    stacking: Vec<PinId>,
    pointer_pin: Option<PinId>,
    // Detached surfaces can still have buffers in use by the compositor.
    // Keep their pools and reservations alive until wl_buffer.release.
    retired_buffers: Vec<PinBuffer>,
    pending_presentations: HashSet<PinId>,
    menu_view: Option<PinMenuView>,
    menu_painter: Option<Painter>,
    menu_theme: ovenling_ui::Appearance,
    theme_context: egui::Context,
    pending_adds: PendingAdds,
    deferred_surface_acknowledgements: VecDeque<PinSurfaceEvent>,
    visibility_generation: u64,
    pointers: Vec<(wl_seat::WlSeat, ThemedPointer<()>)>,
    keyboards: Vec<(wl_seat::WlSeat, wl_keyboard::WlKeyboard)>,
    focused_pin: Option<PinId>,
    focused_surface: Option<wl_surface::WlSurface>,
    control_modifier: bool,
    shift_modifier: bool,
    core_clipboard: Option<CoreClipboardConnection>,
    data_device_manager: Option<DataDeviceManagerState>,
    data_devices: Vec<PinDataDevice>,
    active_file_drag: Option<PinFileDrag>,
    drag_writer: PinDragWriter,
    current_core_copy_trigger: Option<CoreCopyTrigger>,
    core_copy_correlations: Arc<Mutex<CoreCopyCorrelations<CoreCopyTrigger>>>,
    commands: Receiver<PinSurfaceCommand>,
    events: PinEventSender,
    stop: Arc<AtomicBool>,
    pending_draw_invalidations: Arc<AtomicUsize>,
    fatal: Option<String>,
}

#[derive(Debug, Clone)]
struct PinEventSender {
    sender: SyncSender<PinSurfaceEvent>,
    owner_wake: EventNotifier,
}

struct PinCompletionWake {
    published: Arc<AtomicBool>,
    owner_wake: EventNotifier,
}

impl Drop for PinCompletionWake {
    fn drop(&mut self) {
        self.published.store(true, Ordering::Release);
        self.owner_wake.notify();
    }
}

impl PinEventSender {
    fn try_send(&self, event: PinSurfaceEvent) -> Result<(), TrySendError<PinSurfaceEvent>> {
        self.sender.try_send(event).inspect(|()| {
            self.owner_wake.notify();
        })
    }
}

impl std::fmt::Debug for PinRuntime {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PinRuntime")
            .field("model", &self.model)
            .field("limits", &self.limits)
            .field("outputs", &self.outputs)
            .field("views", &self.views)
            .field("pointers", &self.pointers.len())
            .field("data_devices", &self.data_devices.len())
            .field("active_file_drag", &self.active_file_drag)
            .field("fatal", &self.fatal)
            .finish_non_exhaustive()
    }
}

#[allow(clippy::too_many_arguments)]
fn pin_thread_main(
    config: &Config,
    commands: Receiver<PinSurfaceCommand>,
    events: PinEventSender,
    ready: &SyncSender<Result<(), PinStartupFailure>>,
    wake: &UnixStream,
    stop: Arc<AtomicBool>,
    pending_draw_invalidations: Arc<AtomicUsize>,
    memory_budget: ImageMemoryBudget,
    core_copy_correlations: Arc<Mutex<CoreCopyCorrelations<CoreCopyTrigger>>>,
) -> Result<(), String> {
    if ovenling_hotkeys::x11_session() {
        return x11::run(
            config,
            &commands,
            &events,
            ready,
            wake,
            &stop,
            &pending_draw_invalidations,
            &memory_budget,
        );
    }
    let initialized = PinRuntime::connect(
        config,
        commands,
        events,
        stop,
        pending_draw_invalidations,
        memory_budget,
        core_copy_correlations,
    );
    let (connection, mut event_queue, mut runtime) = match initialized {
        Ok(initialized) => initialized,
        Err(error) => {
            let reason = error.to_string();
            let _ = ready.send(Err(error));
            return Err(reason);
        }
    };
    if ready.send(Ok(())).is_err() {
        runtime.teardown();
        return Err("pin manager owner disconnected during startup".to_owned());
    }

    let run_result = drive_pin_runtime(&connection, &mut event_queue, &mut runtime, wake);
    if let Err(reason) = &run_result {
        runtime.emit_best_effort(PinSurfaceEvent::Disconnected {
            reason: reason.clone(),
        });
    }
    runtime.teardown();
    let _ = connection.flush();
    runtime.emit_best_effort(PinSurfaceEvent::Stopped);
    run_result
}

fn pin_connection_error(error: &DiscoveryError) -> PinStartupFailure {
    match error {
        DiscoveryError::Timeout { .. } => PinStartupFailure::Timeout,
        DiscoveryError::Cancelled => PinStartupFailure::Cancelled,
        _ => PinStartupFailure::Failed(format!(
            "could not connect to the Wayland compositor: {error}"
        )),
    }
}

fn pin_watchdog_error(
    operation: &'static str,
    error: &WaylandSetupWatchdogError,
) -> PinStartupFailure {
    PinStartupFailure::Failed(format!("pin {operation} watchdog failed: {error}"))
}

fn pin_watchdog_outcome(
    outcome: WaylandSetupWatchdogOutcome,
    operation: &'static str,
) -> Result<(), PinStartupFailure> {
    match outcome {
        WaylandSetupWatchdogOutcome::Disarmed => Ok(()),
        WaylandSetupWatchdogOutcome::TimedOut => Err(PinStartupFailure::Timeout),
        WaylandSetupWatchdogOutcome::Cancelled => Err(PinStartupFailure::Cancelled),
        WaylandSetupWatchdogOutcome::SocketShutdownFailed {
            interruption,
            error,
        } => Err(PinStartupFailure::Failed(format!(
            "pin {operation} could not interrupt the Wayland socket after {interruption:?}: {error}"
        ))),
    }
}

impl PinRuntime {
    fn connect(
        config: &Config,
        commands: Receiver<PinSurfaceCommand>,
        events: PinEventSender,
        stop: Arc<AtomicBool>,
        pending_draw_invalidations: Arc<AtomicUsize>,
        memory_budget: ImageMemoryBudget,
        core_copy_correlations: Arc<Mutex<CoreCopyCorrelations<CoreCopyTrigger>>>,
    ) -> Result<(Connection, EventQueue<Self>, Self), PinStartupFailure> {
        let connection = connect_wayland_to_env_cancellable(STARTUP_TIMEOUT, &stop)
            .map_err(|error| pin_connection_error(&error))?;
        let registry_watchdog =
            WaylandSetupWatchdog::arm_cancellable(&connection, STARTUP_TIMEOUT, Arc::clone(&stop))
                .map_err(|error| pin_watchdog_error("registry initialization", &error))?;
        let registry_result = registry_queue_init::<Self>(&connection);
        let registry_outcome = registry_watchdog
            .disarm()
            .map_err(|error| pin_watchdog_error("registry initialization", &error))?;
        pin_watchdog_outcome(registry_outcome, "registry initialization")?;
        let (globals, mut event_queue) = registry_result.map_err(|error| {
            PinStartupFailure::Failed(format!(
                "could not initialize the Wayland registry: {error}"
            ))
        })?;
        let queue_handle = event_queue.handle();
        let compositor = CompositorState::bind(&globals, &queue_handle).map_err(|error| {
            PinStartupFailure::Failed(format!("wl_compositor is unavailable: {error}"))
        })?;
        let subcompositor =
            SubcompositorState::bind(compositor.wl_compositor().clone(), &globals, &queue_handle)
                .map_err(|error| {
                PinStartupFailure::Failed(format!("wl_subcompositor is unavailable: {error}"))
            })?;
        let viewporter = globals.bind(&queue_handle, 1..=1, ()).map_err(|error| {
            PinStartupFailure::Failed(format!("wp_viewporter is unavailable: {error}"))
        })?;
        let layer_shell = PinShell::bind(&globals, &queue_handle).map_err(|error| {
            PinStartupFailure::Failed(format!("wlr layer shell is unavailable: {error}"))
        })?;
        let shm = Shm::bind(&globals, &queue_handle).map_err(|error| {
            PinStartupFailure::Failed(format!("wl_shm is unavailable: {error}"))
        })?;
        let registry_state = RegistryState::new(&globals);
        let seat_state = SeatState::new(&globals, &queue_handle);
        let output_state = OutputState::new(&globals, &queue_handle);
        let core_clipboard = CoreClipboardConnection::from_globals(&connection, &globals);
        let data_device_manager = DataDeviceManagerState::bind(&globals, &queue_handle).ok();
        let drag_writer = PinDragWriter::spawn(events.clone())?;
        let model = PinModel::new(config).map_err(|error| {
            PinStartupFailure::Failed(format!("could not initialize the pin store: {error}"))
        })?;
        let limits = PresentationLimits::from_config(config);
        let mut menu_theme = ovenling_ui::Appearance::default();
        let theme_context = egui::Context::default();
        menu_theme.dark(&theme_context);
        let mut runtime = Self {
            menu_theme,
            theme_context,
            menu_painter: None,
            registry_state,
            seat_state,
            output_state,
            compositor,
            subcompositor,
            viewporter,
            layer_shell,
            shm,
            model,
            limits,
            memory_budget,
            transparent_backing: None,
            outputs: Vec::new(),
            layers: HashMap::new(),
            views: HashMap::new(),
            stacking: Vec::new(),
            pointer_pin: None,
            retired_buffers: Vec::new(),
            pending_presentations: HashSet::new(),
            menu_view: None,
            pending_adds: PendingAdds::default(),
            deferred_surface_acknowledgements: VecDeque::new(),
            visibility_generation: 0,
            pointers: Vec::new(),
            keyboards: Vec::new(),
            focused_pin: None,
            focused_surface: None,
            control_modifier: false,
            shift_modifier: false,
            core_clipboard,
            data_device_manager,
            data_devices: Vec::new(),
            active_file_drag: None,
            drag_writer,
            current_core_copy_trigger: None,
            core_copy_correlations,
            commands,
            events,
            stop,
            pending_draw_invalidations,
            fatal: None,
        };
        let output_watchdog = WaylandSetupWatchdog::arm_cancellable(
            &connection,
            STARTUP_TIMEOUT,
            Arc::clone(&runtime.stop),
        )
        .map_err(|error| pin_watchdog_error("output discovery", &error))?;
        let output_result = event_queue.roundtrip(&mut runtime);
        let output_outcome = output_watchdog
            .disarm()
            .map_err(|error| pin_watchdog_error("output discovery", &error))?;
        pin_watchdog_outcome(output_outcome, "output discovery")?;
        output_result.map_err(|error| {
            PinStartupFailure::Failed(format!("pin output discovery failed: {error}"))
        })?;
        if runtime.stop.load(Ordering::Acquire) {
            return Err(PinStartupFailure::Cancelled);
        }
        runtime
            .refresh_outputs(&queue_handle)
            .map_err(PinStartupFailure::Failed)?;
        Ok((connection, event_queue, runtime))
    }

    fn process_commands(
        &mut self,
        connection: &Connection,
        queue_handle: &QueueHandle<Self>,
    ) -> Result<(), String> {
        loop {
            match self.commands.try_recv() {
                Ok(PinSurfaceCommand::Add {
                    pin,
                    source,
                    source_memory,
                }) => {
                    let pin_id = pin.id();
                    if !self
                        .outputs
                        .iter()
                        .any(|output| output.geometry.stable_id == pin.output_id())
                    {
                        self.emit(PinSurfaceEvent::CommandFailed {
                            pin_id: Some(pin_id),
                            operation: "add",
                            reason: format!("pin output {} is unavailable", pin.output_id()),
                        });
                        continue;
                    }
                    match self.model.add_budgeted(pin, source, source_memory) {
                        Ok(pin_id) => {
                            self.pending_adds.start(pin_id);
                            if let Err(error) = self.validate_presentation_budget() {
                                self.pending_adds.cancel(pin_id);
                                let _ = self.model.remove(pin_id);
                                self.emit(PinSurfaceEvent::CommandFailed {
                                    pin_id: Some(pin_id),
                                    operation: "add",
                                    reason: error,
                                });
                                continue;
                            }
                            if !self.model.hidden
                                && let Err(error) = self.sync_surface(pin_id, queue_handle)
                            {
                                self.pending_adds.cancel(pin_id);
                                let _ = self.model.remove(pin_id);
                                self.drop_surface(pin_id);
                                self.defer_surface_acknowledgement(
                                    PinSurfaceEvent::CommandFailed {
                                        pin_id: Some(pin_id),
                                        operation: "add",
                                        reason: error,
                                    },
                                );
                            }
                        }
                        Err(error) => self.emit(PinSurfaceEvent::CommandFailed {
                            pin_id: Some(pin_id),
                            operation: "add",
                            reason: error.to_string(),
                        }),
                    }
                }
                Ok(PinSurfaceCommand::Remove { pin_id }) => {
                    self.acknowledge_draw_invalidation();
                    if self
                        .active_file_drag
                        .as_ref()
                        .is_some_and(|drag| drag.pin_id == pin_id)
                    {
                        self.active_file_drag = None;
                    }
                    match self.model.remove(pin_id) {
                        Ok(_) => {
                            let was_pending = self.pending_adds.cancel(pin_id);
                            self.drop_surface(pin_id);
                            if was_pending {
                                self.defer_surface_acknowledgement(
                                    PinSurfaceEvent::CommandFailed {
                                        pin_id: Some(pin_id),
                                        operation: "add",
                                        reason: "the new pin was removed before first presentation"
                                            .to_owned(),
                                    },
                                );
                            } else {
                                self.defer_surface_acknowledgement(PinSurfaceEvent::Removed {
                                    pin_id,
                                });
                            }
                        }
                        Err(error) => self.emit(PinSurfaceEvent::CommandFailed {
                            pin_id: Some(pin_id),
                            operation: "remove",
                            reason: error.to_string(),
                        }),
                    }
                }
                Ok(PinSurfaceCommand::HideAll) => {
                    self.acknowledge_draw_invalidation();
                    self.active_file_drag = None;
                    self.model.set_hidden(true);
                    self.drop_all_surfaces();
                    self.request_visibility_barrier(connection, queue_handle, true)?;
                }
                Ok(PinSurfaceCommand::ShowAll) => {
                    self.model.set_hidden(false);
                    if let Err(error) = self.synchronize_all_surfaces(queue_handle) {
                        self.fatal = Some(error);
                        return Ok(());
                    }
                    self.request_visibility_barrier(connection, queue_handle, false)?;
                }
                Ok(PinSurfaceCommand::UpdateConfig { config }) => {
                    match self.update_config(&config) {
                        Ok(()) => self.emit(PinSurfaceEvent::ConfigurationUpdated),
                        Err(reason) => self.emit(PinSurfaceEvent::CommandFailed {
                            pin_id: None,
                            operation: "update config",
                            reason,
                        }),
                    }
                }
                Ok(PinSurfaceCommand::ClaimCoreClipboard {
                    pin_id,
                    copy_request_id,
                    request,
                }) => {
                    let trigger = lock_core_copy_correlations(&self.core_copy_correlations)
                        .take(copy_request_id, pin_id);
                    match (trigger, self.core_clipboard.as_ref()) {
                        (Some(trigger), Some(context)) => {
                            let _ =
                                request.claim(context, &trigger.seat, trigger.serial, &self.stop);
                        }
                        _ => request.reject(ClipboardFailure::InvalidCoreClaim),
                    }
                }
                Ok(PinSurfaceCommand::RestoreInteraction { reply }) => {
                    let (restored, effects) = self.model.restore_interaction();
                    let result = self
                        .apply_effects(effects, queue_handle)
                        .and_then(|()| {
                            connection.flush().map_err(|error| {
                                format!("could not flush restored pin input regions: {error}")
                            })
                        })
                        .map(|()| restored);
                    let fatal = result.as_ref().err().cloned();
                    let _ = reply.send(result);
                    if let Some(reason) = fatal {
                        self.fatal = Some(reason);
                        return Ok(());
                    }
                }
                Ok(PinSurfaceCommand::Outputs { reply }) => {
                    let _ = reply.send(self.output_geometries());
                }
                Ok(PinSurfaceCommand::Shutdown) | Err(TryRecvError::Disconnected) => {
                    self.stop.store(true, Ordering::Release);
                    return Ok(());
                }
                Err(TryRecvError::Empty) => return Ok(()),
            }
        }
    }

    fn acknowledge_draw_invalidation(&self) {
        let result = self.pending_draw_invalidations.fetch_update(
            Ordering::AcqRel,
            Ordering::Acquire,
            |pending| pending.checked_sub(1),
        );
        debug_assert!(result.is_ok(), "queued draw invalidation was not counted");
    }

    fn refresh_outputs(&mut self, queue_handle: &QueueHandle<Self>) -> Result<(), String> {
        self.refresh_outputs_excluding(queue_handle, None)
    }

    fn refresh_outputs_excluding(
        &mut self,
        queue_handle: &QueueHandle<Self>,
        removed: Option<&wl_output::WlOutput>,
    ) -> Result<(), String> {
        let mut outputs = Vec::new();
        for output in self.output_state.outputs() {
            if removed == Some(&output) {
                continue;
            }
            let Some(info) = self.output_state.info(&output) else {
                continue;
            };
            let Some((logical_x, logical_y)) = info.logical_position else {
                continue;
            };
            let Some((logical_width, logical_height)) = info.logical_size else {
                continue;
            };
            if logical_width <= 0 || logical_height <= 0 {
                continue;
            }
            let stable_id = info
                .name
                .clone()
                .unwrap_or_else(|| format!("wl-output-{}", info.id));
            if outputs
                .iter()
                .any(|known: &OutputBinding| known.geometry.stable_id == stable_id)
            {
                return Err(format!("duplicate pin output identifier {stable_id}"));
            }
            let logical_rect = rolling_pin_core::Rect::from_xywh(
                f64::from(logical_x),
                f64::from(logical_y),
                f64::from(logical_width),
                f64::from(logical_height),
            )
            .map_err(|error| format!("invalid pin output geometry: {error}"))?;
            let geometry = OutputGeometry::new(stable_id, logical_rect)
                .map_err(|error| format!("invalid pin output: {error}"))?;
            outputs.push(OutputBinding {
                geometry,
                output,
                buffer_scale: u32::try_from(info.scale_factor.max(1))
                    .map_err(|_| "output buffer scale does not fit u32".to_owned())?,
            });
        }
        let topology_changed = self.outputs.len() != outputs.len()
            || self.outputs.iter().any(|old| {
                !outputs.iter().any(|new| {
                    new.output == old.output
                        && new.geometry == old.geometry
                        && new.buffer_scale == old.buffer_scale
                })
            });
        self.outputs = outputs;
        let pointer_effects = if topology_changed {
            self.model.cancel_pointer_interaction()
        } else {
            Vec::new()
        };
        let geometries = self.output_geometries();
        let effects = self
            .model
            .reconcile_outputs(&geometries)
            .map_err(|error| format!("could not reconcile pin outputs: {error}"))?;
        self.validate_presentation_budget()?;
        self.apply_effects(pointer_effects, queue_handle)?;
        self.apply_effects(effects, queue_handle)?;
        self.synchronize_all_surfaces(queue_handle)
    }

    fn request_visibility_barrier(
        &mut self,
        connection: &Connection,
        queue_handle: &QueueHandle<Self>,
        hidden: bool,
    ) -> Result<(), String> {
        self.visibility_generation = self
            .visibility_generation
            .checked_add(1)
            .ok_or_else(|| "pin visibility generation overflowed".to_owned())?;
        connection.display().sync(
            queue_handle,
            VisibilityBarrier {
                generation: self.visibility_generation,
                hidden,
            },
        );
        connection
            .flush()
            .map_err(|error| format!("could not flush pin visibility change: {error}"))
    }

    fn output_geometries(&self) -> Vec<OutputGeometry> {
        self.outputs
            .iter()
            .map(|output| output.geometry.clone())
            .collect()
    }

    fn validate_presentation_budget(&self) -> Result<(), String> {
        self.validate_presentation_budget_for(&self.model.store, self.limits)
    }

    fn validate_presentation_budget_for(
        &self,
        store: &PinStore,
        limits: PresentationLimits,
    ) -> Result<(), String> {
        self.presentation_bytes_for(store, limits).map(|_| ())
    }

    fn presentation_bytes_for(
        &self,
        store: &PinStore,
        limits: PresentationLimits,
    ) -> Result<u64, String> {
        let mut total = store.source_memory_bytes();
        if total > limits.maximum_buffer_bytes {
            return Err(format!(
                "pin source images need {total} bytes, above the {} byte limit",
                limits.maximum_buffer_bytes
            ));
        }
        if !store.is_empty() {
            total = add_pool_bytes_to_budget(
                total,
                PIN_TRANSPARENT_POOL_BYTES as u64,
                limits.maximum_buffer_bytes,
            )?;
        }
        let outputs = self
            .outputs
            .iter()
            .map(|output| (&output.geometry, output.buffer_scale))
            .collect::<Vec<_>>();
        for pin in store.pins() {
            total = add_pin_slices_to_budget(total, pin, &outputs, limits)?;
        }
        Ok(total)
    }

    fn validate_interaction_budget(&self) -> Result<(), String> {
        let projected = self.presentation_bytes_for(&self.model.store, self.limits)?;
        let mut current_pins = self.model.store.source_memory_bytes();
        // A direct view can release its swapchain and use the projected
        // shared-memory buffers if a larger swapchain no longer fits.
        for view in self.views.values() {
            current_pins = current_pins.saturating_add(view.swapchain.bytes());
        }
        for buffer in self
            .views
            .values()
            .flat_map(|view| view.buffers.iter().flatten())
        {
            current_pins = current_pins.saturating_add(buffer.memory.bytes());
        }
        if let Some(backing) = &self.transparent_backing {
            current_pins = current_pins.saturating_add(backing.memory.bytes());
        }
        // The global budget also covers retained drag files, menus, detached
        // buffers and other subsystems. They remain live while this pin moves
        // or changes size and must be included in the prospective limit.
        let other_live = self.memory_budget.in_use().saturating_sub(current_pins);
        add_pool_bytes_to_budget(projected, other_live, self.limits.maximum_buffer_bytes)?;
        Ok(())
    }

    fn update_config(&mut self, config: &Config) -> Result<(), String> {
        config
            .validate()
            .map_err(|error| format!("invalid reloaded pin configuration: {error}"))?;
        let replacement = self
            .model
            .replacement_store(config)
            .map_err(|error| format!("reloaded pin limits reject existing pins: {error}"))?;
        let limits = PresentationLimits::from_config(config);
        self.validate_presentation_budget_for(&replacement, limits)?;
        // The shared allocation limit and pin policy have one worker-owned
        // linearization point. All fallible validation happens first; after
        // this checked store succeeds, assigning the prepared model/limits is
        // infallible and the reload cannot roll back to a policy callers never
        // committed.
        self.memory_budget
            .try_set_limit(config.limits.maximum_image_memory_bytes())
            .map_err(|error| {
                format!("reloaded image-memory limit rejects live payloads: {error}")
            })?;
        self.model.store = replacement;
        self.limits = limits;
        Ok(())
    }

    fn desired_pin_views(
        &self,
        pin_id: PinId,
    ) -> Result<Vec<(PinViewKey, OutputBinding, Option<PinSliceGeometry>)>, String> {
        let pin = self
            .model
            .store
            .get(pin_id)
            .map_err(|error| error.to_string())?;
        self.outputs
            .iter()
            .map(|output| {
                let geometry = pin_slice_geometry_for(
                    pin,
                    &output.geometry,
                    output.buffer_scale,
                    self.limits,
                )?;
                Ok((
                    PinViewKey {
                        pin_id,
                        output_id: output.geometry.stable_id.clone(),
                    },
                    output.clone(),
                    geometry,
                ))
            })
            .collect()
    }

    fn ensure_layers(&mut self, queue_handle: &QueueHandle<Self>) -> Result<(), String> {
        let stale = self
            .layers
            .iter()
            .filter_map(|(id, layer)| {
                (!self.outputs.iter().any(|output| {
                    output.geometry.stable_id == *id && output.output == layer.output
                }))
                .then_some(id.clone())
            })
            .collect::<Vec<_>>();
        for id in stale {
            self.drop_layer(&id);
        }
        self.reap_retired_buffers();
        if !self.outputs.is_empty() && self.transparent_backing.is_none() {
            self.transparent_backing =
                Some(PinTransparentBacking::new(&self.shm, &self.memory_budget)?);
        }
        for output in &self.outputs {
            let geometry = pin_layer_geometry_for(&output.geometry)?;
            let width = i32::try_from(geometry.logical_width)
                .map_err(|_| "pin layer width exceeds viewport limits".to_owned())?;
            let height = i32::try_from(geometry.logical_height)
                .map_err(|_| "pin layer height exceeds viewport limits".to_owned())?;
            if let Some(layer) = self.layers.get_mut(&output.geometry.stable_id) {
                #[cfg(feature = "gnome")]
                layer.layer.set_output_origin(
                    output.geometry.logical_rect.min.x,
                    output.geometry.logical_rect.min.y,
                )?;
                if layer.geometry != geometry {
                    layer.viewport.set_destination(width, height);
                    apply_layer_geometry(
                        &self.compositor,
                        &layer.layer,
                        geometry,
                        &layer.input_rectangles,
                    )?;
                    layer.geometry = geometry;
                    layer.layer.commit();
                }
                #[cfg(feature = "gnome")]
                if !layer.layer.is_ready() {
                    layer.configured = false;
                }
                continue;
            }
            let surface = self.compositor.create_surface(queue_handle);
            let viewport = self.viewporter.get_viewport(&surface, queue_handle, ());
            viewport.set_destination(width, height);
            let layer = self.layer_shell.create_layer_surface(
                queue_handle,
                surface,
                Layer::Top,
                Some(NAMESPACE),
                Some(&output.output),
            );
            #[cfg(feature = "gnome")]
            layer.set_output_origin(
                output.geometry.logical_rect.min.x,
                output.geometry.logical_rect.min.y,
            )?;
            layer.set_anchor(Anchor::TOP | Anchor::LEFT);
            layer.set_exclusive_zone(-1);
            // Mapping an interactive layer can release a Hyprland pointer grab.
            // Activate keyboard input only after the first passive frame.
            layer.set_keyboard_interactivity(KeyboardInteractivity::None);
            apply_layer_geometry(&self.compositor, &layer, geometry, &[])?;
            let root_buffer = self
                .transparent_backing
                .as_mut()
                .ok_or_else(|| "transparent pin backing disappeared".to_owned())?
                .create_buffer()?;
            layer.commit();
            self.layers.insert(
                output.geometry.stable_id.clone(),
                PinLayer {
                    layer,
                    viewport,
                    root_buffer,
                    output: output.output.clone(),
                    configured: false,
                    mapped: false,
                    keyboard_state: PinKeyboardState::AwaitingMap,
                    geometry,
                    input_rectangles: Vec::new(),
                },
            );
        }
        Ok(())
    }

    fn ensure_surfaces(
        &mut self,
        pin_id: PinId,
        queue_handle: &QueueHandle<Self>,
    ) -> Result<(), String> {
        if self.model.hidden {
            return Ok(());
        }
        self.ensure_layers(queue_handle)?;
        self.stacking.retain(|id| self.model.store.get(*id).is_ok());
        if !self.stacking.contains(&pin_id) {
            self.stacking.push(pin_id);
        }
        let mut created = false;
        for (key, _, _) in self.desired_pin_views(pin_id)? {
            if self.views.contains_key(&key) {
                continue;
            }
            let layer = self
                .layers
                .get(&key.output_id)
                .ok_or_else(|| "pin output layer disappeared".to_owned())?;
            let (subsurface, image) = self
                .subcompositor
                .create_subsurface(layer.layer.wl_surface().clone(), queue_handle);
            let viewport = self.viewporter.get_viewport(&image, queue_handle, ());
            let empty = Region::new(&self.compositor)
                .map_err(|error| format!("could not create pin image input region: {error}"))?;
            // Children only paint; the fixed parent handles input in output
            // coordinates, including a grab that crosses to another output.
            image.set_input_region(Some(empty.wl_region()));
            image.commit();
            self.views.insert(
                key,
                PinView {
                    swapchain: gpu::Swapchain::default(),
                    image,
                    subsurface,
                    viewport,
                    buffers: [None, None],
                    image_mapped: false,
                    presented: false,
                    frame_generation: 0,
                    pacer: FramePacer::default(),
                    geometry: None,
                    displayed_geometry: None,
                    displayed_complete_image: false,
                    displayed_paint: None,
                    displayed_buffer: None,
                    input_rectangles: Vec::new(),
                },
            );
            created = true;
        }
        if created {
            self.restack_views();
        }
        Ok(())
    }

    fn restack_views(&self) {
        for (output_id, layer) in &self.layers {
            let mut below = layer.layer.wl_surface();
            for pin_id in &self.stacking {
                if let Some(view) = self.views.get(&PinViewKey {
                    pin_id: *pin_id,
                    output_id: output_id.clone(),
                }) {
                    view.subsurface.place_above(below);
                    below = &view.image;
                }
            }
            layer.layer.commit();
        }
    }

    fn raise_pin(&mut self, pin_id: PinId) {
        if self.stacking.last() != Some(&pin_id) {
            self.stacking.retain(|id| *id != pin_id);
            self.stacking.push(pin_id);
            self.restack_views();
        }
    }

    fn sync_layer_input(&mut self, output_id: &str) -> Result<(), String> {
        let Some(layer) = self.layers.get_mut(output_id) else {
            return Ok(());
        };
        let mut rectangles = self
            .views
            .iter()
            .filter(|(key, view)| key.output_id == output_id && view.image_mapped)
            .flat_map(|(_, view)| view.input_rectangles.iter().copied())
            .collect::<Vec<_>>();
        rectangles.sort_unstable_by_key(|rect| (rect.x, rect.y, rect.width, rect.height));
        rectangles.dedup();
        if layer.input_rectangles != rectangles {
            set_pin_input_region(&self.compositor, &layer.layer, &rectangles)?;
            layer.input_rectangles = rectangles;
        }
        // Also latches synchronized child placement, buffers and stacking.
        layer.layer.commit();
        Ok(())
    }

    fn synchronize_all_surfaces(&mut self, queue_handle: &QueueHandle<Self>) -> Result<(), String> {
        let ids = self
            .model
            .store
            .pins()
            .iter()
            .map(Pin::id)
            .collect::<Vec<_>>();
        for id in ids {
            if let Err(error) = self.sync_surface(id, queue_handle) {
                if self.pending_adds.contains(id) {
                    self.fail_pending_add(
                        id,
                        format!("could not synchronize the new pin surface: {error}"),
                    );
                } else {
                    return Err(error);
                }
            }
        }
        Ok(())
    }

    fn paint_state(&self, pin_id: PinId) -> Result<PinPaintState, String> {
        let pin = self.model.store.get(pin_id).map_err(|e| e.to_string())?;
        let payload = self.model.payload(pin_id).map_err(|e| e.to_string())?;
        Ok(PinPaintState {
            opacity: pin.opacity(),
            view: payload.view,
            crop: payload.crop,
            handle: self.restore_handle(pin_id)?,
        })
    }

    fn sync_surface(
        &mut self,
        pin_id: PinId,
        queue_handle: &QueueHandle<Self>,
    ) -> Result<(), String> {
        if self.model.hidden {
            self.drop_surface(pin_id);
            return Ok(());
        }
        self.ensure_surfaces(pin_id, queue_handle)?;
        let desired = self.desired_pin_views(pin_id)?;
        // Retire all outgoing images before allocating any destination. A
        // constrained-budget jump must work in either output enumeration order.
        for (key, _, geometry) in &desired {
            if geometry.is_some() {
                continue;
            }
            if let Some(view) = self.views.get_mut(key) {
                if view.image_mapped {
                    view.swapchain.release();
                    view.image.attach(None, 0, 0);
                    view.image.commit();
                }
                view.image_mapped = false;
                view.presented = false;
                view.geometry = None;
                view.displayed_geometry = None;
                view.displayed_buffer = None;
                view.input_rectangles.clear();
                view.pacer = FramePacer::default();
                view.frame_generation = view.frame_generation.wrapping_add(1);
                for buffer in view.buffers.iter_mut().filter_map(Option::take) {
                    if buffer.compositor_is_using() {
                        self.retired_buffers.push(buffer);
                    }
                }
            }
            self.sync_layer_input(&key.output_id)?;
        }
        self.reap_retired_buffers();
        let paint = self.paint_state(pin_id)?;
        let mut deferred = false;
        for (key, output, geometry) in desired {
            let Some(geometry) = geometry else {
                continue;
            };
            let input_rectangles =
                self.model
                    .input_rectangles_for(pin_id, geometry, paint.handle)?;
            let pin = self
                .model
                .store
                .get(pin_id)
                .map_err(|error| error.to_string())?;
            let backing =
                surface_geometry_for(pin, &output.geometry, output.buffer_scale, self.limits)?;
            let (_, complete_image) = pin_paint_geometry(geometry, backing, &output.geometry);
            let view = self
                .views
                .get_mut(&key)
                .ok_or_else(|| "pin view disappeared".to_owned())?;
            if !view.swapchain.active() && view.buffers.iter().all(Option::is_none) {
                let required = u64::try_from(backing.pool_len()?)
                    .map_err(|_| "pin presentation memory overflowed".to_owned())?;
                if self.memory_budget.available() < required && !self.retired_buffers.is_empty() {
                    deferred = true;
                    continue;
                }
            }
            let old_geometry = view.displayed_geometry;
            view.geometry = Some(geometry);
            let configured = self
                .layers
                .get(&key.output_id)
                .is_some_and(|layer| layer.configured);
            if !configured {
                #[cfg(feature = "gnome")]
                if self.layer_shell.is_gnome() && view.image_mapped {
                    view.swapchain.release();
                    view.image.attach(None, 0, 0);
                    view.image.commit();
                    view.image_mapped = false;
                    view.presented = false;
                    view.displayed_geometry = None;
                    view.displayed_buffer = None;
                    view.input_rectangles.clear();
                    view.pacer = FramePacer::default();
                    view.frame_generation = view.frame_generation.wrapping_add(1);
                    self.sync_layer_input(&key.output_id)?;
                }
                continue;
            }
            let pixels_changed = old_geometry.is_none_or(|old| {
                view.displayed_paint != Some(paint)
                    || (view.displayed_buffer.is_none() && !view.swapchain.active())
                    || view.displayed_complete_image != complete_image
                    || old.surface.buffer_scale != geometry.surface.buffer_scale
                    || (old.presentation_width - geometry.presentation_width).abs() > f64::EPSILON
                    || (old.presentation_height - geometry.presentation_height).abs() > f64::EPSILON
                    || (!complete_image
                        && (old.surface.buffer_width != geometry.surface.buffer_width
                            || old.surface.buffer_height != geometry.surface.buffer_height
                            || (old.pin_offset_x - geometry.pin_offset_x).abs() > f64::EPSILON
                            || (old.pin_offset_y - geometry.pin_offset_y).abs() > f64::EPSILON
                            || (old.slice_width - geometry.slice_width).abs() > f64::EPSILON
                            || (old.slice_height - geometry.slice_height).abs() > f64::EPSILON))
            });
            let Some(old) = old_geometry.filter(|_| !pixels_changed && view.image_mapped) else {
                self.draw_surface(&key, queue_handle)?;
                continue;
            };
            let destination = geometry.surface.viewport_destination()?;
            let resized = old.surface.logical_width != geometry.surface.logical_width
                || old.surface.logical_height != geometry.surface.logical_height;
            // Hyprland 0.57 latches a new surface size only on buffer attach.
            // WSI owns the attached buffer, so only resubmit on compositors
            // needing this workaround. Others can update the viewport alone.
            if resized
                && (!view.swapchain.active()
                    || self
                        .registry_state
                        .globals()
                        .any(|global| global.interface.starts_with("hyprland_")))
                && !view
                    .displayed_buffer
                    .and_then(|index| view.buffers[index].as_ref())
                    .is_some_and(|buffer| buffer.reattach(&view.image))
            {
                self.draw_surface(&key, queue_handle)?;
                continue;
            }
            view.set_crop_and_position(geometry, backing, complete_image, destination);
            if resized
                || (complete_image
                    && pin_viewport_source(old, backing)
                        .into_iter()
                        .zip(pin_viewport_source(geometry, backing))
                        .any(|(old, new)| (old - new).abs() > f64::EPSILON))
            {
                // Surface damage covers changed crop pixels without repainting
                // the SHM backing.
                view.image.damage(0, 0, destination[0], destination[1]);
            }
            // Latch the crop and position together with the parent's input region.
            view.image.commit();
            view.displayed_geometry = Some(geometry);
            view.input_rectangles = input_rectangles;
            self.sync_layer_input(&key.output_id)?;
        }
        if deferred {
            self.pending_presentations.insert(pin_id);
        } else {
            self.pending_presentations.remove(&pin_id);
        }
        Ok(())
    }

    fn draw_surface(
        &mut self,
        key: &PinViewKey,
        queue_handle: &QueueHandle<Self>,
    ) -> Result<(), String> {
        #[cfg(feature = "gnome")]
        if self.layer_shell.is_gnome()
            && !self
                .layers
                .get(&key.output_id)
                .is_some_and(|layer| layer.configured && layer.layer.is_ready())
        {
            return Ok(());
        }
        self.reap_retired_buffers();
        let pin_id = key.pin_id;
        let paint = self.paint_state(pin_id)?;
        let payload = self.model.payload(pin_id).map_err(|e| e.to_string())?;
        let source = Arc::clone(&payload.source);
        let frame = gpu::Frame {
            renderer: &self.model.renderer,
            upload: &payload.upload,
            budget: &self.memory_budget,
        };
        let Some(geometry) = self
            .views
            .get(key)
            .ok_or_else(|| "pin surface disappeared before drawing".to_owned())?
            .geometry
        else {
            if let Some(view) = self.views.get_mut(key) {
                view.pacer.redraw_pending = false;
            }
            return Ok(());
        };
        let input_rectangles = self
            .model
            .input_rectangles_for(pin_id, geometry, paint.handle)?;
        let output = self
            .outputs
            .iter()
            .find(|output| output.geometry.stable_id == key.output_id)
            .ok_or_else(|| "pin output disappeared before drawing".to_owned())?;
        let pin = self
            .model
            .store
            .get(pin_id)
            .map_err(|error| error.to_string())?;
        let pool_geometry =
            surface_geometry_for(pin, &output.geometry, output.buffer_scale, self.limits)?;
        // Pools are already budgeted for the full pin. Retain its complete
        // pixels so crossing output edges only updates the viewport crop.
        let (paint_geometry, complete_image) =
            pin_paint_geometry(geometry, pool_geometry, &output.geometry);
        let surface = paint_geometry.surface;
        let width = i32::try_from(surface.buffer_width)
            .map_err(|_| "pin buffer width exceeds wl_shm limits".to_owned())?;
        let height = i32::try_from(surface.buffer_height)
            .map_err(|_| "pin buffer height exceeds wl_shm limits".to_owned())?;
        let stride = width
            .checked_mul(4)
            .ok_or_else(|| "pin buffer stride overflowed".to_owned())?;
        let expected_pool_len = pool_geometry.pool_len()?;

        let paint_stop = Arc::clone(&self.stop);
        let paint_invalidations = Arc::clone(&self.pending_draw_invalidations);
        let cancellation = PaintCancellation::new(&paint_stop, &paint_invalidations);
        let view = self
            .views
            .get_mut(key)
            .ok_or_else(|| "pin surface disappeared while drawing".to_owned())?;
        // The front can be in either slot. Prefer reusing a released pool
        // before allocating another one, regardless of array order.
        let available = view
            .buffers
            .iter()
            .position(|entry| {
                entry
                    .as_ref()
                    .is_some_and(|slot| !slot.compositor_is_using())
            })
            .or_else(|| view.buffers.iter().position(Option::is_none));
        if !view.pacer.request_draw(available.is_some()) {
            return Ok(());
        }
        let scale = i32::try_from(surface.buffer_scale)
            .map_err(|_| "pin image scale does not fit i32".to_owned())?;
        let destination = geometry.surface.viewport_destination()?;
        let begin_commit = |view: &mut PinView| {
            let wl_surface = &view.image;
            wl_surface.set_buffer_scale(scale);
            view.set_crop_and_position(geometry, pool_geometry, complete_image, destination);
            wl_surface.damage_buffer(0, 0, width, height);
            view.frame_generation = view.frame_generation.wrapping_add(1);
            wl_surface.frame(
                queue_handle,
                PinFrameCallback {
                    key: key.clone(),
                    surface: wl_surface.clone(),
                    generation: view.frame_generation,
                },
            );
        };
        let image = view.image.clone();
        let mut swapchain = std::mem::take(&mut view.swapchain);
        // Vulkan WSI attaches and commits the child. Queue the viewport,
        // position and frame callback immediately before that same commit.
        let direct = swapchain.present(
            gpu::Window::Wayland(&image),
            frame,
            &source,
            paint,
            paint_geometry,
            &cancellation,
            || begin_commit(view),
        );
        if !direct {
            swapchain.release();
        }
        view.swapchain = swapchain;
        if direct {
            for buffer in view.buffers.iter_mut().filter_map(Option::take) {
                if buffer.compositor_is_using() {
                    self.retired_buffers.push(buffer);
                }
            }
            view.displayed_buffer = None;
            view.image_mapped = true;
            view.displayed_geometry = Some(geometry);
            view.displayed_complete_image = complete_image;
            view.displayed_paint = Some(paint);
            view.input_rectangles = input_rectangles;
            view.pacer.committed();
            return self.sync_layer_input(&key.output_id);
        }
        let index = available.ok_or_else(|| "pin buffer became unavailable".to_owned())?;
        if view.displayed_buffer == Some(index) {
            // A cancelled paint may leave partly overwritten pixels in this slot.
            view.displayed_buffer = None;
        }
        if view.buffers[index]
            .as_ref()
            .is_none_or(|slot| slot.pool.len() != expected_pool_len)
        {
            // Only replace an inactive pool. The other pool may still be held
            // by the compositor and retains its reservation until release.
            let required = u64::try_from(expected_pool_len)
                .map_err(|_| "pin presentation memory does not fit u64".to_owned())?;
            if let Some(previous) = view.buffers[index].as_mut() {
                if required > previous.memory.bytes()
                    && let Err(error) = previous.memory.try_resize(required)
                {
                    if !self.retired_buffers.is_empty() {
                        view.pacer.draw_cancelled();
                        return Ok(());
                    }
                    return Err(error.to_string());
                }
                let PinBuffer {
                    pool,
                    mut memory,
                    buffer,
                    crop_buffer,
                } = view.buffers[index]
                    .take()
                    .ok_or_else(|| "pin shared-memory pool disappeared".to_owned())?;
                drop(buffer);
                drop(crop_buffer);
                drop(pool);
                memory
                    .try_resize(required)
                    .map_err(|error| error.to_string())?;
                view.buffers[index] = Some(PinBuffer {
                    pool: exact_surface_pool(&self.shm, pool_geometry)?,
                    memory,
                    buffer: None,
                    crop_buffer: None,
                });
            } else {
                if self.memory_budget.available() < required && !self.retired_buffers.is_empty() {
                    view.pacer.draw_cancelled();
                    return Ok(());
                }
                view.buffers[index] = Some(new_pin_buffer(
                    &self.shm,
                    &self.memory_budget,
                    pool_geometry,
                )?);
            }
        }
        let slot = view.buffers[index]
            .as_mut()
            .ok_or_else(|| "pin shared-memory pool is unavailable".to_owned())?;
        if slot
            .buffer
            .as_ref()
            .is_some_and(|buffer| buffer.height() != height || buffer.stride() != stride)
        {
            slot.buffer.take();
            slot.crop_buffer.take();
        }
        if slot.buffer.is_none() {
            let (buffer, canvas) = slot
                .pool
                .create_buffer(width, height, stride, wl_shm::Format::Argb8888)
                .map_err(|error| format!("could not allocate pin buffer: {error}"))?;
            let buffer_len = surface.buffer_len()?;
            if canvas.len() < buffer_len {
                return Err("pin shared-memory canvas has an unexpected length".to_owned());
            }
            let paint_outcome = paint_pin_slice_view(
                &mut canvas[..buffer_len],
                surface.buffer_width,
                surface.buffer_height,
                &source,
                paint.opacity,
                paint.view,
                paint.crop,
                paint.handle,
                paint_geometry,
                &cancellation,
                Some(frame),
            )
            .map_err(str::to_owned)?;
            if paint_outcome == PaintOutcome::Cancelled {
                view.pacer.draw_cancelled();
                return Ok(());
            }
            if slot.pool.len() != expected_pool_len {
                return Err(format!(
                    "pin shared-memory pool grew to {} bytes, above its exact {expected_pool_len} byte budget",
                    slot.pool.len()
                ));
            }
            slot.buffer = Some(buffer);
        } else {
            let buffer = slot
                .buffer
                .as_ref()
                .ok_or_else(|| "pin buffer disappeared before repaint".to_owned())?;
            let canvas = buffer
                .canvas(&mut slot.pool)
                .ok_or_else(|| "pin buffer became busy before repaint".to_owned())?;
            if canvas.len() != surface.buffer_len()? {
                return Err("pin shared-memory canvas has an unexpected length".to_owned());
            }
            let paint_outcome = paint_pin_slice_view(
                canvas,
                surface.buffer_width,
                surface.buffer_height,
                &source,
                paint.opacity,
                paint.view,
                paint.crop,
                paint.handle,
                paint_geometry,
                &cancellation,
                Some(frame),
            )
            .map_err(str::to_owned)?;
            if paint_outcome == PaintOutcome::Cancelled {
                view.pacer.draw_cancelled();
                return Ok(());
            }
        }
        // Catch work that arrived after the last row/tile checkpoint before
        // publishing the repaint. The queued invalidation remains counted
        // until the worker applies it, so the observed partial buffer stays
        // unattached.
        if cancellation.is_cancelled() {
            view.pacer.draw_cancelled();
            return Ok(());
        }
        let buffer = slot
            .buffer
            .as_ref()
            .ok_or_else(|| "pin buffer disappeared before attachment".to_owned())?;
        if complete_image && slot.crop_buffer.is_none() {
            // Reuse this slot even when the compositor still holds its first
            // wl_buffer. Both handles keep the backing read-only until released.
            slot.crop_buffer = Some(
                slot.pool
                    .create_buffer_in(
                        &buffer.slot(),
                        width,
                        height,
                        stride,
                        wl_shm::Format::Argb8888,
                    )
                    .map_err(|error| format!("could not create cached pin buffer: {error}"))?,
            );
        }
        begin_commit(view);
        let wl_surface = &view.image;
        view.buffers[index]
            .as_ref()
            .and_then(|slot| slot.buffer.as_ref())
            .ok_or_else(|| "pin buffer disappeared before attachment".to_owned())?
            .attach_to(wl_surface)
            .map_err(|error| format!("could not attach pin buffer: {error}"))?;
        view.image.commit();
        view.image_mapped = true;
        view.displayed_geometry = Some(geometry);
        view.displayed_complete_image = complete_image;
        view.displayed_paint = Some(paint);
        view.displayed_buffer = Some(index);
        view.input_rectangles = input_rectangles;
        view.pacer.committed();
        self.sync_layer_input(&key.output_id)?;
        Ok(())
    }

    fn sync_menu_view(&mut self, queue_handle: &QueueHandle<Self>) -> Result<(), String> {
        let desired = self
            .model
            .payloads
            .iter()
            .find_map(|(pin_id, payload)| payload.context_menu.map(|menu| (*pin_id, menu)));
        let Some((pin_id, menu)) = desired else {
            self.drop_menu_view();
            self.menu_painter = None;
            return Ok(());
        };

        let pin = self
            .model
            .store
            .get(pin_id)
            .map_err(|error| error.to_string())?;
        let menu_point = Point::new(
            pin.global_origin().x + menu.left,
            pin.global_origin().y + menu.top,
        );
        let output = self
            .outputs
            .iter()
            .find(|output| output.geometry.logical_rect.contains(menu_point))
            .or_else(|| {
                self.outputs
                    .iter()
                    .find(|output| output.geometry.stable_id == pin.output_id())
            })
            .cloned()
            .ok_or_else(|| "pin menu output is unavailable".to_owned())?;
        let geometry = menu_surface_geometry(pin, menu, &output.geometry, output.buffer_scale)?;
        let placed_left = output.geometry.logical_rect.min.x + f64::from(geometry.margin_left)
            - pin.global_origin().x;
        let placed_top = output.geometry.logical_rect.min.y + f64::from(geometry.margin_top)
            - pin.global_origin().y;
        if let Ok(payload) = self.model.payload_mut(pin_id)
            && let Some(active) = payload.context_menu.as_mut()
        {
            active.left = placed_left;
            active.top = placed_top;
        }
        if self
            .menu_view
            .as_ref()
            .is_some_and(|view| view.pin_id == pin_id && view.geometry == geometry)
        {
            #[cfg(feature = "gnome")]
            if let Some(view) = self.menu_view.as_mut() {
                view.layer.set_output_origin(
                    output.geometry.logical_rect.min.x,
                    output.geometry.logical_rect.min.y,
                )?;
                view.configured &= view.layer.is_ready();
            }
            return self.draw_menu_view(queue_handle);
        }
        self.drop_menu_view();
        let pool_bytes = u64::try_from(geometry.pool_len()?)
            .map_err(|_| "pin menu presentation memory does not fit u64".to_owned())?;
        let pool_memory = self
            .memory_budget
            .try_reserve(pool_bytes)
            .map_err(|error| error.to_string())?;
        let pool = exact_surface_pool(&self.shm, geometry)?;
        let surface = self.compositor.create_surface(queue_handle);
        let layer = self.layer_shell.create_layer_surface(
            queue_handle,
            surface,
            Layer::Overlay,
            Some(MENU_NAMESPACE),
            Some(&output.output),
        );
        #[cfg(feature = "gnome")]
        layer.set_output_origin(
            output.geometry.logical_rect.min.x,
            output.geometry.logical_rect.min.y,
        )?;
        #[cfg(feature = "gnome")]
        if let Some(parent) = self.layers.get(&output.geometry.stable_id) {
            layer.set_parent(&parent.layer);
        }
        layer.set_anchor(Anchor::TOP | Anchor::LEFT);
        layer.set_exclusive_zone(-1);
        layer.set_keyboard_interactivity(KeyboardInteractivity::OnDemand);
        apply_layer_geometry(
            &self.compositor,
            &layer,
            geometry,
            &[full_input_rect(geometry)?],
        )?;
        layer.commit();
        self.menu_view = Some(PinMenuView {
            pin_id,
            layer,
            pool,
            _pool_memory: pool_memory,
            buffer: None,
            #[cfg(feature = "gnome")]
            placeholder: None,
            #[cfg(feature = "gnome")]
            placeholder_mapped: false,
            configured: false,
            pacer: FramePacer::default(),
            geometry,
        });
        Ok(())
    }

    fn draw_menu_view(&mut self, queue_handle: &QueueHandle<Self>) -> Result<(), String> {
        let Some(view) = self.menu_view.as_mut() else {
            return Ok(());
        };
        if !view.configured {
            #[cfg(feature = "gnome")]
            if view.layer.is_gnome() && view.placeholder.is_some() && !view.placeholder_mapped {
                // Switch visible menu pixels back to transparent only once.
                // A fresh wl_buffer can reference the same immutable backing
                // while a prior buffer's release is still in flight.
                let buffer = self
                    .transparent_backing
                    .as_mut()
                    .ok_or("GNOME transparent backing missing")?
                    .create_buffer()?;
                buffer
                    .attach_to(view.layer.wl_surface())
                    .map_err(|error| error.to_string())?;
                view.layer.wl_surface().damage_buffer(0, 0, 1, 1);
                view.layer.commit();
                view.placeholder = Some(buffer);
                view.placeholder_mapped = true;
            }
            return Ok(());
        }
        let Some(menu) = self
            .model
            .payload(view.pin_id)
            .ok()
            .and_then(|payload| payload.context_menu)
        else {
            return Ok(());
        };
        let geometry = view.geometry;
        let width = i32::try_from(geometry.buffer_width)
            .map_err(|_| "pin menu width exceeds wl_shm limits".to_owned())?;
        let height = i32::try_from(geometry.buffer_height)
            .map_err(|_| "pin menu height exceeds wl_shm limits".to_owned())?;
        let stride = width
            .checked_mul(4)
            .ok_or_else(|| "pin menu stride overflowed".to_owned())?;
        let available = view
            .buffer
            .as_ref()
            .is_none_or(|buffer| buffer.canvas(&mut view.pool).is_some());
        if !view.pacer.request_draw(available) {
            return Ok(());
        }
        if view.buffer.is_none() {
            let (buffer, _) = view
                .pool
                .create_buffer(width, height, stride, wl_shm::Format::Argb8888)
                .map_err(|error| format!("could not allocate pin menu buffer: {error}"))?;
            view.buffer = Some(buffer);
        }
        let canvas = view
            .buffer
            .as_ref()
            .and_then(|buffer| buffer.canvas(&mut view.pool))
            .ok_or_else(|| "pin menu buffer is busy".to_owned())?;
        canvas.fill(0);
        let cancellation = PaintCancellation::new(&self.stop, &self.pending_draw_invalidations);
        if !cancellation.is_cancelled() {
            self.menu_painter
                .get_or_insert_with(Painter::default)
                .paint(
                    canvas,
                    [geometry.buffer_width, geometry.buffer_height],
                    menu.page.rows(),
                    menu.hovered_control,
                    self.menu_theme.dark(&self.theme_context),
                    false,
                )
                .map_err(|e| e.to_string())?;
        }
        if cancellation.is_cancelled() {
            view.pacer.draw_cancelled();
            return Ok(());
        }
        let surface = view.layer.wl_surface();
        surface.damage_buffer(0, 0, width, height);
        surface.frame(queue_handle, FrameCallbackData(surface.clone()));
        view.buffer
            .as_ref()
            .ok_or_else(|| "pin menu buffer disappeared".to_owned())?
            .attach_to(surface)
            .map_err(|error| format!("could not attach pin menu buffer: {error}"))?;
        view.layer.commit();
        #[cfg(feature = "gnome")]
        {
            view.placeholder_mapped = false;
        }
        view.pacer.committed();
        Ok(())
    }

    fn drop_menu_view(&mut self) {
        if let Some(view) = self.menu_view.take() {
            if self.focused_surface.as_ref() == Some(view.layer.wl_surface()) {
                // Mutter's default-focus search skips DOCK roots. Restore
                // this client's root before unmapping its focused menu so
                // a Copy action retains a valid core clipboard claim.
                #[cfg(feature = "gnome")]
                if !self.model.hidden
                    && let Ok(pin) = self.model.store.get(view.pin_id)
                    && let Some(root) = self.layers.get(pin.output_id())
                    && let Err(error) = root.layer.restore_focus()
                {
                    self.fatal = Some(error);
                }
                // Remember the selected pin: keyboard focus may return to
                // the shared root before its next pointer frame identifies
                // a pin. Removing a pin clears this selection separately.
                self.focused_surface = None;
            }
            view.layer.wl_surface().attach(None, 0, 0);
            view.layer.commit();
        }
    }

    fn restore_handle(&self, pin_id: PinId) -> Result<Option<Handle>, String> {
        if !self
            .model
            .payload(pin_id)
            .map_err(|e| e.to_string())?
            .clickthrough
        {
            return Ok(None);
        }
        let pin = self.model.store.get(pin_id).map_err(|e| e.to_string())?;
        Handle::for_pin(pin, self.outputs.iter().map(|o| &o.geometry), restore::EDGE)
            .map_err(|e| e.to_string())
    }

    fn apply_effects(
        &mut self,
        effects: Vec<ModelEffect>,
        queue_handle: &QueueHandle<Self>,
    ) -> Result<(), String> {
        for effect in effects {
            match effect {
                ModelEffect::Redraw(pin_id) | ModelEffect::Reposition(pin_id) => {
                    self.sync_surface(pin_id, queue_handle)?;
                    self.emit_presentation_changed(pin_id);
                }
                ModelEffect::RefreshInputRegion(pin_id) => {
                    self.sync_surface(pin_id, queue_handle)?;
                }
                ModelEffect::Unavailable(pin_id) => {
                    if self.pending_adds.contains(pin_id) {
                        self.fail_pending_add(
                            pin_id,
                            "the pin output became unavailable before first presentation"
                                .to_owned(),
                        );
                    } else {
                        self.drop_surface(pin_id);
                    }
                }
                ModelEffect::CopyRequested {
                    pin_id,
                    source,
                    source_memory,
                } => {
                    let core_copy_request_id = self.retain_core_copy_trigger(pin_id);
                    self.emit(PinSurfaceEvent::CopyRequested {
                        pin_id,
                        source,
                        source_memory,
                        core_copy_request_id,
                    });
                }
                ModelEffect::SaveRequested {
                    pin_id,
                    source,
                    source_memory,
                } => {
                    self.emit(PinSurfaceEvent::SaveRequested {
                        pin_id,
                        source,
                        source_memory,
                    });
                }
                ModelEffect::CloseRequested(pin_id) => {
                    // `PinModel::activate_control` removes both the PinStore
                    // entry and its immutable payload before producing this
                    // effect. Cancel a not-yet-acknowledged add as well.
                    let was_pending = self.pending_adds.cancel(pin_id);
                    self.emit(PinSurfaceEvent::CloseRequested { pin_id });
                    self.drop_surface(pin_id);
                    if was_pending {
                        self.defer_surface_acknowledgement(PinSurfaceEvent::CommandFailed {
                            pin_id: Some(pin_id),
                            operation: "add",
                            reason: "the new pin was closed before first presentation".to_owned(),
                        });
                    } else {
                        self.defer_surface_acknowledgement(PinSurfaceEvent::Removed { pin_id });
                    }
                }
            }
        }
        if let Err(error) = self.sync_menu_view(queue_handle) {
            for payload in self.model.payloads.values_mut() {
                payload.context_menu = None;
            }
            self.drop_menu_view();
            return Err(error);
        }
        Ok(())
    }

    fn retain_core_copy_trigger(&mut self, pin_id: PinId) -> Option<u64> {
        retain_core_copy_correlation(
            &mut lock_core_copy_correlations(&self.core_copy_correlations),
            pin_id,
            self.current_core_copy_trigger.clone(),
            self.core_clipboard.is_some(),
        )
    }

    fn emit_presentation_changed(&mut self, pin_id: PinId) {
        if let Ok(pin) = self.model.store.get(pin_id) {
            self.emit(PinSurfaceEvent::PresentationChanged {
                pin_id,
                scale: pin.scale(),
                opacity: pin.opacity(),
            });
        }
    }

    fn retry_deferred_draws(&mut self, queue_handle: &QueueHandle<Self>) {
        if self
            .menu_view
            .as_ref()
            .is_some_and(|view| view.pacer.needs_retry())
            && let Err(error) = self.draw_menu_view(queue_handle)
        {
            self.fatal = Some(format!("deferred pin menu draw failed: {error}"));
        }
        let keys = self
            .views
            .iter()
            .filter_map(|(key, view)| view.pacer.needs_retry().then_some(key.clone()))
            .collect::<Vec<_>>();
        for key in keys {
            if let Err(error) = self.draw_surface(&key, queue_handle) {
                let pin_id = key.pin_id;
                if self.pending_adds.contains(pin_id) {
                    self.fail_pending_add(
                        pin_id,
                        format!("deferred initial pin draw failed: {error}"),
                    );
                } else {
                    self.emit(PinSurfaceEvent::CommandFailed {
                        pin_id: Some(pin_id),
                        operation: "pin presentation",
                        reason: error,
                    });
                }
            }
        }
    }

    fn retry_deferred_presentations(&mut self, queue_handle: &QueueHandle<Self>) {
        self.reap_retired_buffers();
        // Frame callbacks and buffer releases can arrive in either order.
        for view in self.views.values_mut() {
            view.discard_idle_back_buffer();
        }
        let pending = self
            .pending_presentations
            .iter()
            .copied()
            .collect::<Vec<_>>();
        for pin_id in pending {
            if let Err(error) = self.sync_surface(pin_id, queue_handle) {
                self.pending_presentations.remove(&pin_id);
                if self.pending_adds.contains(pin_id) {
                    self.fail_pending_add(
                        pin_id,
                        format!("deferred pin presentation failed: {error}"),
                    );
                } else {
                    self.emit(PinSurfaceEvent::CommandFailed {
                        pin_id: Some(pin_id),
                        operation: "pin presentation",
                        reason: error,
                    });
                }
            }
        }
    }

    fn start_pin_file_drag(
        &mut self,
        pin_id: PinId,
        origin: &wl_surface::WlSurface,
        seat: &wl_seat::WlSeat,
        serial: u32,
        queue_handle: &QueueHandle<Self>,
    ) -> Result<(), String> {
        self.active_file_drag = None;
        if self.data_device_manager.is_none() {
            return Err("wl_data_device_manager is unavailable for pin file drag".to_owned());
        }
        let device_index = self
            .data_devices
            .iter()
            .position(|known| &known.seat == seat)
            .ok_or_else(|| "the pointer seat has no Wayland data device".to_owned())?;
        let file = self
            .model
            .ensure_pin_drag_file(pin_id, &self.memory_budget, &self.stop)?;
        let manager = self
            .data_device_manager
            .as_ref()
            .expect("the data-device manager was validated before file creation");
        let device = &self.data_devices[device_index].device;
        let source = manager.create_drag_and_drop_source(
            queue_handle,
            // Receivers can prefer the durable image bytes over the temporary file URI.
            [
                PIN_DRAG_URI_MIME_TYPE,
                PIN_DRAG_PNG_MIME_TYPE,
                "application/x-rolling-pin-drag",
            ],
            DndAction::Copy,
        );
        source.start_drag(device, origin, None, serial);
        self.active_file_drag = Some(PinFileDrag {
            pin_id,
            source,
            file,
        });
        Ok(())
    }

    fn finish_pin_file_drag(&mut self, source: &wl_data_source::WlDataSource) {
        if self
            .active_file_drag
            .as_ref()
            .is_some_and(|active| active.source.inner() == source)
        {
            self.active_file_drag = None;
        }
    }

    fn queue_pin_drag_transfer(
        &mut self,
        source: &wl_data_source::WlDataSource,
        mime_type: &str,
        fd: WritePipe,
    ) {
        let Some(active) = self
            .active_file_drag
            .as_ref()
            .filter(|active| active.source.inner() == source)
        else {
            return;
        };
        let kind = match mime_type {
            PIN_DRAG_PNG_MIME_TYPE => PinDragTransferKind::Png,
            PIN_DRAG_URI_MIME_TYPE => PinDragTransferKind::UriList,
            _ => return,
        };
        let pin_id = active.pin_id;
        let job = PinDragWriteJob {
            pin_id,
            file: Arc::clone(&active.file),
            kind,
            fd: fd.into(),
        };
        if let Err(reason) = self.drag_writer.try_write(job) {
            self.emit(PinSurfaceEvent::CommandFailed {
                pin_id: Some(pin_id),
                operation: "drag screenshot",
                reason,
            });
        }
    }

    fn handle_menu_pointer_event(
        &mut self,
        event: &PointerEvent,
        seat: Option<&wl_seat::WlSeat>,
        queue_handle: &QueueHandle<Self>,
    ) {
        let Some(view) = self.menu_view.as_ref() else {
            return;
        };
        let pin_id = view.pin_id;
        let Some(menu) = self
            .model
            .payload(pin_id)
            .ok()
            .and_then(|payload| payload.context_menu)
        else {
            return;
        };
        let x = menu.left + event.position.0;
        let y = menu.top + event.position.1;
        let model_event = match event.kind {
            PointerEventKind::Enter { .. } => ModelPointerEvent::Enter { x, y },
            PointerEventKind::Leave { .. } => ModelPointerEvent::Leave,
            PointerEventKind::Motion { .. } => ModelPointerEvent::Motion { x, y },
            PointerEventKind::Press {
                button: BTN_RIGHT, ..
            }
            | PointerEventKind::Axis { .. } => return,
            PointerEventKind::Press { button, .. } => ModelPointerEvent::Press { x, y, button },
            PointerEventKind::Release { button, .. } => ModelPointerEvent::Release { x, y, button },
        };
        let core_copy_trigger = core_copy_release_serial(&event.kind).and_then(|serial| {
            seat.map(|seat| CoreCopyTrigger {
                seat: seat.clone(),
                serial,
            })
        });
        let outputs = self.output_geometries();
        let previous_pin = self.model.store.get(pin_id).ok().cloned();
        let previous_payload = self.model.payload(pin_id).ok().cloned();
        match self.model.pointer_event(pin_id, model_event, &outputs) {
            Ok(effects) => {
                if let Err(error) = self.validate_presentation_budget() {
                    if let Some(previous_pin) = previous_pin
                        && let Ok(pin) = self.model.store.get_mut(pin_id)
                    {
                        *pin = previous_pin;
                    }
                    if let Some(payload) = previous_payload.clone() {
                        self.model.payloads.insert(pin_id, payload);
                    }
                    if let Err(reason) = self.sync_surface(pin_id, queue_handle) {
                        self.fatal = Some(reason);
                    }
                    self.emit(PinSurfaceEvent::CommandFailed {
                        pin_id: Some(pin_id),
                        operation: "pin menu interaction",
                        reason: error,
                    });
                    return;
                }
                self.current_core_copy_trigger = core_copy_trigger;
                let result = self.apply_effects(effects, queue_handle);
                self.current_core_copy_trigger = None;
                if let Err(error) = result {
                    if let Some(pin) = previous_pin
                        && let Ok(current) = self.model.store.get_mut(pin_id)
                    {
                        *current = pin;
                    }
                    if let Some(payload) = previous_payload {
                        self.model.payloads.insert(pin_id, payload);
                    }
                    if let Err(reason) = self.sync_surface(pin_id, queue_handle) {
                        self.fatal = Some(reason);
                    }
                    self.emit(PinSurfaceEvent::CommandFailed {
                        pin_id: Some(pin_id),
                        operation: "pin menu interaction",
                        reason: error,
                    });
                }
            }
            Err(error) => self.emit(PinSurfaceEvent::CommandFailed {
                pin_id: Some(pin_id),
                operation: "pin menu interaction",
                reason: error.to_string(),
            }),
        }
    }

    fn handle_pointer_events(
        &mut self,
        events: &[PointerEvent],
        seat: Option<&wl_seat::WlSeat>,
        queue_handle: &QueueHandle<Self>,
    ) {
        #[cfg(feature = "gnome")]
        if let Err(error) = self.gnome_focus_on_press(events) {
            self.fatal = Some(error);
            return;
        }
        // Root coordinates never move while a pointer grab is active.
        for event in events {
            if self
                .menu_view
                .as_ref()
                .is_some_and(|view| view.layer.wl_surface() == &event.surface)
            {
                self.handle_menu_pointer_event(event, seat, queue_handle);
                continue;
            }
            let Some(output_id) = self.output_for_surface(&event.surface) else {
                continue;
            };
            let Some(output) = self
                .outputs
                .iter()
                .find(|output| output.geometry.stable_id == output_id)
            else {
                continue;
            };
            let frame_origin = output.geometry.logical_rect.min;
            let captured = self
                .model
                .drag
                .map(|drag| drag.pin_id)
                .or_else(|| self.model.pressed_control.map(|pressed| pressed.pin_id))
                .or_else(|| {
                    self.model.payloads.iter().find_map(|(id, payload)| {
                        payload
                            .crop
                            .filter(|crop| crop.start.is_some())
                            .map(|_| *id)
                    })
                });
            let target = if matches!(event.kind, PointerEventKind::Leave { .. }) {
                captured.or(self.pointer_pin.take())
            } else {
                captured.or_else(|| self.pin_at(&output_id, event.position))
            };
            if !matches!(event.kind, PointerEventKind::Leave { .. }) {
                self.pointer_pin = target;
            }
            let Some(pin_id) = target else {
                continue;
            };
            if matches!(event.kind, PointerEventKind::Enter { .. })
                && self.focused_pin.is_none()
                && self.focused_surface.as_ref() == Some(&event.surface)
            {
                // Keyboard enter may precede the pointer frame that first
                // identifies a pin within this shared root.
                self.focus_pin(Some(pin_id), queue_handle);
            }
            if matches!(event.kind, PointerEventKind::Press { .. }) {
                self.focus_pin(Some(pin_id), queue_handle);
                self.raise_pin(pin_id);
            }
            let context_menu = self
                .model
                .payload(pin_id)
                .ok()
                .and_then(|payload| payload.context_menu);
            let context_menu_open = context_menu.is_some();
            if let Some(serial) = pin_file_drag_serial(
                self.control_modifier,
                context_menu_open
                    || self
                        .model
                        .payload(pin_id)
                        .is_ok_and(|p| p.crop.is_some() || p.clickthrough),
                &event.kind,
            ) {
                let result = seat
                    .ok_or_else(|| "the pin pointer seat is unavailable".to_owned())
                    .and_then(|seat| {
                        self.start_pin_file_drag(pin_id, &event.surface, seat, serial, queue_handle)
                    });
                if let Err(reason) = result {
                    self.emit(PinSurfaceEvent::CommandFailed {
                        pin_id: Some(pin_id),
                        operation: "drag screenshot",
                        reason,
                    });
                }
                continue;
            }
            let model_event = match event.kind {
                PointerEventKind::Enter { .. } => ModelPointerEvent::Enter {
                    x: event.position.0,
                    y: event.position.1,
                },
                PointerEventKind::Leave { .. } => ModelPointerEvent::Leave,
                PointerEventKind::Motion { .. } => ModelPointerEvent::Motion {
                    x: event.position.0,
                    y: event.position.1,
                },
                PointerEventKind::Press { button, .. } => ModelPointerEvent::Press {
                    x: event.position.0,
                    y: event.position.1,
                    button,
                },
                PointerEventKind::Release { button, .. } => ModelPointerEvent::Release {
                    x: event.position.0,
                    y: event.position.1,
                    button,
                },
                PointerEventKind::Axis { vertical, .. } => ModelPointerEvent::Wheel {
                    x: event.position.0,
                    y: event.position.1,
                    steps: wheel_steps(vertical),
                    control: self.control_modifier,
                },
            };
            let core_copy_trigger = core_copy_release_serial(&event.kind).and_then(|serial| {
                seat.map(|seat| CoreCopyTrigger {
                    seat: seat.clone(),
                    serial,
                })
            });
            let outputs = self.output_geometries();
            let previous_pin = self.model.store.get(pin_id).ok().cloned();
            let previous_payload = self.model.payload(pin_id).ok().cloned();
            let drag_was_active = self.model.drag.is_some_and(|drag| drag.pin_id == pin_id);
            match self
                .model
                .pointer_frame_event(pin_id, model_event, frame_origin, &outputs)
            {
                Ok(effects) => {
                    let drag_is_active = self.model.drag.is_some_and(|drag| drag.pin_id == pin_id);
                    if drag_was_active && !drag_is_active {
                        self.promote_pin_keyboards_if_idle();
                    }
                    // Don't charge a hypothetical second pool against a live
                    // menu on pointer enter/leave. Only a change to the pin
                    // can change its projected presentation footprint.
                    if self.model.store.get(pin_id).ok() != previous_pin.as_ref()
                        && let Err(error) = self.validate_interaction_budget()
                    {
                        if let Some(previous_pin) = previous_pin
                            && let Ok(pin) = self.model.store.get_mut(pin_id)
                        {
                            *pin = previous_pin;
                        }
                        if let Some(payload) = previous_payload.clone() {
                            self.model.payloads.insert(pin_id, payload);
                        }
                        let drag_is_active =
                            self.model.drag.is_some_and(|drag| drag.pin_id == pin_id);
                        if drag_was_active || drag_is_active {
                            self.model.drag = None;
                            if let Err(recovery_error) = self.sync_surface(pin_id, queue_handle) {
                                self.fatal = Some(format!(
                                    "could not restore shaped pin input after rejecting an interaction: {recovery_error}"
                                ));
                            }
                        }
                        self.emit(PinSurfaceEvent::CommandFailed {
                            pin_id: Some(pin_id),
                            operation: "pointer interaction",
                            reason: error,
                        });
                        continue;
                    }
                    self.current_core_copy_trigger = core_copy_trigger;
                    let apply_result = self.apply_effects(effects, queue_handle);
                    self.current_core_copy_trigger = None;
                    if let Err(error) = apply_result {
                        if let Some(previous_pin) = previous_pin
                            && let Ok(pin) = self.model.store.get_mut(pin_id)
                        {
                            *pin = previous_pin;
                        }
                        if let Some(payload) = previous_payload.clone() {
                            self.model.payloads.insert(pin_id, payload);
                        }
                        let drag_is_active =
                            self.model.drag.is_some_and(|drag| drag.pin_id == pin_id);
                        if drag_was_active || drag_is_active {
                            self.model.drag = None;
                        }
                        if self.model.store.get(pin_id).is_ok()
                            && let Err(recovery_error) = self.sync_surface(pin_id, queue_handle)
                        {
                            self.emit(PinSurfaceEvent::CommandFailed {
                                pin_id: Some(pin_id),
                                operation: "restore pin presentation",
                                reason: recovery_error,
                            });
                        }
                        self.emit(PinSurfaceEvent::CommandFailed {
                            pin_id: Some(pin_id),
                            operation: "pointer interaction",
                            reason: error,
                        });
                    }
                }
                Err(error) => self.emit(PinSurfaceEvent::CommandFailed {
                    pin_id: Some(pin_id),
                    operation: "pointer interaction",
                    reason: error.to_string(),
                }),
            }
        }
    }

    fn view_key_for_surface(&self, surface: &wl_surface::WlSurface) -> Option<PinViewKey> {
        self.views
            .iter()
            .find_map(|(key, view)| (&view.image == surface).then_some(key.clone()))
    }

    fn output_for_surface(&self, surface: &wl_surface::WlSurface) -> Option<String> {
        self.layers
            .iter()
            .find_map(|(id, layer)| (layer.layer.wl_surface() == surface).then_some(id.clone()))
    }

    fn pin_at(&self, output_id: &str, (x, y): (f64, f64)) -> Option<PinId> {
        self.stacking.iter().rev().copied().find(|pin_id| {
            self.views
                .get(&PinViewKey {
                    pin_id: *pin_id,
                    output_id: output_id.to_owned(),
                })
                .is_some_and(|view| {
                    view.image_mapped
                        && view.input_rectangles.iter().any(|rect| {
                            x >= f64::from(rect.x)
                                && x < f64::from(rect.right())
                                && y >= f64::from(rect.y)
                                && y < f64::from(rect.bottom())
                        })
                })
        })
    }

    fn pin_for_surface(&self, surface: &wl_surface::WlSurface) -> Option<PinId> {
        self.menu_view
            .as_ref()
            .and_then(|view| (view.layer.wl_surface() == surface).then_some(view.pin_id))
            .or_else(|| self.view_key_for_surface(surface).map(|key| key.pin_id))
            .or_else(|| {
                self.output_for_surface(surface)
                    .and(self.pointer_pin.or(self.focused_pin))
            })
    }

    fn focus_pin(&mut self, pin_id: Option<PinId>, queue_handle: &QueueHandle<Self>) {
        if self.focused_pin == pin_id {
            return;
        }
        // Several pins share one keyboard surface. Logical focus can change
        // without wl_keyboard.leave, including before a crop drag begins.
        // Pointer capture has already selected the crop owner during a drag.
        self.focused_pin = pin_id;
        let effects = self.model.cancel_crops_except(pin_id);
        if let Err(error) = self.apply_effects(effects, queue_handle) {
            self.fatal = Some(error);
        }
    }

    fn promote_pin_keyboards_if_idle(&mut self) {
        if self.model.drag.is_some() {
            return;
        }
        for (id, layer) in &mut self.layers {
            if layer.keyboard_state == PinKeyboardState::Passive
                && self
                    .views
                    .iter()
                    .any(|(key, view)| key.output_id == *id && view.presented)
            {
                layer
                    .layer
                    .set_keyboard_interactivity(KeyboardInteractivity::OnDemand);
                layer.layer.commit();
                layer.keyboard_state = PinKeyboardState::OnDemand;
            }
        }
    }

    fn retire_view_buffers(&mut self, view: &mut PinView) {
        for buffer in view.buffers.iter_mut().filter_map(Option::take) {
            if buffer.compositor_is_using() {
                self.retired_buffers.push(buffer);
            }
        }
    }

    fn reap_retired_buffers(&mut self) {
        self.retired_buffers.retain(PinBuffer::compositor_is_using);
        if self.layers.is_empty()
            && self
                .transparent_backing
                .as_ref()
                .is_some_and(|backing| !backing.slot.has_active_buffers())
        {
            self.transparent_backing = None;
        }
    }

    fn drop_view(&mut self, key: &PinViewKey) {
        if self
            .menu_view
            .as_ref()
            .is_some_and(|view| view.pin_id == key.pin_id)
        {
            self.drop_menu_view();
        }
        if let Some(mut view) = self.views.remove(key) {
            view.swapchain.release();
            view.image.attach(None, 0, 0);
            view.image.commit();
            self.retire_view_buffers(&mut view);
        }
        if let Err(error) = self.sync_layer_input(&key.output_id) {
            self.fatal = Some(error);
        }
    }

    fn drop_layer(&mut self, output_id: &str) {
        let keys = self
            .views
            .keys()
            .filter(|key| key.output_id == output_id)
            .cloned()
            .collect::<Vec<_>>();
        for key in keys {
            self.drop_view(&key);
        }
        if let Some(layer) = self.layers.remove(output_id) {
            if self.focused_surface.as_ref() == Some(layer.layer.wl_surface()) {
                self.focused_pin = None;
                self.focused_surface = None;
            }
            layer.layer.wl_surface().attach(None, 0, 0);
            layer.layer.commit();
        }
    }

    fn drop_surface(&mut self, pin_id: PinId) {
        self.pending_presentations.remove(&pin_id);
        if self.focused_pin == Some(pin_id) {
            self.focused_pin = None;
        }
        if self.pointer_pin == Some(pin_id) {
            self.pointer_pin = None;
        }
        let keys = self
            .views
            .keys()
            .filter(|key| key.pin_id == pin_id)
            .cloned()
            .collect::<Vec<_>>();
        for key in keys {
            self.drop_view(&key);
        }
        if self.views.is_empty() {
            self.drop_all_surfaces();
        }
    }

    fn drop_all_surfaces(&mut self) {
        self.pending_presentations.clear();
        self.drop_menu_view();
        self.focused_pin = None;
        self.focused_surface = None;
        self.pointer_pin = None;
        let ids = self.layers.keys().cloned().collect::<Vec<_>>();
        for id in ids {
            self.drop_layer(&id);
        }
    }

    fn fail_pending_add(&mut self, pin_id: PinId, reason: String) {
        self.drop_surface(pin_id);
        if self.pending_adds.cancel(pin_id) {
            let cleanup_error = self.model.remove(pin_id).err();
            let reason = cleanup_error.map_or(reason.clone(), |error| {
                format!("{reason}; add cleanup also failed: {error}")
            });
            self.defer_surface_acknowledgement(PinSurfaceEvent::CommandFailed {
                pin_id: Some(pin_id),
                operation: "add",
                reason,
            });
        } else {
            self.defer_surface_acknowledgement(PinSurfaceEvent::CommandFailed {
                pin_id: Some(pin_id),
                operation: "pin presentation",
                reason,
            });
        }
    }

    fn defer_surface_acknowledgement(&mut self, event: PinSurfaceEvent) {
        if self.deferred_surface_acknowledgements.len() >= EVENT_CAPACITY {
            self.fatal = Some("bounded pin surface acknowledgement queue is full".to_owned());
            self.stop.store(true, Ordering::Release);
            return;
        }
        self.deferred_surface_acknowledgements.push_back(event);
    }

    fn arm_surface_acknowledgements(
        &mut self,
        connection: &Connection,
        queue_handle: &QueueHandle<Self>,
    ) {
        while let Some(barrier) =
            next_surface_acknowledgement_barrier(&mut self.deferred_surface_acknowledgements)
        {
            connection.display().sync(queue_handle, barrier);
        }
    }

    fn teardown(&mut self) {
        self.active_file_drag = None;
        self.drop_all_surfaces();
        self.pointers.clear();
        for (_, keyboard) in self.keyboards.drain(..) {
            keyboard.release();
        }
        self.data_devices.clear();
        self.drag_writer.shutdown();
    }

    fn emit(&mut self, event: PinSurfaceEvent) {
        match self.events.try_send(event) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) => {
                self.fatal = Some("bounded pin event queue is full".to_owned());
                self.stop.store(true, Ordering::Release);
            }
            Err(TrySendError::Disconnected(_)) => {
                self.fatal = Some("pin event receiver disconnected".to_owned());
                self.stop.store(true, Ordering::Release);
            }
        }
    }

    fn emit_best_effort(&self, event: PinSurfaceEvent) {
        let _ = self.events.try_send(event);
    }
}

fn exact_surface_pool(shm: &Shm, geometry: SurfaceGeometry) -> Result<SlotPool, String> {
    let length = geometry.pool_len()?;
    let pool = SlotPool::new(length, shm)
        .map_err(|error| format!("could not create pin shared-memory pool: {error}"))?;
    if pool.len() != length {
        return Err(format!(
            "pin shared-memory pool has {} bytes instead of the bounded {length} bytes",
            pool.len()
        ));
    }
    Ok(pool)
}

fn new_pin_buffer(
    shm: &Shm,
    memory_budget: &ImageMemoryBudget,
    geometry: SurfaceGeometry,
) -> Result<PinBuffer, String> {
    let bytes = u64::try_from(geometry.pool_len()?)
        .map_err(|_| "pin presentation memory does not fit u64".to_owned())?;
    let memory = memory_budget
        .try_reserve(bytes)
        .map_err(|error| error.to_string())?;
    let pool = exact_surface_pool(shm, geometry)?;
    Ok(PinBuffer {
        pool,
        memory,
        buffer: None,
        crop_buffer: None,
    })
}

fn add_surface_to_budget(
    current: u64,
    geometry: SurfaceGeometry,
    limit: u64,
) -> Result<u64, String> {
    let bytes = u64::try_from(geometry.pool_len()?)
        .map_err(|_| "pin presentation memory does not fit u64".to_owned())?;
    add_pool_bytes_to_budget(current, bytes, limit)
}

fn add_pool_bytes_to_budget(current: u64, bytes: u64, limit: u64) -> Result<u64, String> {
    let total = current
        .checked_add(bytes)
        .ok_or_else(|| "aggregate pin presentation memory overflowed".to_owned())?;
    if total > limit {
        return Err(format!(
            "aggregate pin presentation needs {total} bytes, above the {limit} byte limit"
        ));
    }
    Ok(total)
}

fn add_pin_slices_to_budget(
    mut total: u64,
    pin: &Pin,
    outputs: &[(&OutputGeometry, u32)],
    limits: PresentationLimits,
) -> Result<u64, String> {
    for (output, scale) in outputs {
        if pin_slice_geometry_for(pin, output, *scale, limits)?.is_some() {
            let surface = surface_geometry_for(pin, output, *scale, limits)?;
            for _ in 0..PIN_BUFFER_COUNT {
                total = add_surface_to_budget(total, surface, limits.maximum_buffer_bytes)?;
            }
        }
    }
    Ok(total)
}

fn surface_geometry_for(
    pin: &Pin,
    output: &OutputGeometry,
    buffer_scale: u32,
    limits: PresentationLimits,
) -> Result<SurfaceGeometry, String> {
    if buffer_scale == 0 {
        return Err("pin output buffer scale must be non-zero".to_owned());
    }
    let size = pin
        .presentation_size()
        .map_err(|error| format!("invalid pin presentation size: {error}"))?;
    let logical_width = checked_rounded_u32(size.width, "pin logical width")?.max(1);
    let logical_height = checked_rounded_u32(size.height, "pin logical height")?.max(1);
    let buffer_width = logical_width
        .checked_mul(buffer_scale)
        .ok_or_else(|| "pin buffer width overflowed".to_owned())?;
    let buffer_height = logical_height
        .checked_mul(buffer_scale)
        .ok_or_else(|| "pin buffer height overflowed".to_owned())?;
    if buffer_width > limits.maximum_dimension || buffer_height > limits.maximum_dimension {
        return Err(format!(
            "pin buffer {buffer_width}x{buffer_height} exceeds the {} pixel limit",
            limits.maximum_dimension
        ));
    }
    let buffer_bytes = u64::from(buffer_width)
        .checked_mul(u64::from(buffer_height))
        .and_then(|pixels| pixels.checked_mul(4))
        .ok_or_else(|| "pin buffer byte length overflowed".to_owned())?;
    if buffer_bytes > limits.maximum_buffer_bytes || buffer_bytes > i32::MAX as u64 {
        return Err(format!(
            "pin buffer needs {buffer_bytes} bytes, above the configured or wl_shm limit"
        ));
    }
    let origin = pin.global_origin();
    let margin_left = checked_rounded_i32(origin.x - output.logical_rect.min.x, "pin left margin")?;
    let margin_top = checked_rounded_i32(origin.y - output.logical_rect.min.y, "pin top margin")?;
    Ok(SurfaceGeometry {
        logical_width,
        logical_height,
        buffer_width,
        buffer_height,
        buffer_scale,
        margin_left,
        margin_top,
    })
}

fn menu_surface_geometry(
    pin: &Pin,
    menu: PinContextMenu,
    output: &OutputGeometry,
    buffer_scale: u32,
) -> Result<SurfaceGeometry, String> {
    let logical_width = checked_rounded_u32(menu.width, "pin menu width")?;
    let logical_height = checked_rounded_u32(menu.height, "pin menu height")?;
    let buffer_width = logical_width
        .checked_mul(buffer_scale)
        .ok_or_else(|| "pin menu buffer width overflowed".to_owned())?;
    let buffer_height = logical_height
        .checked_mul(buffer_scale)
        .ok_or_else(|| "pin menu buffer height overflowed".to_owned())?;
    let bounds = output.logical_rect;
    let origin = pin.global_origin();
    let x =
        (origin.x + menu.left).clamp(bounds.min.x, (bounds.max.x - menu.width).max(bounds.min.x));
    let y =
        (origin.y + menu.top).clamp(bounds.min.y, (bounds.max.y - menu.height).max(bounds.min.y));
    Ok(SurfaceGeometry {
        logical_width,
        logical_height,
        buffer_width,
        buffer_height,
        buffer_scale,
        margin_left: checked_rounded_i32(x - bounds.min.x, "pin menu left margin")?,
        margin_top: checked_rounded_i32(y - bounds.min.y, "pin menu top margin")?,
    })
}

fn pin_slice_geometry_for(
    pin: &Pin,
    output: &OutputGeometry,
    buffer_scale: u32,
    limits: PresentationLimits,
) -> Result<Option<PinSliceGeometry>, String> {
    if buffer_scale == 0 {
        return Err("pin output buffer scale must be non-zero".to_owned());
    }
    let pin_rect = pin
        .presentation_rect()
        .map_err(|error| format!("invalid pin presentation rectangle: {error}"))?;
    let Some(intersection) = pin_rect.intersection(output.logical_rect) else {
        return Ok(None);
    };
    let presentation_size = pin
        .presentation_size()
        .map_err(|error| format!("invalid pin presentation size: {error}"))?;
    let logical_width =
        checked_rounded_u32(intersection.width(), "pin slice logical width")?.max(1);
    let logical_height =
        checked_rounded_u32(intersection.height(), "pin slice logical height")?.max(1);
    let buffer_width = logical_width
        .checked_mul(buffer_scale)
        .ok_or_else(|| "pin slice buffer width overflowed".to_owned())?;
    let buffer_height = logical_height
        .checked_mul(buffer_scale)
        .ok_or_else(|| "pin slice buffer height overflowed".to_owned())?;
    if buffer_width > limits.maximum_dimension || buffer_height > limits.maximum_dimension {
        return Err(format!(
            "pin slice buffer {buffer_width}x{buffer_height} exceeds the {} pixel limit",
            limits.maximum_dimension
        ));
    }
    let buffer_bytes = u64::from(buffer_width)
        .checked_mul(u64::from(buffer_height))
        .and_then(|pixels| pixels.checked_mul(4))
        .ok_or_else(|| "pin slice buffer byte length overflowed".to_owned())?;
    if buffer_bytes > limits.maximum_buffer_bytes || buffer_bytes > i32::MAX as u64 {
        return Err(format!(
            "pin slice buffer needs {buffer_bytes} bytes, above the configured or wl_shm limit"
        ));
    }
    let margin_left = checked_rounded_i32(
        intersection.min.x - output.logical_rect.min.x,
        "pin slice left margin",
    )?;
    let margin_top = checked_rounded_i32(
        intersection.min.y - output.logical_rect.min.y,
        "pin slice top margin",
    )?;
    Ok(Some(PinSliceGeometry {
        surface: SurfaceGeometry {
            logical_width,
            logical_height,
            buffer_width,
            buffer_height,
            buffer_scale,
            margin_left,
            margin_top,
        },
        pin_offset_x: intersection.min.x - pin_rect.min.x,
        pin_offset_y: intersection.min.y - pin_rect.min.y,
        slice_width: intersection.width(),
        slice_height: intersection.height(),
        presentation_width: presentation_size.width,
        presentation_height: presentation_size.height,
    }))
}

fn pin_paint_geometry(
    slice: PinSliceGeometry,
    backing: SurfaceGeometry,
    output: &OutputGeometry,
) -> (PinSliceGeometry, bool) {
    // Wayland does not advertise the compositor's maximum texture size.
    // A viewport still imports the entire attached buffer. Do not introduce
    // a larger texture axis than this output's existing slice renderer uses;
    // very large zoomed images retain the bounded clipped-buffer path.
    let output_axis = output
        .logical_rect
        .width()
        .max(output.logical_rect.height())
        .round()
        * f64::from(backing.buffer_scale);
    if f64::from(backing.buffer_width.max(backing.buffer_height)) > output_axis {
        return (slice, false);
    }
    (
        PinSliceGeometry {
            surface: backing,
            pin_offset_x: 0.0,
            pin_offset_y: 0.0,
            slice_width: slice.presentation_width,
            slice_height: slice.presentation_height,
            presentation_width: slice.presentation_width,
            presentation_height: slice.presentation_height,
        },
        true,
    )
}

fn pin_viewport_source(geometry: PinSliceGeometry, backing: SurfaceGeometry) -> [f64; 4] {
    // Viewport source coordinates are after wl_surface.buffer_scale. Round
    // shared edges to the protocol's 24.8 grid, keeping even a sub-grid sliver
    // positive and wholly inside the attached buffer.
    let axis = |offset: f64, extent: f64, presentation: f64, logical: u32| {
        let limit = f64::from(logical) * 256.0;
        let start = (offset / presentation * limit)
            .round()
            .clamp(0.0, limit - 1.0);
        let end = ((offset + extent) / presentation * limit)
            .round()
            .clamp(start + 1.0, limit);
        (start / 256.0, (end - start) / 256.0)
    };
    let (x, width) = axis(
        geometry.pin_offset_x,
        geometry.slice_width,
        geometry.presentation_width,
        backing.logical_width,
    );
    let (y, height) = axis(
        geometry.pin_offset_y,
        geometry.slice_height,
        geometry.presentation_height,
        backing.logical_height,
    );
    [x, y, width, height]
}

fn pin_layer_geometry_for(output: &OutputGeometry) -> Result<SurfaceGeometry, String> {
    Ok(SurfaceGeometry {
        logical_width: checked_rounded_u32(output.logical_rect.width(), "pin layer width")?.max(1),
        logical_height: checked_rounded_u32(output.logical_rect.height(), "pin layer height")?
            .max(1),
        buffer_width: 1,
        buffer_height: 1,
        buffer_scale: 1,
        margin_left: 0,
        margin_top: 0,
    })
}

fn checked_rounded_u32(value: f64, name: &'static str) -> Result<u32, String> {
    if !value.is_finite() || value < 0.0 || value.round() > f64::from(u32::MAX) {
        return Err(format!("{name} is outside u32 range"));
    }
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "the finite non-negative u32 range check proves the rounded cast"
    )]
    Ok(value.round() as u32)
}

fn checked_rounded_i32(value: f64, name: &'static str) -> Result<i32, String> {
    if !value.is_finite()
        || value.round() < f64::from(i32::MIN)
        || value.round() > f64::from(i32::MAX)
    {
        return Err(format!("{name} is outside i32 range"));
    }
    #[allow(
        clippy::cast_possible_truncation,
        reason = "the finite i32 range check proves the rounded cast"
    )]
    Ok(value.round() as i32)
}

fn apply_layer_geometry(
    compositor: &CompositorState,
    layer: &PinShellSurface,
    geometry: SurfaceGeometry,
    input_rectangles: &[InputRect],
) -> Result<(), String> {
    layer.set_size(geometry.logical_width, geometry.logical_height);
    layer.set_margin(geometry.margin_top, 0, 0, geometry.margin_left);
    layer
        .set_buffer_scale(geometry.buffer_scale)
        .map_err(|_| "wl_surface does not support the required buffer scale".to_owned())?;
    set_pin_input_region(compositor, layer, input_rectangles)
}

fn set_pin_input_region(
    compositor: &CompositorState,
    layer: &PinShellSurface,
    input_rectangles: &[InputRect],
) -> Result<(), String> {
    let input_region = Region::new(compositor)
        .map_err(|error| format!("could not create pin input region: {error}"))?;
    for rectangle in input_rectangles {
        input_region.add(rectangle.x, rectangle.y, rectangle.width, rectangle.height);
    }
    layer.set_input_region(Some(input_region.wl_region()));
    Ok(())
}

fn drive_pin_runtime(
    connection: &Connection,
    event_queue: &mut EventQueue<PinRuntime>,
    runtime: &mut PinRuntime,
    wake: &UnixStream,
) -> Result<(), String> {
    let mut wake_bytes = [0_u8; 256];
    loop {
        event_queue
            .dispatch_pending(runtime)
            .map_err(|error| format!("pin Wayland dispatch failed: {error}"))?;
        runtime.retry_deferred_presentations(&event_queue.handle());
        runtime.process_commands(connection, &event_queue.handle())?;
        runtime.retry_deferred_draws(&event_queue.handle());
        #[cfg(feature = "gnome")]
        runtime.gnome_tick(&event_queue.handle())?;
        // The callback userdata carries the correlated terminal event. It is
        // installed only after every preceding null-buffer commit has been
        // queued, and the loop flushes the sync request before it can dispatch
        // the callback on a later iteration.
        runtime.arm_surface_acknowledgements(connection, &event_queue.handle());
        if let Some(error) = runtime.fatal.take() {
            return Err(error);
        }
        if runtime.stop.load(Ordering::Acquire) {
            return Ok(());
        }
        event_queue
            .flush()
            .map_err(|error| format!("pin Wayland flush failed: {error}"))?;
        let Some(read_guard) = event_queue.prepare_read() else {
            continue;
        };
        let (wayland_readiness, wake_readiness) = {
            let mut descriptors = [
                PollFd::new(event_queue, PollFlags::IN | PollFlags::ERR | PollFlags::HUP),
                PollFd::new(wake, PollFlags::IN | PollFlags::ERR | PollFlags::HUP),
            ];
            #[cfg(feature = "gnome")]
            let timeout = runtime.layer_shell.is_gnome().then_some(Timespec {
                tv_sec: 0,
                tv_nsec: 50_000_000,
            });
            #[cfg(not(feature = "gnome"))]
            let timeout = None;
            poll_pin_fds(&mut descriptors, timeout)?;
            (descriptors[0].revents(), descriptors[1].revents())
        };
        if wake_readiness.intersects(PollFlags::ERR | PollFlags::HUP) {
            drop(read_guard);
            return Err(format!(
                "pin command wake channel closed: {wake_readiness:?}"
            ));
        }
        if wake_readiness.contains(PollFlags::IN) {
            drop(read_guard);
            let mut wake = wake;
            loop {
                match wake.read(&mut wake_bytes) {
                    Ok(0) => return Err("pin command wake channel closed".to_owned()),
                    Ok(_) => {}
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                    Err(error) => return Err(format!("pin command wake read failed: {error}")),
                }
            }
            continue;
        }
        if wayland_readiness.intersects(PollFlags::ERR | PollFlags::HUP) {
            drop(read_guard);
            return Err(format!("pin Wayland socket closed: {wayland_readiness:?}"));
        }
        if wayland_readiness.contains(PollFlags::IN) {
            accept_wayland_read(read_guard.read())?;
        } else {
            drop(read_guard);
        }
        if connection.protocol_error().is_some() {
            return Err("pin Wayland connection reported a protocol error".to_owned());
        }
    }
}

fn poll_pin_fds(descriptors: &mut [PollFd<'_>], timeout: Option<Timespec>) -> Result<(), String> {
    loop {
        match poll(descriptors, timeout.as_ref()) {
            Ok(_) => return Ok(()),
            Err(Errno::INTR) => {}
            Err(error) => return Err(format!("pin event poll failed: {error}")),
        }
    }
}

fn accept_wayland_read(result: Result<usize, WaylandError>) -> Result<(), String> {
    match result {
        Ok(_) => Ok(()),
        Err(WaylandError::Io(error)) if error.kind() == io::ErrorKind::WouldBlock => Ok(()),
        Err(error) => Err(format!("pin Wayland socket read failed: {error}")),
    }
}

impl CompositorHandler for PinRuntime {
    fn scale_factor_changed(
        &mut self,
        _connection: &Connection,
        queue_handle: &QueueHandle<Self>,
        surface: &wl_surface::WlSurface,
        _new_factor: i32,
    ) {
        if self
            .menu_view
            .as_ref()
            .is_some_and(|view| view.layer.wl_surface() == surface)
        {
            if let Err(error) = self.sync_menu_view(queue_handle) {
                self.fatal = Some(format!(
                    "could not refresh pin menu after a scale change: {error}"
                ));
            }
            return;
        }
        let result = if let Some(key) = self.view_key_for_surface(surface) {
            self.sync_surface(key.pin_id, queue_handle)
        } else if self.output_for_surface(surface).is_some() {
            self.synchronize_all_surfaces(queue_handle)
        } else {
            Ok(())
        };
        if let Err(error) = result {
            self.fatal = Some(format!(
                "could not refresh pin surfaces after a scale change: {error}"
            ));
        }
    }

    fn transform_changed(
        &mut self,
        _connection: &Connection,
        _queue_handle: &QueueHandle<Self>,
        _surface: &wl_surface::WlSurface,
        _new_transform: wl_output::Transform,
    ) {
    }

    fn frame(
        &mut self,
        _connection: &Connection,
        queue_handle: &QueueHandle<Self>,
        surface: &wl_surface::WlSurface,
        _time: u32,
    ) {
        if self
            .menu_view
            .as_ref()
            .is_some_and(|view| view.layer.wl_surface() == surface)
        {
            if let Some(view) = self.menu_view.as_mut() {
                view.pacer.frame_done();
            }
            if self
                .menu_view
                .as_ref()
                .is_some_and(|view| view.pacer.needs_retry())
                && let Err(error) = self.draw_menu_view(queue_handle)
            {
                self.fatal = Some(format!("could not redraw pin menu: {error}"));
            }
            return;
        }
        if let Some(id) = self.output_for_surface(surface)
            && let Some(layer) = self.layers.get_mut(&id)
        {
            if layer.keyboard_state == PinKeyboardState::AwaitingMap {
                layer.keyboard_state = PinKeyboardState::Passive;
            }
            self.promote_pin_keyboards_if_idle();
        }
    }

    fn surface_enter(
        &mut self,
        _connection: &Connection,
        _queue_handle: &QueueHandle<Self>,
        _surface: &wl_surface::WlSurface,
        _output: &wl_output::WlOutput,
    ) {
    }

    fn surface_leave(
        &mut self,
        _connection: &Connection,
        _queue_handle: &QueueHandle<Self>,
        _surface: &wl_surface::WlSurface,
        _output: &wl_output::WlOutput,
    ) {
    }
}

impl OutputHandler for PinRuntime {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.output_state
    }

    fn new_output(
        &mut self,
        _connection: &Connection,
        queue_handle: &QueueHandle<Self>,
        _output: wl_output::WlOutput,
    ) {
        if let Err(error) = self.refresh_outputs(queue_handle) {
            self.fatal = Some(error);
        }
    }

    fn update_output(
        &mut self,
        _connection: &Connection,
        queue_handle: &QueueHandle<Self>,
        _output: wl_output::WlOutput,
    ) {
        if let Err(error) = self.refresh_outputs(queue_handle) {
            self.fatal = Some(error);
        }
    }

    fn output_destroyed(
        &mut self,
        _connection: &Connection,
        queue_handle: &QueueHandle<Self>,
        output: wl_output::WlOutput,
    ) {
        // SCTK invokes this callback before removing the output from its
        // internal list, so explicitly omit it during reconciliation.
        if let Err(error) = self.refresh_outputs_excluding(queue_handle, Some(&output)) {
            self.fatal = Some(error);
        }
    }
}

impl SeatHandler for PinRuntime {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.seat_state
    }

    fn new_seat(
        &mut self,
        _connection: &Connection,
        _queue_handle: &QueueHandle<Self>,
        _seat: wl_seat::WlSeat,
    ) {
    }

    fn new_capability(
        &mut self,
        _connection: &Connection,
        queue_handle: &QueueHandle<Self>,
        seat: wl_seat::WlSeat,
        capability: Capability,
    ) {
        match capability {
            Capability::Pointer if !self.pointers.iter().any(|(known, _)| known == &seat) => {
                // Prepare the legacy cursor surface once with the seat, never
                // during a pin drag. SCTK uses compositor cursor shapes when
                // available and loads the theme only for its fallback.
                let cursor_surface = self.compositor.create_surface(queue_handle);
                match self.seat_state.get_pointer_with_theme::<Self, ()>(
                    queue_handle,
                    &seat,
                    self.shm.wl_shm(),
                    cursor_surface.clone(),
                    ThemeSpec::default(),
                ) {
                    Ok(pointer) => {
                        if let Some(manager) = self.data_device_manager.as_ref()
                            && !self.data_devices.iter().any(|known| known.seat == seat)
                        {
                            self.data_devices.push(PinDataDevice {
                                seat: seat.clone(),
                                device: manager.get_data_device(queue_handle, &seat),
                            });
                        }
                        self.pointers.push((seat, pointer));
                    }
                    Err(error) => {
                        cursor_surface.destroy();
                        self.fatal = Some(format!("could not create pin pointer: {error}"));
                    }
                }
            }
            Capability::Keyboard if !self.keyboards.iter().any(|(known, _)| known == &seat) => {
                match self.seat_state.get_keyboard(queue_handle, &seat, None) {
                    Ok(keyboard) => self.keyboards.push((seat, keyboard)),
                    Err(error) => {
                        self.fatal = Some(format!("could not create pin keyboard: {error}"));
                    }
                }
            }
            _ => {}
        }
    }

    fn remove_capability(
        &mut self,
        _connection: &Connection,
        queue_handle: &QueueHandle<Self>,
        seat: wl_seat::WlSeat,
        capability: Capability,
    ) {
        match capability {
            Capability::Pointer => {
                self.active_file_drag = None;
                // ThemedPointer drops its pointer, shape device and fallback
                // cursor surface together.
                self.pointers.retain(|(known, _)| known != &seat);
                self.data_devices.retain(|known| known.seat != seat);
                let effects = self.model.cancel_pointer_interaction();
                if let Err(error) = self.apply_effects(effects, queue_handle) {
                    self.fatal = Some(format!(
                        "could not restore the pin input region after pointer loss: {error}"
                    ));
                }
            }
            Capability::Keyboard => {
                let mut retained = Vec::with_capacity(self.keyboards.len());
                for (known_seat, keyboard) in self.keyboards.drain(..) {
                    if known_seat == seat {
                        keyboard.release();
                    } else {
                        retained.push((known_seat, keyboard));
                    }
                }
                self.keyboards = retained;
                self.control_modifier = false;
                self.shift_modifier = false;
            }
            _ => {}
        }
    }

    fn remove_seat(
        &mut self,
        connection: &Connection,
        queue_handle: &QueueHandle<Self>,
        seat: wl_seat::WlSeat,
    ) {
        self.remove_capability(connection, queue_handle, seat.clone(), Capability::Pointer);
        self.remove_capability(connection, queue_handle, seat, Capability::Keyboard);
    }
}

impl KeyboardHandler for PinRuntime {
    fn enter(
        &mut self,
        _connection: &Connection,
        queue_handle: &QueueHandle<Self>,
        _keyboard: &wl_keyboard::WlKeyboard,
        surface: &wl_surface::WlSurface,
        _serial: u32,
        _raw: &[u32],
        _keysyms: &[Keysym],
    ) {
        self.focus_pin(self.pin_for_surface(surface), queue_handle);
        self.focused_surface = Some(surface.clone());
    }

    fn leave(
        &mut self,
        _connection: &Connection,
        queue_handle: &QueueHandle<Self>,
        _keyboard: &wl_keyboard::WlKeyboard,
        surface: &wl_surface::WlSurface,
        _serial: u32,
    ) {
        if self.output_for_surface(surface).is_some() {
            let effects = self.model.cancel_crops();
            if let Err(error) = self.apply_effects(effects, queue_handle) {
                self.fatal = Some(error);
            }
        }
        if self.focused_surface.as_ref() == Some(surface) {
            self.focused_pin = None;
            self.focused_surface = None;
        }
        self.control_modifier = false;
        self.shift_modifier = false;
    }

    fn press_key(
        &mut self,
        _connection: &Connection,
        queue_handle: &QueueHandle<Self>,
        _keyboard: &wl_keyboard::WlKeyboard,
        _serial: u32,
        event: KeyEvent,
    ) {
        let Some(pin_id) = self.focused_pin else {
            return;
        };
        let previous = self.model.store.get(pin_id).ok().cloned();
        let previous_payload = self.model.payload(pin_id).ok().cloned();
        let outputs = self.output_geometries();
        let result = self
            .model
            .key_event(
                pin_id,
                event.keysym,
                self.control_modifier,
                self.shift_modifier,
                &outputs,
            )
            .map_err(|error| error.to_string())
            .and_then(|effects| {
                self.validate_presentation_budget()?;
                self.apply_effects(effects, queue_handle)
            });
        if let Err(reason) = result {
            if let Some(previous) = previous
                && let Ok(pin) = self.model.store.get_mut(pin_id)
            {
                *pin = previous;
            }
            if let Some(payload) = previous_payload {
                self.model.payloads.insert(pin_id, payload);
            }
            if let Err(error) = self.sync_surface(pin_id, queue_handle) {
                self.fatal = Some(error);
            }
            self.emit(PinSurfaceEvent::CommandFailed {
                pin_id: Some(pin_id),
                operation: "pin keyboard shortcut",
                reason,
            });
        }
    }

    fn repeat_key(
        &mut self,
        _connection: &Connection,
        _queue_handle: &QueueHandle<Self>,
        _keyboard: &wl_keyboard::WlKeyboard,
        _serial: u32,
        _event: KeyEvent,
    ) {
    }

    fn release_key(
        &mut self,
        _connection: &Connection,
        _queue_handle: &QueueHandle<Self>,
        _keyboard: &wl_keyboard::WlKeyboard,
        _serial: u32,
        _event: KeyEvent,
    ) {
    }

    fn update_modifiers(
        &mut self,
        _connection: &Connection,
        _queue_handle: &QueueHandle<Self>,
        _keyboard: &wl_keyboard::WlKeyboard,
        _serial: u32,
        modifiers: Modifiers,
        _raw_modifiers: RawModifiers,
        _layout: u32,
    ) {
        self.control_modifier = modifiers.ctrl;
        self.shift_modifier = modifiers.shift;
    }
}

impl PointerHandler for PinRuntime {
    fn pointer_frame(
        &mut self,
        connection: &Connection,
        queue_handle: &QueueHandle<Self>,
        pointer: &wl_pointer::WlPointer,
        events: &[PointerEvent],
    ) {
        let Some((seat, themed)) = self
            .pointers
            .iter()
            .find(|(_, known)| known.pointer() == pointer)
        else {
            return;
        };
        if events
            .iter()
            .any(|event| matches!(event.kind, PointerEventKind::Enter { .. }))
        {
            // Cursor ownership changes on every entry, including re-entry
            // and entry into a pin menu. Do not inherit another client's caret.
            let _ = themed.set_cursor(connection, CursorIcon::Default);
        }
        let seat = seat.clone();
        self.handle_pointer_events(events, Some(&seat), queue_handle);
    }
}

impl DataSourceHandler for PinRuntime {
    fn accept_mime(
        &mut self,
        _connection: &Connection,
        _queue_handle: &QueueHandle<Self>,
        _source: &wl_data_source::WlDataSource,
        _mime_type: Option<String>,
    ) {
    }

    fn send_request(
        &mut self,
        _connection: &Connection,
        _queue_handle: &QueueHandle<Self>,
        source: &wl_data_source::WlDataSource,
        mime_type: String,
        fd: WritePipe,
    ) {
        self.queue_pin_drag_transfer(source, &mime_type, fd);
    }

    fn cancelled(
        &mut self,
        _connection: &Connection,
        _queue_handle: &QueueHandle<Self>,
        source: &wl_data_source::WlDataSource,
    ) {
        self.finish_pin_file_drag(source);
    }

    fn dnd_dropped(
        &mut self,
        _connection: &Connection,
        _queue_handle: &QueueHandle<Self>,
        _source: &wl_data_source::WlDataSource,
    ) {
    }

    fn dnd_finished(
        &mut self,
        _connection: &Connection,
        _queue_handle: &QueueHandle<Self>,
        source: &wl_data_source::WlDataSource,
    ) {
        self.finish_pin_file_drag(source);
    }

    fn action(
        &mut self,
        _connection: &Connection,
        _queue_handle: &QueueHandle<Self>,
        _source: &wl_data_source::WlDataSource,
        _action: DndAction,
    ) {
    }
}

impl DataDeviceHandler for PinRuntime {
    fn enter(
        &mut self,
        _connection: &Connection,
        _queue_handle: &QueueHandle<Self>,
        data_device: &wl_data_device::WlDataDevice,
        _x: f64,
        _y: f64,
        _surface: &wl_surface::WlSurface,
    ) {
        let offer = self
            .data_devices
            .iter()
            .find(|known| known.device.inner() == data_device)
            .and_then(|known| known.device.data().drag_offer());
        if let Some(offer) = offer {
            offer.accept_mime_type(offer.serial, None);
            offer.set_actions(DndAction::empty(), DndAction::empty());
        }
    }

    fn leave(
        &mut self,
        _connection: &Connection,
        _queue_handle: &QueueHandle<Self>,
        _data_device: &wl_data_device::WlDataDevice,
    ) {
    }

    fn motion(
        &mut self,
        _connection: &Connection,
        _queue_handle: &QueueHandle<Self>,
        _data_device: &wl_data_device::WlDataDevice,
        _x: f64,
        _y: f64,
    ) {
    }

    fn selection(
        &mut self,
        _connection: &Connection,
        _queue_handle: &QueueHandle<Self>,
        _data_device: &wl_data_device::WlDataDevice,
    ) {
    }

    fn drop_performed(
        &mut self,
        _connection: &Connection,
        _queue_handle: &QueueHandle<Self>,
        _data_device: &wl_data_device::WlDataDevice,
    ) {
    }
}

impl DataOfferHandler for PinRuntime {
    fn source_actions(
        &mut self,
        _connection: &Connection,
        _queue_handle: &QueueHandle<Self>,
        _offer: &mut DragOffer,
        _actions: DndAction,
    ) {
    }

    fn selected_action(
        &mut self,
        _connection: &Connection,
        _queue_handle: &QueueHandle<Self>,
        _offer: &mut DragOffer,
        _actions: DndAction,
    ) {
    }
}

impl LayerShellHandler for PinRuntime {
    fn closed(
        &mut self,
        _connection: &Connection,
        _queue_handle: &QueueHandle<Self>,
        layer: &LayerSurface,
    ) {
        if self
            .menu_view
            .as_ref()
            .is_some_and(|view| view.layer == *layer)
        {
            let pin_id = self.menu_view.as_ref().map(|view| view.pin_id);
            let view = self.menu_view.take();
            if let Some(view) = view
                && self.focused_surface.as_ref() == Some(view.layer.wl_surface())
            {
                self.focused_surface = None;
            }
            if let Some(pin_id) = pin_id
                && let Ok(payload) = self.model.payload_mut(pin_id)
            {
                payload.context_menu = None;
            }
            return;
        }
        let output_id = self
            .layers
            .iter()
            .find_map(|(id, view)| (view.layer == *layer).then_some(id.clone()));
        if let Some(output_id) = output_id {
            self.model.drag = None;
            self.drop_layer(&output_id);
        }
        // Output callbacks reconcile the retained pin models with surviving outputs.
    }

    fn configure(
        &mut self,
        _connection: &Connection,
        queue_handle: &QueueHandle<Self>,
        layer: &LayerSurface,
        _configure: LayerSurfaceConfigure,
        _serial: u32,
    ) {
        if self
            .menu_view
            .as_ref()
            .is_some_and(|view| view.layer == *layer)
        {
            if let Some(view) = self.menu_view.as_mut() {
                view.configured = true;
            }
            if let Err(error) = self.draw_menu_view(queue_handle) {
                self.fatal = Some(format!("initial pin menu draw failed: {error}"));
            }
            return;
        }
        let output_id = self
            .layers
            .iter()
            .find_map(|(id, view)| (view.layer == *layer).then_some(id.clone()));
        let Some(output_id) = output_id else {
            return;
        };
        let map_result = (|| -> Result<(), String> {
            let Some(view) = self.layers.get_mut(&output_id) else {
                return Ok(());
            };
            view.configured = true;
            if !view.mapped {
                let surface = view.layer.wl_surface();
                view.root_buffer.attach_to(surface).map_err(|error| {
                    format!("could not attach transparent pin backing: {error}")
                })?;
                surface.damage_buffer(0, 0, 1, 1);
                surface.frame(queue_handle, FrameCallbackData(surface.clone()));
                view.layer.commit();
                view.mapped = true;
            }
            Ok(())
        })();
        if let Err(error) = map_result.and_then(|()| self.synchronize_all_surfaces(queue_handle)) {
            self.fatal = Some(format!("could not configure pin output layer: {error}"));
        }
    }
}

#[derive(Debug)]
struct PinFrameCallback {
    key: PinViewKey,
    surface: wl_surface::WlSurface,
    generation: u64,
}

impl Dispatch<wl_callback::WlCallback, PinFrameCallback> for PinRuntime {
    fn event(
        state: &mut Self,
        _callback: &wl_callback::WlCallback,
        event: wl_callback::Event,
        data: &PinFrameCallback,
        _connection: &Connection,
        _queue_handle: &QueueHandle<Self>,
    ) {
        if !matches!(event, wl_callback::Event::Done { .. }) {
            return;
        }
        let Some(view) = state.views.get_mut(&data.key) else {
            return;
        };
        if view.image != data.surface || view.frame_generation != data.generation {
            return;
        }
        view.pacer.frame_done();
        view.presented = view.image_mapped;
        state.promote_pin_keyboards_if_idle();
        let pin_id = data.key.pin_id;
        let fully_presented = state
            .views
            .iter()
            .filter(|(key, _)| key.pin_id == pin_id)
            .all(|(_, view)| view.geometry.is_none() || view.presented);
        if state
            .pending_adds
            .presented(pin_id, fully_presented, fully_presented)
        {
            state.emit(PinSurfaceEvent::Added { pin_id });
        }
    }
}

impl ShmHandler for PinRuntime {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

impl Dispatch<wl_callback::WlCallback, VisibilityBarrier> for PinRuntime {
    fn event(
        state: &mut Self,
        _callback: &wl_callback::WlCallback,
        event: wl_callback::Event,
        barrier: &VisibilityBarrier,
        _connection: &Connection,
        _queue_handle: &QueueHandle<Self>,
    ) {
        if !matches!(event, wl_callback::Event::Done { .. }) {
            return;
        }
        if state.visibility_generation == barrier.generation && state.model.hidden == barrier.hidden
        {
            state.emit(PinSurfaceEvent::VisibilityChanged {
                hidden: barrier.hidden,
            });
        }
    }
}

impl Dispatch<wl_callback::WlCallback, SurfaceAcknowledgementBarrier> for PinRuntime {
    fn event(
        state: &mut Self,
        _callback: &wl_callback::WlCallback,
        event: wl_callback::Event,
        barrier: &SurfaceAcknowledgementBarrier,
        _connection: &Connection,
        _queue_handle: &QueueHandle<Self>,
    ) {
        if matches!(event, wl_callback::Event::Done { .. }) {
            state.emit(barrier.acknowledged());
        }
    }
}

delegate_registry!(PinRuntime);
wayland_client::delegate_noop!(PinRuntime: WpViewporter);
wayland_client::delegate_noop!(PinRuntime: WpViewport);

impl ProvidesRegistryState for PinRuntime {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry_state
    }

    registry_handlers![OutputState, SeatState];
}

smithay_client_toolkit::delegate_dispatch2!(PinRuntime);

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use rolling_pin_core::{GlobalLogical, PinConstraints, Rect, Size};

    use super::*;

    #[test]
    fn published_pin_event_notifies_the_owner() {
        let (sender, receiver) = mpsc::sync_channel(1);
        let notifications = Arc::new(AtomicUsize::new(0));
        let observed = Arc::clone(&notifications);
        let sender = PinEventSender {
            sender,
            owner_wake: EventNotifier::new(move || {
                observed.fetch_add(1, Ordering::Relaxed);
            }),
        };

        sender.try_send(PinSurfaceEvent::Stopped).unwrap();

        assert!(matches!(receiver.try_recv(), Ok(PinSurfaceEvent::Stopped)));
        assert_eq!(notifications.load(Ordering::Relaxed), 1);
    }

    fn output(id: &str, x: f64, width: f64) -> OutputGeometry {
        OutputGeometry::new(
            id,
            Rect::<GlobalLogical>::from_xywh(x, 0.0, width, 300.0).unwrap(),
        )
        .unwrap()
    }

    fn image(width: u32, height: u32, rgba: [u8; 4]) -> Arc<Image> {
        let pixel_count = usize::try_from(u64::from(width) * u64::from(height)).unwrap();
        Arc::new(Image::from_rgba(width, height, rgba.repeat(pixel_count)).unwrap())
    }

    fn image_with_alpha(width: u32, height: u32, alpha: &[u8]) -> Arc<Image> {
        assert_eq!(
            alpha.len(),
            usize::try_from(u64::from(width) * u64::from(height)).unwrap()
        );
        let mut rgba = Vec::with_capacity(alpha.len() * 4);
        for alpha in alpha {
            rgba.extend_from_slice(&[20, 40, 60, *alpha]);
        }
        Arc::new(Image::from_rgba(width, height, rgba).unwrap())
    }

    fn input_geometry(
        logical_width: u32,
        logical_height: u32,
        buffer_scale: u32,
    ) -> SurfaceGeometry {
        SurfaceGeometry {
            logical_width,
            logical_height,
            buffer_width: logical_width * buffer_scale,
            buffer_height: logical_height * buffer_scale,
            buffer_scale,
            margin_left: 0,
            margin_top: 0,
        }
    }

    #[test]
    fn fixed_pin_layer_uses_one_pixel_regardless_of_monitor_dimensions() {
        let monitor = OutputGeometry::new(
            "large",
            Rect::from_xywh(2_560.0, -240.0, 3_840.0, 2_160.0).unwrap(),
        )
        .unwrap();
        let geometry = pin_layer_geometry_for(&monitor).unwrap();
        assert_eq!(
            (geometry.logical_width, geometry.logical_height),
            (3_840, 2_160)
        );
        assert_eq!(
            (
                geometry.buffer_width,
                geometry.buffer_height,
                geometry.buffer_scale
            ),
            (1, 1, 1)
        );
        assert_eq!((geometry.margin_left, geometry.margin_top), (0, 0));
        assert_eq!(geometry.pool_len().unwrap(), 64);
    }

    #[test]
    fn pin_input_regions_follow_the_image_inside_the_fixed_output_layer() {
        let geometry = PinSliceGeometry {
            surface: SurfaceGeometry {
                margin_left: 75,
                margin_top: 90,
                ..input_geometry(20, 30, 2)
            },
            pin_offset_x: 10.0,
            pin_offset_y: 0.0,
            slice_width: 20.0,
            slice_height: 30.0,
            presentation_width: 40.0,
            presentation_height: 30.0,
        };
        let pixels = [InputRect::from_edges(15, 5, 25, 15).unwrap()];
        let input = pin_layer_input_rectangles(&pixels, geometry).unwrap();
        assert_eq!(input, [InputRect::from_edges(80, 95, 90, 105).unwrap()]);
    }

    fn pin(
        config: &Config,
        output: &OutputGeometry,
        origin: Point<GlobalLogical>,
        logical_size: Size<GlobalLogical>,
        source: &Image,
    ) -> Pin {
        Pin::new(
            output,
            origin,
            logical_size,
            u64::try_from(source.as_rgba().len()).unwrap(),
            PinConstraints::from_config(config).unwrap(),
        )
        .unwrap()
    }

    fn assert_close(actual: f64, expected: f64) {
        assert!((actual - expected).abs() < 1.0e-9, "{actual} != {expected}");
    }

    fn activate_context_menu_item(
        model: &mut PinModel,
        pin_id: PinId,
        control: HoverControl,
        output: &OutputGeometry,
    ) -> Vec<ModelEffect> {
        model.press(pin_id, 10.0, 10.0, BTN_RIGHT).unwrap();
        let page = match control {
            HoverControl::ResetSize | HoverControl::SizeDown | HoverControl::SizeUp => {
                Some(HoverControl::Size)
            }
            HoverControl::ResetOpacity | HoverControl::OpacityDown | HoverControl::OpacityUp => {
                Some(HoverControl::Opacity)
            }
            _ => None,
        };
        if let Some(parent) = page {
            model
                .select_menu(pin_id, parent, std::slice::from_ref(output))
                .unwrap();
        }
        let menu = model.payload(pin_id).unwrap().context_menu.unwrap();
        let row = menu
            .rows()
            .find(|row| row.control == Some(control))
            .unwrap();
        let x = menu.left + 10.0;
        let y = row.top + row.height / 2.0;
        model.press(pin_id, x, y, BTN_LEFT).unwrap();
        model
            .release(pin_id, x, y, BTN_LEFT, std::slice::from_ref(output))
            .unwrap()
    }

    #[test]
    fn disjoint_transparent_pin_gaps_remain_click_through() {
        let source = image_with_alpha(5, 1, &[255, 0, 0, 0, 255]);
        let rectangles =
            pin_input_rectangles(&source, input_geometry(50, 10, 2), None, false, false).unwrap();

        assert!(rectangles.iter().any(|rectangle| rectangle.x == 0));
        assert!(rectangles.iter().any(|rectangle| rectangle.right() == 50));
        assert!(!rectangles.iter().any(|rectangle| rectangle.x <= 25
            && rectangle.right() > 25
            && rectangle.y <= 5
            && rectangle.bottom() > 5));
    }

    #[test]
    fn pin_input_region_handles_fully_transparent_and_opaque_sources() {
        let geometry = input_geometry(80, 40, 1);
        let transparent = image_with_alpha(2, 2, &[0; 4]);
        let full = vec![InputRect {
            x: 0,
            y: 0,
            width: 80,
            height: 40,
        }];
        let transparent_rectangles =
            pin_input_rectangles(&transparent, geometry, None, false, false).unwrap();
        assert!(!transparent_rectangles.is_empty());
        assert_ne!(transparent_rectangles, full);
        assert!(transparent_rectangles.iter().all(|rectangle| {
            rectangle.y < 2 || rectangle.bottom() > 38 || rectangle.x < 2 || rectangle.right() > 78
        }));

        let opaque = image_with_alpha(2, 2, &[255; 4]);
        assert_eq!(
            pin_input_rectangles(&opaque, geometry, None, false, false).unwrap(),
            full
        );
    }

    #[test]
    fn pin_input_region_maps_fractional_presentation_scale_in_surface_coordinates() {
        let config = Config::default();
        let output = output("one", 0.0, 500.0);
        let source = image_with_alpha(4, 2, &[0, 255, 0, 0, 0, 0, 0, 0]);
        let pin = pin(
            &config,
            &output,
            Point::new(20.0, 20.0),
            Size::new(101.0, 50.5),
            &source,
        );
        let pin_id = pin.id();
        let mut model = PinModel::new(&config).unwrap();
        model.add(pin, Arc::clone(&source)).unwrap();
        model
            .wheel(pin_id, 50.0, 40.0, 1.0, true, std::slice::from_ref(&output))
            .unwrap();
        let geometry = surface_geometry_for(
            model.store.get(pin_id).unwrap(),
            &output,
            3,
            PresentationLimits {
                maximum_dimension: 1_000,
                maximum_buffer_bytes: 1_000_000,
            },
        )
        .unwrap();
        assert_eq!(geometry.logical_width, 111);
        assert_eq!(geometry.logical_height, 56);
        assert_eq!(geometry.buffer_scale, 3);
        let rectangles = pin_input_rectangles(&source, geometry, None, false, false).unwrap();

        assert!(!rectangles.is_empty());
        assert_ne!(rectangles, vec![full_input_rect(geometry).unwrap()]);
    }

    #[test]
    fn pin_input_region_coarsens_pathological_masks_under_the_fixed_ceiling() {
        let width = 40_u32;
        let height = 40_u32;
        let alpha = (0..width * height)
            .map(|index| {
                let x = index % width;
                let y = index / width;
                if (x + y).is_multiple_of(2) { 255 } else { 0 }
            })
            .collect::<Vec<_>>();
        let source = image_with_alpha(width, height, &alpha);
        let geometry = input_geometry(400, 400, 2);

        assert!(
            fine_alpha_input_rectangles(&source, geometry, INPUT_REGION_ALPHA_RECTANGLE_BUDGET,)
                .unwrap()
                .is_none()
        );
        let menu = PinContextMenu::at(20.0, 20.0, 400.0, 400.0).unwrap();
        let rectangles = pin_input_rectangles(&source, geometry, Some(menu), false, false).unwrap();
        assert!(rectangles.len() <= MAX_INPUT_REGION_RECTANGLES);
        assert!(rectangles.iter().all(|rectangle| {
            rectangle.x >= 0
                && rectangle.y >= 0
                && rectangle.right() <= 400
                && rectangle.bottom() <= 400
        }));
    }

    #[test]
    fn pin_input_region_bounds_metadata_for_one_adversarial_sparse_row() {
        let width = 2_048_u32;
        let alpha = (0..width)
            .map(|x| if x.is_multiple_of(2) { 255 } else { 0 })
            .collect::<Vec<_>>();
        let source = image_with_alpha(width, 1, &alpha);
        let geometry = input_geometry(20_480, 10, 1);

        assert!(
            fine_alpha_input_rectangles(&source, geometry, INPUT_REGION_ALPHA_RECTANGLE_BUDGET,)
                .unwrap()
                .is_none()
        );
        let rectangles = pin_input_rectangles(&source, geometry, None, false, false).unwrap();
        assert!(rectangles.len() <= INPUT_REGION_ALPHA_RECTANGLE_BUDGET);
    }

    #[test]
    fn context_menu_uses_its_own_surface_and_preserves_transparent_pin_gaps() {
        let source = image_with_alpha(1, 1, &[0]);
        let geometry = input_geometry(200, 100, 2);

        let without_menu = pin_input_rectangles(&source, geometry, None, false, false).unwrap();
        assert!(!without_menu.is_empty());
        assert_ne!(without_menu, vec![full_input_rect(geometry).unwrap()]);
        let menu = PinContextMenu::at(20.0, 10.0, 200.0, 100.0).unwrap();
        let with_menu = pin_input_rectangles(&source, geometry, Some(menu), false, false).unwrap();
        assert_eq!(with_menu, without_menu);
        assert!((menu.width - CONTEXT_MENU_LOGICAL_WIDTH).abs() < f64::EPSILON);
        assert!((menu.height - menu_logical_height()).abs() < f64::EPSILON);
    }

    #[test]
    fn menu_surface_keeps_full_size_when_the_pin_is_small_or_near_an_output_edge() {
        let config = Config::default();
        let output = output("one", 0.0, 400.0);
        let source = image(1, 1, [1, 2, 3, 255]);
        let pin = pin(
            &config,
            &output,
            Point::new(300.0, 240.0),
            Size::new(64.0, 50.0),
            &source,
        );
        let menu = PinContextMenu::at(60.0, 40.0, 64.0, 50.0).unwrap();
        let geometry = menu_surface_geometry(&pin, menu, &output, 2).unwrap();
        assert_eq!(
            (geometry.logical_width, geometry.logical_height),
            (300, 379)
        );
        assert_eq!((geometry.buffer_width, geometry.buffer_height), (600, 758));
        assert_eq!((geometry.margin_left, geometry.margin_top), (100, 0));
    }

    #[test]
    fn pin_drag_temporarily_expands_shaped_input_to_the_full_surface() {
        let config = Config::default();
        let output = output("one", 0.0, 500.0);
        let source = image_with_alpha(3, 3, &[255, 0, 255, 255, 0, 255, 255, 0, 255]);
        let pin = pin(
            &config,
            &output,
            Point::new(20.0, 20.0),
            Size::new(100.0, 100.0),
            &source,
        );
        let pin_id = pin.id();
        let geometry = input_geometry(100, 100, 1);
        let mut model = PinModel::new(&config).unwrap();
        model.add(pin, Arc::clone(&source)).unwrap();

        let shaped = pin_input_rectangles(&source, geometry, None, false, false).unwrap();
        assert_ne!(shaped, vec![full_input_rect(geometry).unwrap()]);
        let press_effects = model.press(pin_id, 5.0, 50.0, BTN_LEFT).unwrap();
        assert!(matches!(
            &press_effects[..],
            [ModelEffect::RefreshInputRegion(id)] if *id == pin_id
        ));
        assert_eq!(
            pin_input_rectangles(
                &source,
                geometry,
                None,
                model.drag.is_some_and(|drag| drag.pin_id == pin_id),
                false,
            )
            .unwrap(),
            vec![InputRect {
                x: 0,
                y: 0,
                width: 100,
                height: 100,
            }]
        );

        let release_effects = model
            .release(pin_id, 5.0, 50.0, BTN_LEFT, std::slice::from_ref(&output))
            .unwrap();
        assert!(
            release_effects
                .iter()
                .any(|effect| matches!(effect, ModelEffect::Reposition(id) if *id == pin_id))
        );
        assert!(model.drag.is_none());
        assert_eq!(
            pin_input_rectangles(&source, geometry, None, false, false).unwrap(),
            shaped
        );

        model.press(pin_id, 5.0, 50.0, BTN_LEFT).unwrap();
        let leave_effects = model.leave(pin_id).unwrap();
        assert!(matches!(
            &leave_effects[..],
            [ModelEffect::RefreshInputRegion(id)] if *id == pin_id
        ));
        assert!(model.drag.is_none());
    }

    #[test]
    fn pin_core_copy_uses_only_the_exact_pointer_release_serial() {
        assert_eq!(
            core_copy_release_serial(&PointerEventKind::Release {
                time: 10,
                button: BTN_LEFT,
                serial: 73,
            }),
            Some(73)
        );
        assert_eq!(
            core_copy_release_serial(&PointerEventKind::Press {
                time: 9,
                button: BTN_LEFT,
                serial: 72,
            }),
            None
        );
        assert_eq!(
            core_copy_release_serial(&PointerEventKind::Motion { time: 11 }),
            None
        );
    }

    #[test]
    fn control_left_press_is_the_only_pin_file_drag_trigger() {
        let press = PointerEventKind::Press {
            time: 10,
            button: BTN_LEFT,
            serial: 73,
        };
        assert_eq!(pin_file_drag_serial(true, false, &press), Some(73));
        assert_eq!(pin_file_drag_serial(false, false, &press), None);
        assert_eq!(pin_file_drag_serial(true, true, &press), None);
        assert_eq!(
            pin_file_drag_serial(
                true,
                false,
                &PointerEventKind::Press {
                    time: 11,
                    button: BTN_RIGHT,
                    serial: 74,
                },
            ),
            None
        );
        assert_eq!(
            pin_file_drag_serial(
                true,
                false,
                &PointerEventKind::Release {
                    time: 12,
                    button: BTN_LEFT,
                    serial: 75,
                },
            ),
            None
        );
    }

    #[test]
    fn pin_drag_file_is_private_uri_addressable_and_releases_its_budget() {
        assert_eq!(
            file_uri_list(Path::new("/tmp/Rolling Pin drag#1.png")).unwrap(),
            b"file:///tmp/Rolling%20Pin%20drag%231.png\r\n"
        );

        let directory =
            std::env::temp_dir().join(format!("rolling-pin-pin-drag-test-{}", Uuid::new_v4()));
        fs::create_dir(&directory).unwrap();
        let source = image(2, 1, [20, 40, 60, 255]);
        let encoded_bytes = stored_png_encoded_bytes(source.width(), source.height()).unwrap();
        let budget = ImageMemoryBudget::new(encoded_bytes);
        let cancelled = AtomicBool::new(false);
        let file = PinDragFile::create_in(&directory, &source, &budget, &cancelled).unwrap();

        assert_eq!(budget.in_use(), encoded_bytes);
        assert_eq!(
            fs::read(&file.path).unwrap(),
            encode_png_cancellable(&source, &cancelled).unwrap()
        );
        assert!(file.uri_list.starts_with(b"file:///"));
        assert!(file.uri_list.ends_with(b".png\r\n"));
        let path = file.path.clone();
        drop(file);

        assert_eq!(budget.in_use(), 0);
        assert!(!path.exists());
        assert!(!directory.exists());
    }

    #[test]
    fn pin_drag_transfer_streams_png_and_uri_without_copying_the_image() {
        let directory =
            std::env::temp_dir().join(format!("rolling-pin-pin-drag-test-{}", Uuid::new_v4()));
        fs::create_dir(&directory).unwrap();
        let source = image(2, 1, [20, 40, 60, 255]);
        let encoded_bytes = stored_png_encoded_bytes(source.width(), source.height()).unwrap();
        let budget = ImageMemoryBudget::new(encoded_bytes);
        let stop = AtomicBool::new(false);
        let file = PinDragFile::create_in(&directory, &source, &budget, &stop).unwrap();

        for (kind, expected) in [
            (PinDragTransferKind::Png, fs::read(&file.path).unwrap()),
            (PinDragTransferKind::UriList, file.uri_list.to_vec()),
        ] {
            let (mut reader, writer) = UnixStream::pair().unwrap();
            bounded_pin_drag_write(
                &PinDragWriteJob {
                    pin_id: PinId::new(),
                    file: Arc::clone(&file),
                    kind,
                    fd: writer.into(),
                },
                &stop,
            )
            .unwrap();
            let mut actual = Vec::new();
            reader.read_to_end(&mut actual).unwrap();
            assert_eq!(actual, expected);
        }
    }

    #[test]
    fn pin_core_copy_correlation_requires_trigger_and_core_context() {
        let config = Config::default();
        let output = output("one", 0.0, 300.0);
        let source = image(1, 1, [1, 2, 3, 255]);
        let pin_id = pin(
            &config,
            &output,
            Point::new(0.0, 0.0),
            Size::new(1.0, 1.0),
            &source,
        )
        .id();
        let mut correlations = CoreCopyCorrelations::<u32>::default();

        assert_eq!(
            retain_core_copy_correlation(&mut correlations, pin_id, None, true),
            None
        );
        assert_eq!(
            retain_core_copy_correlation(&mut correlations, pin_id, Some(73), false),
            None
        );
        assert!(correlations.pending.is_empty());
    }

    #[test]
    fn pin_core_copy_correlation_is_one_shot_and_directly_discardable() {
        let config = Config::default();
        let output = output("one", 0.0, 300.0);
        let source = image(1, 1, [1, 2, 3, 255]);
        let first_pin = pin(
            &config,
            &output,
            Point::new(0.0, 0.0),
            Size::new(1.0, 1.0),
            &source,
        )
        .id();
        let second_pin = pin(
            &config,
            &output,
            Point::new(2.0, 0.0),
            Size::new(1.0, 1.0),
            &source,
        )
        .id();
        let mut correlations = CoreCopyCorrelations::default();

        let exact = correlations.retain(first_pin, 73_u32).unwrap();
        assert_eq!(correlations.take(exact, first_pin), Some(73));
        assert_eq!(correlations.take(exact, first_pin), None);

        let mismatched = correlations.retain(first_pin, 74).unwrap();
        assert_eq!(correlations.take(mismatched, second_pin), None);
        assert_eq!(correlations.take(mismatched, first_pin), None);

        let unqueued = correlations.retain(first_pin, 75).unwrap();
        correlations.discard(unqueued);
        assert_eq!(correlations.take(unqueued, first_pin), None);
    }

    #[test]
    fn startup_deadline_and_cancellation_keep_typed_outcomes() {
        assert_eq!(
            pin_connection_error(&DiscoveryError::Timeout { timeout_ms: 5 }),
            PinStartupFailure::Timeout
        );
        assert_eq!(
            pin_connection_error(&DiscoveryError::Cancelled),
            PinStartupFailure::Cancelled
        );
        assert_eq!(
            pin_watchdog_outcome(WaylandSetupWatchdogOutcome::TimedOut, "output discovery"),
            Err(PinStartupFailure::Timeout)
        );
        assert_eq!(
            pin_watchdog_outcome(WaylandSetupWatchdogOutcome::Cancelled, "output discovery"),
            Err(PinStartupFailure::Cancelled)
        );
    }

    #[test]
    fn pending_add_ack_requires_configure_buffer_and_frame_once() {
        let config = Config::default();
        let output = output("one", 0.0, 300.0);
        let source = image(2, 1, [1, 2, 3, 255]);
        let pin = pin(
            &config,
            &output,
            Point::new(10.0, 10.0),
            Size::new(200.0, 100.0),
            &source,
        );
        let pin_id = pin.id();
        let mut pending = PendingAdds::default();

        pending.start(pin_id);
        assert!(!pending.presented(pin_id, false, false));
        assert!(!pending.presented(pin_id, true, false));
        assert!(pending.contains(pin_id));
        assert!(pending.presented(pin_id, true, true));
        assert!(!pending.contains(pin_id));
        assert!(!pending.presented(pin_id, true, true));
    }

    #[test]
    fn mapped_removal_ack_waits_for_surface_sync_callback() {
        let config = Config::default();
        let output = output("one", 0.0, 300.0);
        let source = image(2, 1, [1, 2, 3, 255]);
        let pin_id = pin(
            &config,
            &output,
            Point::new(10.0, 10.0),
            Size::new(200.0, 100.0),
            &source,
        )
        .id();
        let mut deferred = VecDeque::from([PinSurfaceEvent::Removed { pin_id }]);

        assert_eq!(deferred.len(), 1);
        let barrier = next_surface_acknowledgement_barrier(&mut deferred).unwrap();
        assert!(deferred.is_empty());

        assert!(matches!(
            barrier.acknowledged(),
            PinSurfaceEvent::Removed { pin_id: acknowledged } if acknowledged == pin_id
        ));
    }

    #[test]
    fn pending_add_cancellation_stays_correlated_through_surface_sync_callback() {
        let config = Config::default();
        let output = output("one", 0.0, 300.0);
        let source = image(2, 1, [1, 2, 3, 255]);
        let pin_id = pin(
            &config,
            &output,
            Point::new(10.0, 10.0),
            Size::new(200.0, 100.0),
            &source,
        )
        .id();
        let reason = "the new pin was removed before first presentation";
        let mut deferred = VecDeque::from([PinSurfaceEvent::CommandFailed {
            pin_id: Some(pin_id),
            operation: "add",
            reason: reason.to_owned(),
        }]);

        let barrier = next_surface_acknowledgement_barrier(&mut deferred).unwrap();
        assert!(deferred.is_empty());
        assert!(matches!(
            barrier.acknowledged(),
            PinSurfaceEvent::CommandFailed {
                pin_id: Some(acknowledged),
                operation: "add",
                reason: acknowledged_reason,
            } if acknowledged == pin_id && acknowledged_reason == reason
        ));
    }

    #[test]
    fn context_menu_stays_open_across_pointer_gaps_and_still_handles_clicks() {
        let config = Config::default();
        let output = output("one", 0., 400.);
        let source = image(2, 1, [20, 40, 60, 255]);
        let pin = pin(
            &config,
            &output,
            Point::new(20., 20.),
            Size::new(200., 100.),
            &source,
        );
        let pin_id = pin.id();
        let mut model = PinModel::new(&config).unwrap();
        model.add(pin, source).unwrap();
        model.press(pin_id, 10., 10., BTN_RIGHT).unwrap();
        let menu = model.payload(pin_id).unwrap().context_menu.unwrap();
        model.leave(pin_id).unwrap();
        assert!(model.payload(pin_id).unwrap().context_menu.is_some());
        // Enter the separate menu surface, leave it again, then return to Copy.
        let x = menu.left + 10.;
        let y = menu.top + 14.0;
        model.enter(pin_id, x, y).unwrap();
        model.leave(pin_id).unwrap();
        assert_eq!(
            model
                .payload(pin_id)
                .unwrap()
                .context_menu
                .unwrap()
                .hovered_control,
            None
        );
        model.enter(pin_id, x, y).unwrap();
        model.press(pin_id, x, y, BTN_LEFT).unwrap();
        let effects = model
            .release(pin_id, x, y, BTN_LEFT, std::slice::from_ref(&output))
            .unwrap();
        assert!(
            effects
                .iter()
                .any(|effect| matches!(effect, ModelEffect::CopyRequested { .. }))
        );
        assert!(model.payload(pin_id).unwrap().context_menu.is_none());
        model.press(pin_id, 10., 10., BTN_RIGHT).unwrap();
        model.press(pin_id, -1., -1., BTN_LEFT).unwrap();
        assert!(model.payload(pin_id).unwrap().context_menu.is_none());
    }

    #[test]
    fn context_menu_actions_share_source_and_close_releases_all_accounting() {
        let config = Config::default();
        let output = output("one", 0.0, 400.0);
        let source = image(2, 1, [20, 40, 60, 255]);
        let pin = pin(
            &config,
            &output,
            Point::new(20.0, 20.0),
            Size::new(200.0, 100.0),
            &source,
        );
        let pin_id = pin.id();
        let source_bytes = u64::try_from(source.as_rgba().len()).unwrap();
        let mut model = PinModel::new(&config).unwrap();
        model.add(pin, Arc::clone(&source)).unwrap();
        assert!(model.enter(pin_id, 190.0, 10.0).unwrap().is_empty());
        assert!(model.payload(pin_id).unwrap().context_menu.is_none());

        for expected in [HoverControl::Copy, HoverControl::Save] {
            let effects = activate_context_menu_item(&mut model, pin_id, expected, &output);
            let shared = effects.iter().find_map(|effect| match (effect, expected) {
                (ModelEffect::CopyRequested { source, .. }, HoverControl::Copy)
                | (ModelEffect::SaveRequested { source, .. }, HoverControl::Save) => Some(source),
                _ => None,
            });
            assert!(shared.is_some_and(|shared| Arc::ptr_eq(shared, &source)));
            assert!(model.payload(pin_id).unwrap().context_menu.is_none());
        }
        assert_eq!(model.store.source_memory_bytes(), source_bytes);

        let effects = activate_context_menu_item(&mut model, pin_id, HoverControl::Close, &output);
        assert!(
            effects
                .iter()
                .any(|effect| matches!(effect, ModelEffect::CloseRequested(id) if *id == pin_id))
        );
        assert!(model.store.is_empty());
        assert_eq!(model.store.source_memory_bytes(), 0);
        assert!(!model.payloads.contains_key(&pin_id));
        assert_eq!(Arc::strong_count(&source), 1);
    }

    #[test]
    fn pin_reset_menu_actions_restore_default_opacity_and_size() {
        let config = Config::default();
        let output = output("one", 0.0, 500.0);
        let source = image(2, 1, [20, 40, 60, 255]);
        let pin = pin(
            &config,
            &output,
            Point::new(100.0, 100.0),
            Size::new(100.0, 80.0),
            &source,
        );
        let pin_id = pin.id();
        let mut model = PinModel::new(&config).unwrap();
        model.add(pin, source).unwrap();
        model.store.set_opacity(pin_id, 0.4).unwrap();
        model
            .store
            .zoom_across_outputs(
                pin_id,
                Point::new(150.0, 140.0),
                3.0,
                std::slice::from_ref(&output),
            )
            .unwrap();
        let center = model.store.get(pin_id).unwrap().center().unwrap();

        activate_context_menu_item(&mut model, pin_id, HoverControl::ResetOpacity, &output);
        assert_close(model.store.get(pin_id).unwrap().opacity(), 1.0);
        activate_context_menu_item(&mut model, pin_id, HoverControl::ResetSize, &output);
        let reset = model.store.get(pin_id).unwrap();
        assert_close(reset.scale(), 1.0);
        assert_eq!(reset.center().unwrap(), center);
    }

    #[test]
    fn zero_shortcuts_target_the_matching_reset_actions() {
        for key in [0x0030, 0xffb0] {
            assert_eq!(
                reset_control_for_key(Keysym::new(key), false),
                Some(HoverControl::ResetOpacity)
            );
            assert_eq!(
                reset_control_for_key(Keysym::new(key), true),
                Some(HoverControl::ResetSize)
            );
        }
        assert_eq!(reset_control_for_key(Keysym::new(0x0031), false), None);
    }

    #[test]
    fn unchanged_wheel_and_reset_actions_do_not_request_image_repaints() {
        let mut config = Config::default();
        config.pin.maximum_scale = 1.0;
        let output = output("one", 0.0, 500.0);
        let source = image(1, 1, [10, 20, 30, 255]);
        let pin = pin(
            &config,
            &output,
            Point::new(50.25, 50.75),
            Size::new(100.5, 80.5),
            &source,
        );
        let original = pin.clone();
        let id = pin.id();
        let mut model = PinModel::new(&config).unwrap();
        model.add(pin, source).unwrap();
        let outputs = std::slice::from_ref(&output);
        assert!(
            model
                .wheel(id, 20.5, 30.25, 1.0, true, outputs)
                .unwrap()
                .is_empty()
        );
        assert!(
            model
                .wheel(id, 20.5, 30.25, 1.0, false, outputs)
                .unwrap()
                .is_empty()
        );
        for control in [HoverControl::ResetSize, HoverControl::ResetOpacity] {
            assert!(
                model
                    .activate_control(id, control, outputs)
                    .unwrap()
                    .is_empty()
            );
        }
        assert_eq!(model.store.get(id).unwrap(), &original);
    }

    #[test]
    fn restore_lock_stays_inside_the_largest_visible_monitor_slice() {
        let left = output("left", -400., 400.);
        let right = output("right", 0., 400.);
        let pin = pin(
            &Config::default(),
            &left,
            Point::new(-140., -20.),
            Size::new(200., 100.),
            &image(2, 1, [20, 40, 60, 255]),
        );
        let handle = Handle::for_pin(&pin, [&left, &right].into_iter(), restore::EDGE)
            .unwrap()
            .unwrap();
        assert_eq!((handle.left, handle.top, handle.edge), (120, 20, 20));
        let handle = Handle::for_pin(&pin, std::iter::once(&right), 30)
            .unwrap()
            .unwrap();
        assert_eq!((handle.left, handle.top, handle.edge), (170, 20, 30));
    }

    #[test]
    fn clickthrough_lock_restores_only_its_own_pin_and_global_restore_is_idempotent() {
        let config = Config::default();
        let output = output("one", 0.0, 400.0);
        let source = image(2, 1, [20, 40, 60, 255]);
        let first = pin(
            &config,
            &output,
            Point::new(20.0, 20.0),
            Size::new(200.0, 100.0),
            &source,
        );
        let second = pin(
            &config,
            &output,
            Point::new(40.0, 40.0),
            Size::new(200.0, 100.0),
            &source,
        );
        let first_id = first.id();
        let second_id = second.id();
        let mut model = PinModel::new(&config).unwrap();
        model.add(first, Arc::clone(&source)).unwrap();
        model.add(second, Arc::clone(&source)).unwrap();

        let effects =
            activate_context_menu_item(&mut model, first_id, HoverControl::ClickThrough, &output);
        assert!(model.payload(first_id).unwrap().clickthrough);
        assert!(!model.payload(second_id).unwrap().clickthrough);
        assert!(
            effects
                .iter()
                .any(|effect| matches!(effect, ModelEffect::Redraw(id) if *id == first_id))
        );
        let handle = Handle::for_pin(
            model.store.get(first_id).unwrap(),
            std::iter::once(&output),
            restore::EDGE,
        )
        .unwrap()
        .unwrap();
        assert_eq!((handle.left, handle.top, handle.edge), (180, 0, 20));
        activate_context_menu_item(&mut model, second_id, HoverControl::ClickThrough, &output);
        let effects = model
            .pointer_event(
                first_id,
                ModelPointerEvent::Press {
                    x: 190.,
                    y: 10.,
                    button: BTN_LEFT,
                },
                std::slice::from_ref(&output),
            )
            .unwrap();
        assert!(matches!(effects.as_slice(),[ModelEffect::Redraw(id)] if *id == first_id));
        assert!(!model.payload(first_id).unwrap().clickthrough);
        assert!(model.payload(second_id).unwrap().clickthrough);
        assert!(model.drag.is_none());

        let (restored, effects) = model.restore_interaction();
        assert_eq!(restored, 1);
        assert!(!model.payload(first_id).unwrap().clickthrough);
        assert_eq!(effects.len(), 1);
        assert!(matches!(
            effects[0],
            ModelEffect::Redraw(id) if id == second_id
        ));
        let (restored, effects) = model.restore_interaction();
        assert_eq!(restored, 0);
        assert!(effects.is_empty());
    }

    #[test]
    fn queued_control_effect_retains_source_memory_after_pin_removal() {
        let config = Config::default();
        let output = output("one", 0.0, 400.0);
        let source = image(2, 1, [20, 40, 60, 255]);
        let pin = pin(
            &config,
            &output,
            Point::new(20.0, 20.0),
            Size::new(200.0, 100.0),
            &source,
        );
        let pin_id = pin.id();
        let bytes = u64::try_from(source.allocation_bytes()).unwrap();
        let budget = ImageMemoryBudget::new(bytes);
        let reservation = budget.try_reserve(bytes).unwrap();
        let mut model = PinModel::new(&config).unwrap();
        model
            .add_budgeted(pin, Arc::clone(&source), reservation)
            .unwrap();

        let effects = activate_context_menu_item(&mut model, pin_id, HoverControl::Copy, &output);
        model.remove(pin_id).unwrap();
        assert_eq!(budget.in_use(), bytes);
        assert!(effects.iter().any(|effect| match effect {
            ModelEffect::CopyRequested {
                source: retained,
                source_memory,
                ..
            } => {
                Arc::ptr_eq(retained, &source)
                    && budget.owns(source_memory)
                    && source_memory.bytes() == bytes
            }
            _ => false,
        }));

        drop(effects);
        assert_eq!(budget.in_use(), 0);
    }

    #[test]
    fn model_enforces_count_and_aggregate_source_memory_before_retaining_payloads() {
        let output = output("one", 0.0, 1_000.0);
        let mut count_config = Config::default();
        count_config.pin.maximum_count = 1;
        let first = image(1, 1, [1, 2, 3, 255]);
        let second = image(1, 1, [4, 5, 6, 255]);
        let first_pin = pin(
            &count_config,
            &output,
            Point::new(0.0, 0.0),
            Size::new(1.0, 1.0),
            &first,
        );
        let second_pin = pin(
            &count_config,
            &output,
            Point::new(2.0, 0.0),
            Size::new(1.0, 1.0),
            &second,
        );
        let mut count_model = PinModel::new(&count_config).unwrap();
        count_model.add(first_pin, first).unwrap();
        assert!(matches!(
            count_model.add(second_pin, Arc::clone(&second)),
            Err(CoreError::ResourceLimit {
                resource: "active_pins",
                ..
            })
        ));
        assert_eq!(count_model.payloads.len(), 1);
        assert_eq!(Arc::strong_count(&second), 1);

        let mut memory_config = Config::default();
        memory_config.limits.maximum_image_memory_mib = 1;
        let full = image(512, 512, [10, 20, 30, 255]);
        let extra = image(1, 1, [40, 50, 60, 255]);
        let full_pin = pin(
            &memory_config,
            &output,
            Point::new(0.0, 0.0),
            Size::new(512.0, 512.0),
            &full,
        );
        let extra_pin = pin(
            &memory_config,
            &output,
            Point::new(0.0, 0.0),
            Size::new(1.0, 1.0),
            &extra,
        );
        let mut memory_model = PinModel::new(&memory_config).unwrap();
        memory_model.add(full_pin, full).unwrap();
        assert!(matches!(
            memory_model.add(extra_pin, Arc::clone(&extra)),
            Err(CoreError::ResourceLimit {
                resource: "pin_source_memory_bytes",
                ..
            })
        ));
        assert_eq!(memory_model.store.source_memory_bytes(), 1_048_576);
        assert_eq!(memory_model.payloads.len(), 1);
        assert_eq!(Arc::strong_count(&extra), 1);
    }

    #[test]
    #[ignore = "manual release-mode paint latency benchmark"]
    fn benchmark_pin_paint() {
        let stop = AtomicBool::new(false);
        let pending = AtomicUsize::new(0);
        let cancellation = PaintCancellation::new(&stop, &pending);
        for (width, height) in [(800, 600), (1920, 1080)] {
            let mut source = Image::transparent(width, height).unwrap();
            for (value, byte) in (0..=250).cycle().zip(source.as_rgba_mut()) {
                *byte = value;
            }
            for (w, h, opacity) in [
                (width, height, 1.0),
                (width, height, 0.65),
                (width / 2, height / 2, 1.0),
                (width * 3 / 2, height * 3 / 2, 0.8),
            ] {
                let mut target = vec![0; (w * h * 4) as usize];
                let mut times = Vec::new();
                for _ in 0..31 {
                    let start = Instant::now();
                    let outcome =
                        paint_pin(&mut target, w, h, &source, opacity, None, 1, &cancellation)
                            .unwrap();
                    times.push(start.elapsed());
                    assert_eq!(outcome, PaintOutcome::Completed);
                    std::hint::black_box(&target);
                }
                times.sort_unstable();
                eprintln!(
                    "{width}x{height} -> {w}x{h} opacity {opacity}: median {:?}",
                    times[15]
                );
            }
        }
    }

    #[test]
    fn unscaled_tiles_match_sampler_for_all_alpha_and_channel_values() {
        let mut pixels = Vec::new();
        for alpha in 0..=255u8 {
            for value in 0..=255u8 {
                pixels.extend([value, 255 - value, value.rotate_left(3), alpha]);
            }
        }
        let stop = AtomicBool::new(false);
        let pending = AtomicUsize::new(0);
        let cancellation = PaintCancellation::new(&stop, &pending);
        let mut output = vec![0; pixels.len()];
        for opacity in [0.0, 0.5, 0.65, 1.0] {
            let sampler = PinSampler {
                pixels: &pixels,
                source_width: 256,
                view: ReferenceView::new(256, 256),
                height: 256,
                opacity,
            };
            assert_eq!(
                paint_unscaled(&mut output, &pixels, opacity, &cancellation),
                PaintOutcome::Completed
            );
            for (index, actual) in output.chunks_exact(4).enumerate() {
                let x = sampler.view.sample_column(
                    f64::from(u8::try_from(index % 256).unwrap()),
                    256,
                    sample_weight,
                );
                let y = sampler.view.sample_row(
                    f64::from(u8::try_from(index / 256).unwrap()),
                    256,
                    sample_weight,
                );
                assert_eq!(
                    actual,
                    sampler.sample(x, y),
                    "pixel {index}, opacity {opacity}"
                );
            }
        }
        let cancel = PaintCancellation::cancelling_after(&stop, &pending, 1);
        assert_eq!(
            paint_unscaled(&mut output, &pixels, 1.0, &cancel),
            PaintOutcome::Cancelled
        );
    }

    #[test]
    fn rendering_is_immutable_scaled_premultiplied_and_hidpi_aware() {
        let source = Image::from_rgba(2, 1, vec![200, 100, 50, 255, 20, 80, 160, 128]).unwrap();
        let unchanged = source.as_rgba().to_vec();
        let mut target = vec![0_u8; 10 * 6 * 4];
        let stop = AtomicBool::new(false);
        let pending_draw_invalidations = AtomicUsize::new(0);
        let cancellation = PaintCancellation::new(&stop, &pending_draw_invalidations);
        assert_eq!(
            paint_pin(&mut target, 10, 6, &source, 0.5, None, 1, &cancellation,).unwrap(),
            PaintOutcome::Completed
        );

        let first = argb_bytes(100, 50, 25, 128);
        let second = argb_bytes(5, 20, 40, 64);
        let pixel = |x: usize, y: usize| &target[(y * 10 + x) * 4..(y * 10 + x + 1) * 4];
        assert_eq!(pixel(2, 3), first);
        assert_eq!(pixel(7, 3), second);
        let border_alpha = 128;
        assert_eq!(
            pixel(0, 3),
            argb_bytes(
                premultiply(PIN_BORDER_RGB[0], border_alpha),
                premultiply(PIN_BORDER_RGB[1], border_alpha),
                premultiply(PIN_BORDER_RGB[2], border_alpha),
                border_alpha,
            )
        );
        assert_eq!(source.as_rgba(), unchanged);

        let solid = Image::from_rgba(1, 1, vec![255, 0, 0, 255]).unwrap();
        let mut hidpi = vec![0_u8; 280 * 56 * 4];
        assert_eq!(
            paint_pin(&mut hidpi, 280, 56, &solid, 1.0, None, 2, &cancellation,).unwrap(),
            PaintOutcome::Completed
        );
        let center = (28 * 280 + 140) * 4;
        assert_eq!(&hidpi[center..center + 4], &argb_bytes(255, 0, 0, 255));
        let former_toolbar_area = (20 * 280 + 270) * 4;
        assert_eq!(
            &hidpi[former_toolbar_area..former_toolbar_area + 4],
            &argb_bytes(255, 0, 0, 255)
        );
        assert_eq!(solid.as_rgba(), &[255, 0, 0, 255]);

        let menu = PinContextMenu::at(10.0, 5.0, 24.0, 24.0).unwrap();
        assert_eq!(
            menu.control_at(11.0, 5.0 + 363.0),
            Some(HoverControl::Close)
        );
    }

    #[test]
    fn pin_resampling_antialiases_in_premultiplied_space() {
        let source = Image::from_rgba(2, 1, vec![255, 0, 0, 255, 0, 0, 0, 0]).unwrap();

        assert_eq!(
            sample_bilinear_premultiplied(&source, 0.25, 0.0, 1.0),
            argb_bytes(191, 0, 0, 191)
        );
        assert_eq!(
            sample_bilinear_premultiplied(&source, 0.75, 0.0, 1.0),
            argb_bytes(64, 0, 0, 64)
        );
        assert_eq!(
            sample_bilinear_premultiplied(&source, 0.25, 0.0, 0.5),
            argb_bytes(96, 0, 0, 96)
        );
    }

    #[test]
    fn optimized_sampling_matches_scalar_alpha_reference_at_fractional_coordinates() {
        let mut pixels = Vec::new();
        for y in 0_u16..13 {
            for x in 0_u16..17 {
                pixels.extend([
                    u8::try_from((x * 37 + y * 19) % 256).unwrap(),
                    u8::try_from((x * 13 + y * 43) % 256).unwrap(),
                    u8::try_from((x * 71 + y * 7) % 256).unwrap(),
                    u8::try_from(((x + 3 * y) % 6) * 51).unwrap(),
                ]);
            }
        }
        let source = Image::from_rgba(17, 13, pixels).unwrap();
        for opacity in [0.1_f32, 0.5, 0.67, 1.0] {
            let sampler = PinSampler {
                pixels: source.as_rgba(),
                source_width: source.width() as usize,
                view: ReferenceView::new(source.width(), source.height()),
                height: 13,
                opacity,
            };
            for x in [0.0, 0.25, 1.75, 8.4, 15.9, 16.0] {
                for y in [0.0, 0.5, 3.8, 7.25, 11.9, 12.0] {
                    let actual = sampler.sample(
                        sampler.view.sample_column(x, 17, sample_weight),
                        sampler.view.sample_row(y, 17, sample_weight),
                    );
                    let expected = sample_bilinear_premultiplied(&source, x, y, f64::from(opacity));
                    assert!(
                        actual
                            .into_iter()
                            .zip(expected)
                            .all(|(a, b)| a.abs_diff(b) <= 1),
                        "({x}, {y}), opacity {opacity}: {actual:?} != {expected:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn parallel_row_bands_match_serial_rendering_for_uneven_fractional_crops() {
        let source = Image::from_rgba(
            17,
            13,
            (0..17 * 13 * 4)
                .map(|i| u8::try_from((i * 37) % 256).unwrap())
                .collect(),
        )
        .unwrap();
        let unchanged = source.as_rgba().to_vec();
        let (width, height) = (1027_u32, 1025_u32);
        let geometry = PinSliceGeometry {
            surface: input_geometry(width, height, 1),
            pin_offset_x: 7.25,
            pin_offset_y: 5.3,
            slice_width: 1683.5,
            slice_height: 1289.3,
            presentation_width: 1700.0,
            presentation_height: 1300.0,
        };
        let width_usize = usize::try_from(width).unwrap();
        let height_usize = usize::try_from(height).unwrap();
        let view = ReferenceView::new(17, 13);
        let horizontal = (0..width_usize)
            .map(|x| {
                view.sample_column(
                    source_sample_coordinate(
                        x,
                        width_usize,
                        geometry.pin_offset_x,
                        geometry.slice_width,
                        geometry.presentation_width,
                        17,
                    ),
                    17,
                    sample_weight,
                )
            })
            .collect::<Vec<_>>();
        let sampler = PinSampler {
            pixels: source.as_rgba(),
            source_width: source.width() as usize,
            view: ReferenceView::new(source.width(), source.height()),
            height: 13,
            opacity: 0.71,
        };
        let stop = AtomicBool::new(false);
        let invalidations = AtomicUsize::new(0);
        let cancellation = PaintCancellation::new(&stop, &invalidations);
        let mut serial = vec![0; width_usize * height_usize * 4];
        let mut parallel = vec![0; serial.len()];
        assert_eq!(
            paint_image_rows(
                &mut serial,
                0,
                height_usize,
                &horizontal,
                &sampler,
                geometry,
                &cancellation
            ),
            PaintOutcome::Completed
        );
        assert_eq!(
            paint_pin_slice(
                &mut parallel,
                width,
                height,
                &source,
                0.71,
                None,
                geometry,
                &cancellation
            )
            .unwrap(),
            PaintOutcome::Completed
        );
        assert_eq!(parallel, serial);
        assert_eq!(source.as_rgba(), unchanged);
    }

    #[test]
    fn large_parallel_render_cancels_before_publishing_all_rows() {
        let source = Image::from_rgba(1, 1, vec![10, 20, 30, 255]).unwrap();
        let mut target = vec![0xaa; 1027 * 1025 * 4];
        let stop = AtomicBool::new(false);
        let invalidations = AtomicUsize::new(0);
        let cancellation = PaintCancellation::cancelling_after(&stop, &invalidations, 8);
        assert_eq!(
            paint_pin(
                &mut target,
                1027,
                1025,
                &source,
                1.0,
                None,
                1,
                &cancellation
            )
            .unwrap(),
            PaintOutcome::Cancelled
        );
        assert!(target.iter().any(|&byte| byte != 0xaa));
        assert!(target.contains(&0xaa));
        assert_eq!(source.as_rgba(), &[10, 20, 30, 255]);
    }

    #[test]
    fn rendering_cancels_deterministically_at_a_row_boundary() {
        let source = Image::from_rgba(1, 1, vec![10, 20, 30, 255]).unwrap();
        let unchanged = source.as_rgba().to_vec();
        let mut target = vec![0xaa; 8 * 4 * 4];
        let stop = AtomicBool::new(false);
        let pending_draw_invalidations = AtomicUsize::new(0);
        // Allow the initial checkpoint and the first row checkpoint, then
        // cancel before the second row is touched.
        let cancellation =
            PaintCancellation::cancelling_after(&stop, &pending_draw_invalidations, 2);

        let outcome = paint_pin(&mut target, 8, 4, &source, 1.0, None, 1, &cancellation).unwrap();

        assert_eq!(outcome, PaintOutcome::Cancelled);
        assert!(
            target[..8 * 4]
                .chunks_exact(4)
                .all(|pixel| pixel == argb_bytes(10, 20, 30, 255))
        );
        assert!(target[8 * 4..].iter().all(|byte| *byte == 0xaa));
        assert_eq!(source.as_rgba(), unchanged);
    }

    #[test]
    fn paint_cancellation_observes_shutdown_and_queued_visibility_changes() {
        let stop = AtomicBool::new(true);
        let pending_draw_invalidations = AtomicUsize::new(0);
        assert!(PaintCancellation::new(&stop, &pending_draw_invalidations).is_cancelled());

        stop.store(false, Ordering::Release);
        pending_draw_invalidations.store(1, Ordering::Release);
        assert!(PaintCancellation::new(&stop, &pending_draw_invalidations).is_cancelled());
    }

    #[test]
    fn conservative_export_rounding_is_not_mistaken_for_source_stretching() {
        let config = Config::default();
        let output = output("one", 0.0, 500.0);
        let rounded = image(101, 51, [1, 2, 3, 255]);
        let rounded_pin = pin(
            &config,
            &output,
            Point::new(0.0, 0.0),
            Size::new(100.3, 50.3),
            &rounded,
        );
        let mut model = PinModel::new(&config).unwrap();
        model.add(rounded_pin, rounded).unwrap();

        let stretched = image(200, 50, [1, 2, 3, 255]);
        let stretched_pin = pin(
            &config,
            &output,
            Point::new(0.0, 0.0),
            Size::new(100.0, 100.0),
            &stretched,
        );
        assert!(matches!(
            model.add(stretched_pin, stretched),
            Err(CoreError::InvalidGeometry(_))
        ));
    }

    #[test]
    fn drag_release_migrates_as_one_pin_and_zoom_keeps_source_point_anchored() {
        let config = Config::default();
        let left = output("left", 0.0, 200.0);
        let right = output("right", 200.0, 200.0);
        let outputs = [left.clone(), right.clone()];
        let source = image(1, 1, [1, 2, 3, 255]);
        let pin = pin(
            &config,
            &left,
            Point::new(50.0, 50.0),
            Size::new(100.0, 100.0),
            &source,
        );
        let pin_id = pin.id();
        let mut model = PinModel::new(&config).unwrap();
        model.add(pin, source).unwrap();

        model.press(pin_id, 50.0, 50.0, BTN_LEFT).unwrap();
        model.motion(pin_id, 180.0, 50.0, &outputs).unwrap();
        let effects = model
            .release(pin_id, 50.0, 50.0, BTN_LEFT, &outputs)
            .unwrap();
        assert!(matches!(&effects[..], [ModelEffect::Reposition(id)] if *id == pin_id));
        assert_eq!(model.store.get(pin_id).unwrap().output_id(), "right");

        let before = model.store.get(pin_id).unwrap().clone();
        let pointer = Point::<GlobalLogical>::new(
            before.global_origin().x + 50.0,
            before.global_origin().y + 50.0,
        );
        model
            .wheel(pin_id, 50.0, 50.0, 1.0, true, &outputs)
            .unwrap();
        let after = model.store.get(pin_id).unwrap();
        assert_close(after.scale(), config.pin.wheel_factor);
        assert_close((pointer.x - after.global_origin().x) / after.scale(), 50.0);
        assert_close((pointer.y - after.global_origin().y) / after.scale(), 50.0);
    }

    #[test]
    fn dragging_across_a_seam_keeps_global_position_when_released() {
        let config = Config::default();
        let left = output("left", 0.0, 200.0);
        let right = output("right", 200.0, 200.0);
        let outputs = [left.clone(), right];
        let source = image(1, 1, [1, 2, 3, 255]);
        let pin = pin(
            &config,
            &left,
            Point::new(50.0, 50.0),
            Size::new(100.0, 100.0),
            &source,
        );
        let pin_id = pin.id();
        let mut model = PinModel::new(&config).unwrap();
        model.add(pin, source).unwrap();
        model.press(pin_id, 50.0, 50.0, BTN_LEFT).unwrap();
        model.motion(pin_id, 190.0, 50.0, &outputs).unwrap();
        assert_eq!(
            model.store.get(pin_id).unwrap().global_origin(),
            Point::new(190.0, 50.0)
        );
        model
            .release(pin_id, 50.0, 50.0, BTN_LEFT, &outputs)
            .unwrap();
        assert_eq!(
            model.store.get(pin_id).unwrap().global_origin(),
            Point::new(190.0, 50.0)
        );
        assert_eq!(model.store.get(pin_id).unwrap().output_id(), "right");
    }

    #[test]
    fn zoom_across_a_seam_keeps_the_pointer_over_the_same_image_point() {
        let config = Config::default();
        let left = output("left", 0.0, 200.0);
        let right = output("right", 200.0, 200.0);
        let outputs = [left.clone(), right];
        let source = image(1, 1, [1, 2, 3, 255]);
        let pin = Pin::new_across_outputs(
            &left,
            &outputs,
            Point::new(190.0, 50.0),
            Size::new(100.0, 100.0),
            4,
            PinConstraints::from_config(&config).unwrap(),
        )
        .unwrap();
        let pin_id = pin.id();
        let mut model = PinModel::new(&config).unwrap();
        model.add(pin, source).unwrap();
        let pointer = Point::<GlobalLogical>::new(240.0, 100.0);
        model
            .wheel(pin_id, 50.0, 50.0, 1.0, true, &outputs)
            .unwrap();
        let after = model.store.get(pin_id).unwrap();
        assert_close((pointer.x - after.global_origin().x) / after.scale(), 50.0);
        assert_close((pointer.y - after.global_origin().y) / after.scale(), 50.0);
    }

    #[test]
    fn losing_the_original_output_preserves_the_visible_part_of_a_spanning_pin() {
        let config = Config::default();
        let left = output("left", 0.0, 200.0);
        let right = output("right", 200.0, 200.0);
        let source = image(1, 1, [1, 2, 3, 255]);
        let pin = Pin::new_across_outputs(
            &left,
            &[left.clone(), right.clone()],
            Point::new(190.0, 50.0),
            Size::new(100.0, 100.0),
            4,
            PinConstraints::from_config(&config).unwrap(),
        )
        .unwrap();
        let pin_id = pin.id();
        let mut model = PinModel::new(&config).unwrap();
        model.add(pin, source).unwrap();
        let effects = model.reconcile_outputs(&[right]).unwrap();
        assert!(
            !effects
                .iter()
                .any(|effect| matches!(effect, ModelEffect::Unavailable(_)))
        );
        let pin = model.store.get(pin_id).unwrap();
        assert_eq!(pin.output_id(), "right");
        assert_eq!(pin.global_origin(), Point::new(190.0, 50.0));
    }

    #[test]
    fn wheel_changes_opacity_and_control_wheel_changes_size() {
        let config = Config::default();
        let output = output("one", 0.0, 500.0);
        let source = image(1, 1, [10, 20, 30, 255]);
        let pin = pin(
            &config,
            &output,
            Point::new(50.0, 50.0),
            Size::new(100.0, 100.0),
            &source,
        );
        let pin_id = pin.id();
        let mut model = PinModel::new(&config).unwrap();
        model.add(pin, source).unwrap();
        let outputs = std::slice::from_ref(&output);

        let initial_scale = model.store.get(pin_id).unwrap().scale();
        let initial_opacity = model.store.get(pin_id).unwrap().opacity();
        model
            .wheel(pin_id, 50.0, 50.0, -1.0, false, outputs)
            .unwrap();
        assert_close(model.store.get(pin_id).unwrap().scale(), initial_scale);
        assert_close(
            model.store.get(pin_id).unwrap().opacity(),
            (initial_opacity - 0.1).max(0.0),
        );

        let opacity = model.store.get(pin_id).unwrap().opacity();
        model.wheel(pin_id, 50.0, 50.0, 1.0, true, outputs).unwrap();
        assert_close(model.store.get(pin_id).unwrap().opacity(), opacity);
        assert_close(
            model.store.get(pin_id).unwrap().scale(),
            initial_scale * config.pin.wheel_factor,
        );
    }

    #[test]
    fn one_global_pin_is_clipped_into_seam_aligned_output_slices() {
        let config = Config::default();
        let left = output("left", 0.0, 200.0);
        let right = output("right", 200.0, 200.0);
        let source = image(2, 1, [1, 2, 3, 255]);
        let pin = pin(
            &config,
            &left,
            Point::new(150.0, 50.0),
            Size::new(100.0, 50.0),
            &source,
        );
        let limits = PresentationLimits {
            maximum_dimension: 1_000,
            maximum_buffer_bytes: 1_000_000,
        };

        let left_slice = pin_slice_geometry_for(&pin, &left, 1, limits)
            .unwrap()
            .unwrap();
        let right_slice = pin_slice_geometry_for(&pin, &right, 1, limits)
            .unwrap()
            .unwrap();

        assert_eq!(left_slice.surface.logical_width, 50);
        assert_eq!(left_slice.surface.margin_left, 150);
        assert_close(left_slice.pin_offset_x, 0.0);
        assert_eq!(right_slice.surface.logical_width, 50);
        assert_eq!(right_slice.surface.margin_left, 0);
        assert_close(right_slice.pin_offset_x, 50.0);

        let left_backing = surface_geometry_for(&pin, &left, 1, limits).unwrap();
        let right_backing = surface_geometry_for(&pin, &right, 1, limits).unwrap();
        assert_eq!(left_backing.logical_width, 100);
        assert_eq!(right_backing.logical_width, 100);
    }

    #[test]
    fn enlarged_pin_cache_keeps_oversized_textures_output_bounded() {
        let output = OutputGeometry::new(
            "display",
            Rect::from_xywh(0.0, 0.0, 3840.0, 2160.0).unwrap(),
        )
        .unwrap();
        let slice = PinSliceGeometry {
            surface: input_geometry(3840, 2160, 1),
            pin_offset_x: 5000.0,
            pin_offset_y: 200.0,
            slice_width: 3840.0,
            slice_height: 2160.0,
            presentation_width: 24_000.0,
            presentation_height: 4000.0,
        };
        let (paint, complete) = pin_paint_geometry(slice, input_geometry(24_000, 4000, 1), &output);
        assert!(!complete);
        assert_eq!(
            (paint.surface.buffer_width, paint.surface.buffer_height),
            (3840, 2160)
        );
        assert_eq!(paint, slice);

        let smaller = PinSliceGeometry {
            surface: input_geometry(800, 1120, 1),
            pin_offset_x: 800.0,
            pin_offset_y: 0.0,
            slice_width: 800.0,
            slice_height: 1120.0,
            presentation_width: 1600.0,
            presentation_height: 1120.0,
        };
        let (paint, complete) = pin_paint_geometry(smaller, input_geometry(1600, 1120, 1), &output);
        assert!(complete);
        assert_eq!(
            (paint.surface.buffer_width, paint.surface.buffer_height),
            (1600, 1120)
        );
        assert_close(paint.pin_offset_x, 0.0);
    }

    #[test]
    #[allow(
        clippy::float_cmp,
        reason = "viewport coordinates are exact 24.8 fractions"
    )]
    fn viewport_crop_uses_coordinates_after_hidpi_buffer_scale() {
        let backing = input_geometry(100, 50, 3);
        let geometry = PinSliceGeometry {
            surface: input_geometry(51, 20, 3),
            pin_offset_x: 25.125,
            pin_offset_y: 0.25,
            slice_width: 50.5,
            slice_height: 20.25,
            presentation_width: 100.0,
            presentation_height: 50.0,
        };
        assert_eq!(
            pin_viewport_source(geometry, backing),
            [25.125, 0.25, 50.5, 20.25]
        );
    }

    #[test]
    #[allow(
        clippy::float_cmp,
        reason = "viewport coordinates are exact 24.8 fractions"
    )]
    fn viewport_crop_preserves_tiny_edge_slivers_inside_the_buffer() {
        let backing = input_geometry(1000, 100, 2);
        let geometry = PinSliceGeometry {
            surface: input_geometry(1, 1, 2),
            pin_offset_x: 999.9999,
            pin_offset_y: 0.0,
            slice_width: 0.0001,
            slice_height: 0.0001,
            presentation_width: 1000.0,
            presentation_height: 100.0,
        };
        assert_eq!(
            pin_viewport_source(geometry, backing),
            [999.996_093_75, 0.0, 0.003_906_25, 0.003_906_25]
        );
    }

    #[test]
    #[allow(
        clippy::float_cmp,
        reason = "viewport coordinates are exact 24.8 fractions"
    )]
    fn viewport_crop_keeps_fractional_pin_halves_contiguous() {
        let backing = input_geometry(129, 50, 1);
        let left = PinSliceGeometry {
            surface: input_geometry(64, 50, 1),
            pin_offset_x: 0.0,
            pin_offset_y: 0.0,
            slice_width: 64.25,
            slice_height: 50.0,
            presentation_width: 128.5,
            presentation_height: 50.0,
        };
        let right = PinSliceGeometry {
            pin_offset_x: 64.25,
            ..left
        };
        assert_eq!(pin_viewport_source(left, backing), [0.0, 0.0, 64.5, 50.0]);
        assert_eq!(pin_viewport_source(right, backing), [64.5, 0.0, 64.5, 50.0]);
    }

    #[test]
    fn spanning_pin_budget_counts_both_buffers_on_each_output() {
        let config = Config::default();
        let left = output("left", 0.0, 200.0);
        let right = output("right", 200.0, 200.0);
        let source = image(2, 1, [1, 2, 3, 255]);
        let pin = pin(
            &config,
            &left,
            Point::new(150.0, 50.0),
            Size::new(100.0, 50.0),
            &source,
        );
        let outputs = [(&left, 1), (&right, 2)];
        let limits = PresentationLimits {
            maximum_dimension: 1_000,
            maximum_buffer_bytes: 200_072,
        };
        assert_eq!(
            add_pin_slices_to_budget(8, &pin, &outputs, limits).unwrap(),
            200_072
        );
        assert!(
            add_pin_slices_to_budget(
                8,
                &pin,
                &outputs,
                PresentationLimits {
                    maximum_buffer_bytes: 200_071,
                    ..limits
                }
            )
            .is_err()
        );
    }

    #[test]
    fn clipped_pin_slices_sample_distinct_halves_of_one_source() {
        let config = Config::default();
        let left = output("left", 0.0, 200.0);
        let right = output("right", 200.0, 200.0);
        let source =
            Arc::new(Image::from_rgba(2, 1, vec![255, 0, 0, 255, 0, 0, 255, 255]).unwrap());
        let pin = pin(
            &config,
            &left,
            Point::new(150.0, 50.0),
            Size::new(100.0, 50.0),
            &source,
        );
        let limits = PresentationLimits {
            maximum_dimension: 1_000,
            maximum_buffer_bytes: 1_000_000,
        };
        let stop = AtomicBool::new(false);
        let invalidations = AtomicUsize::new(0);
        let cancellation = PaintCancellation::new(&stop, &invalidations);

        for (output, sample_quarter, expected) in [
            (&left, 1, argb_bytes(255, 0, 0, 255)),
            (&right, 3, argb_bytes(0, 0, 255, 255)),
        ] {
            let slice = pin_slice_geometry_for(&pin, output, 1, limits)
                .unwrap()
                .unwrap();
            let mut target = vec![0; slice.surface.buffer_len().unwrap()];
            assert_eq!(
                paint_pin_slice(
                    &mut target,
                    slice.surface.buffer_width,
                    slice.surface.buffer_height,
                    &source,
                    1.0,
                    None,
                    slice,
                    &cancellation,
                )
                .unwrap(),
                PaintOutcome::Completed
            );
            let center = (usize::try_from(slice.surface.buffer_height / 2).unwrap()
                * usize::try_from(slice.surface.buffer_width).unwrap()
                + usize::try_from(slice.surface.buffer_width * sample_quarter / 4).unwrap())
                * 4;
            assert_eq!(&target[center..center + 4], &expected);
        }
    }

    #[test]
    fn clipped_pin_slices_do_not_draw_borders_at_monitor_seams() {
        let config = Config::default();
        let left = output("left", 0.0, 200.0);
        let right = output("right", 200.0, 200.0);
        let source = image(2, 1, [220, 30, 40, 255]);
        let pin = pin(
            &config,
            &left,
            Point::new(150.0, 50.0),
            Size::new(100.0, 50.0),
            &source,
        );
        let limits = PresentationLimits {
            maximum_dimension: 1_000,
            maximum_buffer_bytes: 1_000_000,
        };
        let stop = AtomicBool::new(false);
        let invalidations = AtomicUsize::new(0);
        let cancellation = PaintCancellation::new(&stop, &invalidations);
        for (output, seam_x, outer_x) in [(&left, 49, 0), (&right, 0, 49)] {
            let slice = pin_slice_geometry_for(&pin, output, 1, limits)
                .unwrap()
                .unwrap();
            let width = slice.surface.buffer_width;
            let mut target = vec![0; slice.surface.buffer_len().unwrap()];
            assert_eq!(
                paint_pin_slice(
                    &mut target,
                    width,
                    slice.surface.buffer_height,
                    &source,
                    1.0,
                    None,
                    slice,
                    &cancellation
                )
                .unwrap(),
                PaintOutcome::Completed
            );
            let pixel = |x| ((25 * width + x) * 4) as usize;
            assert_eq!(
                &target[pixel(seam_x)..pixel(seam_x) + 4],
                &argb_bytes(220, 30, 40, 255)
            );
            assert_eq!(
                &target[pixel(outer_x)..pixel(outer_x) + 4],
                &argb_bytes(112, 158, 230, 255)
            );
        }
    }

    #[test]
    fn transparent_pin_gap_remains_click_through_on_both_sides_of_a_seam() {
        let config = Config::default();
        let left = output("left", 0.0, 200.0);
        let right = output("right", 200.0, 200.0);
        let source = image_with_alpha(4, 2, &[255, 0, 0, 255, 255, 0, 0, 255]);
        let pin = pin(
            &config,
            &left,
            Point::new(150.0, 50.0),
            Size::new(100.0, 50.0),
            &source,
        );
        let limits = PresentationLimits {
            maximum_dimension: 1_000,
            maximum_buffer_bytes: 1_000_000,
        };
        let full =
            pin_input_rectangles(&source, input_geometry(100, 50, 1), None, false, false).unwrap();
        let hit = |rectangles: &[InputRect], x, y| {
            rectangles
                .iter()
                .any(|r| x >= r.x && x < r.right() && y >= r.y && y < r.bottom())
        };
        for (output, opaque_x, transparent_x) in [(&left, 10, 45), (&right, 40, 5)] {
            let geometry = pin_slice_geometry_for(&pin, output, 1, limits)
                .unwrap()
                .unwrap();
            let clipped = clip_input_rectangles_to_slice(&full, geometry).unwrap();
            assert!(hit(&clipped, opaque_x, 25));
            assert!(!hit(&clipped, transparent_x, 25));
        }
    }

    #[test]
    fn vertically_arranged_outputs_receive_contiguous_pin_slices() {
        let config = Config::default();
        let top = OutputGeometry::new(
            "top",
            Rect::from_xywh(-100.0, -200.0, 200.0, 200.0).unwrap(),
        )
        .unwrap();
        let bottom = OutputGeometry::new(
            "bottom",
            Rect::from_xywh(-100.0, 0.0, 200.0, 200.0).unwrap(),
        )
        .unwrap();
        let source = image(1, 1, [1, 2, 3, 255]);
        let pin = Pin::new_across_outputs(
            &top,
            &[top.clone(), bottom.clone()],
            Point::new(-50.0, -50.0),
            Size::new(100.0, 100.0),
            4,
            PinConstraints::from_config(&config).unwrap(),
        )
        .unwrap();
        let limits = PresentationLimits {
            maximum_dimension: 1_000,
            maximum_buffer_bytes: 1_000_000,
        };
        let top_slice = pin_slice_geometry_for(&pin, &top, 1, limits)
            .unwrap()
            .unwrap();
        let bottom_slice = pin_slice_geometry_for(&pin, &bottom, 2, limits)
            .unwrap()
            .unwrap();
        assert_eq!(top_slice.surface.logical_height, 50);
        assert_eq!(bottom_slice.surface.logical_height, 50);
        assert_eq!(bottom_slice.surface.buffer_height, 100);
        assert_close(bottom_slice.pin_offset_y, 50.0);
        assert_eq!(
            pin.source_memory_bytes(),
            u64::try_from(source.as_rgba().len()).unwrap()
        );
    }

    #[test]
    fn batched_drag_motion_uses_one_stable_surface_origin() {
        let config = Config::default();
        let output = output("one", 0.0, 500.0);
        let source = image(1, 1, [1, 2, 3, 255]);
        let pin = pin(
            &config,
            &output,
            Point::new(50.0, 50.0),
            Size::new(100.0, 100.0),
            &source,
        );
        let pin_id = pin.id();
        let mut model = PinModel::new(&config).unwrap();
        model.add(pin, source).unwrap();
        let frame_origin = model.store.get(pin_id).unwrap().global_origin();
        let outputs = std::slice::from_ref(&output);

        for event in [
            ModelPointerEvent::Press {
                x: 10.0,
                y: 50.0,
                button: BTN_LEFT,
            },
            ModelPointerEvent::Motion { x: 20.0, y: 50.0 },
            ModelPointerEvent::Motion { x: 30.0, y: 50.0 },
            ModelPointerEvent::Release {
                x: 30.0,
                y: 50.0,
                button: BTN_LEFT,
            },
        ] {
            model
                .pointer_frame_event(pin_id, event, frame_origin, outputs)
                .unwrap();
        }

        let origin = model.store.get(pin_id).unwrap().global_origin();
        assert_close(origin.x, 70.0);
        assert_close(origin.y, 50.0);
        assert!(model.drag.is_none());
    }

    #[test]
    fn frame_pacer_coalesces_redraws_until_frame_and_buffer_are_ready() {
        let mut pacer = FramePacer::default();
        let mut committed_buffers = 0;

        assert!(pacer.request_draw(true));
        pacer.draw_cancelled();
        assert!(pacer.needs_retry());
        assert!(pacer.request_draw(true));
        pacer.committed();
        committed_buffers += 1;
        for _ in 0..1_000 {
            assert!(!pacer.request_draw(true));
        }
        assert_eq!(committed_buffers, 1);

        pacer.frame_done();
        assert!(pacer.needs_retry());
        assert!(!pacer.request_draw(false));
        assert!(pacer.needs_retry());
        assert!(pacer.request_draw(true));
        pacer.committed();
        committed_buffers += 1;
        assert_eq!(committed_buffers, 2);
        assert!(!pacer.needs_retry());
    }

    #[test]
    fn hide_clears_interaction_without_coupling_independent_pins() {
        let config = Config::default();
        let output = output("one", 0.0, 500.0);
        let source_a = image(1, 1, [1, 2, 3, 255]);
        let source_b = image(1, 1, [4, 5, 6, 255]);
        let pin_a = pin(
            &config,
            &output,
            Point::new(10.0, 10.0),
            Size::new(100.0, 100.0),
            &source_a,
        );
        let pin_b = pin(
            &config,
            &output,
            Point::new(150.0, 10.0),
            Size::new(100.0, 100.0),
            &source_b,
        );
        let id_a = pin_a.id();
        let id_b = pin_b.id();
        let mut model = PinModel::new(&config).unwrap();
        model.add(pin_a, source_a).unwrap();
        model.add(pin_b, source_b).unwrap();

        model.enter(id_a, 50.0, 50.0).unwrap();
        model.press(id_a, 50.0, 50.0, BTN_LEFT).unwrap();
        model.set_hidden(true);
        assert!(model.drag.is_none());
        assert!(model.pressed_control.is_none());
        assert!(
            model
                .payloads
                .values()
                .all(|payload| payload.context_menu.is_none())
        );
        assert_eq!(model.store.len(), 2);

        model.set_hidden(false);
        model
            .activate_control(id_b, HoverControl::OpacityDown, &[output])
            .unwrap();
        assert_close(model.store.get(id_a).unwrap().opacity(), 1.0);
        assert_close(model.store.get(id_b).unwrap().opacity(), 0.9);
    }

    #[test]
    fn config_reload_is_transactional_and_never_evicts_existing_pins() {
        let config = Config::default();
        let output = output("one", 0.0, 500.0);
        let source_a = image(1, 1, [1, 2, 3, 255]);
        let source_b = image(1, 1, [4, 5, 6, 255]);
        let pin_a = pin(
            &config,
            &output,
            Point::new(10.0, 10.0),
            Size::new(50.0, 50.0),
            &source_a,
        );
        let pin_b = pin(
            &config,
            &output,
            Point::new(100.0, 10.0),
            Size::new(50.0, 50.0),
            &source_b,
        );
        let id_a = pin_a.id();
        let mut model = PinModel::new(&config).unwrap();
        model.add(pin_a, source_a).unwrap();
        model.add(pin_b, source_b).unwrap();

        let mut too_small = config.clone();
        too_small.pin.maximum_count = 1;
        assert!(matches!(
            model.replacement_store(&too_small),
            Err(CoreError::ResourceLimit {
                resource: "active_pins",
                ..
            })
        ));
        assert_eq!(model.store.len(), 2);

        let before = model.store.get(id_a).unwrap().clone();
        let mut accepted = config;
        accepted.pin.maximum_count = 2;
        accepted.pin.wheel_factor = 1.5;
        let replacement = model.replacement_store(&accepted).unwrap();
        assert_eq!(replacement.get(id_a).unwrap(), &before);
        assert_close(replacement.constraints().wheel_factor, 1.5);
    }

    #[test]
    fn surface_geometry_checks_hidpi_dimensions_bytes_and_margins() {
        let config = Config::default();
        let output = OutputGeometry::new(
            "one",
            Rect::<GlobalLogical>::from_xywh(-100.0, -50.0, 500.0, 300.0).unwrap(),
        )
        .unwrap();
        let source = image(2, 1, [1, 2, 3, 255]);
        let pin = pin(
            &config,
            &output,
            Point::new(0.0, 0.0),
            Size::new(100.0, 50.0),
            &source,
        );
        let limits = PresentationLimits {
            maximum_dimension: 200,
            maximum_buffer_bytes: 80_000,
        };
        let geometry = surface_geometry_for(&pin, &output, 2, limits).unwrap();
        assert_eq!(
            geometry,
            SurfaceGeometry {
                logical_width: 100,
                logical_height: 50,
                buffer_width: 200,
                buffer_height: 100,
                buffer_scale: 2,
                margin_left: 100,
                margin_top: 50,
            }
        );
        assert_eq!(geometry.buffer_len().unwrap(), 80_000);
        assert_eq!(geometry.pool_len().unwrap(), 80_000);

        assert!(surface_geometry_for(&pin, &output, 0, limits).is_err());
        assert!(
            surface_geometry_for(
                &pin,
                &output,
                2,
                PresentationLimits {
                    maximum_dimension: 199,
                    ..limits
                },
            )
            .is_err()
        );
        assert!(
            surface_geometry_for(
                &pin,
                &output,
                2,
                PresentationLimits {
                    maximum_buffer_bytes: 79_999,
                    ..limits
                },
            )
            .is_err()
        );
    }

    #[test]
    fn source_images_and_aligned_presentation_pools_share_one_pin_budget() {
        let tiny = SurfaceGeometry {
            logical_width: 1,
            logical_height: 1,
            buffer_width: 1,
            buffer_height: 1,
            buffer_scale: 1,
            margin_left: 0,
            margin_top: 0,
        };
        assert_eq!(tiny.buffer_len().unwrap(), 4);
        assert_eq!(tiny.pool_len().unwrap(), 64);
        let retained_source_bytes = 64;
        assert_eq!(
            add_surface_to_budget(retained_source_bytes, tiny, 128).unwrap(),
            128
        );
        assert!(add_surface_to_budget(128, tiny, 128).is_err());
    }

    #[test]
    fn wheel_metadata_prefers_high_resolution_then_discrete_then_absolute() {
        assert_close(
            wheel_steps(AxisScroll {
                value120: 240,
                discrete: 9,
                absolute: 900.0,
                ..AxisScroll::default()
            }),
            -2.0,
        );
        assert_close(
            wheel_steps(AxisScroll {
                discrete: -2,
                absolute: 900.0,
                ..AxisScroll::default()
            }),
            2.0,
        );
        assert_close(
            wheel_steps(AxisScroll {
                absolute: 30.0,
                ..AxisScroll::default()
            }),
            -2.0,
        );
    }

    #[test]
    fn a_raced_wayland_would_block_read_is_nonfatal() {
        assert!(accept_wayland_read(Ok(0)).is_ok());
        assert!(
            accept_wayland_read(Err(WaylandError::Io(io::Error::from(
                io::ErrorKind::WouldBlock,
            ))))
            .is_ok()
        );
        assert!(
            accept_wayland_read(Err(WaylandError::Io(io::Error::from(
                io::ErrorKind::ConnectionReset,
            ))))
            .is_err()
        );
    }
}
