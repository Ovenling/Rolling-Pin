//! Optional native GNOME window roles. The shared presenter remains in `pins`.
use super::{MENU_NAMESPACE, PinRuntime, checked_rounded_i32};
use smithay_client_toolkit::{
    compositor::FrameCallbackData,
    seat::pointer::{PointerEvent, PointerEventKind},
    shell::{
        WaylandSurface,
        wlr_layer::{Anchor, KeyboardInteractivity, Layer, LayerShell, LayerSurface},
        xdg::{
            XdgShell,
            window::{Window, WindowConfigure, WindowDecorations, WindowHandler},
        },
    },
};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    time::{Duration, Instant},
};
use uuid::Uuid;
use wayland_client::{
    Connection, QueueHandle,
    globals::GlobalList,
    protocol::{wl_output, wl_surface},
};
use wayland_protocols::wp::viewporter::client::{
    wp_viewport::WpViewport, wp_viewporter::WpViewporter,
};

const BUS: &str = "ing.ovenl.rolling_pin.bridge1";
const PATH: &str = "/ing/ovenl/rolling_pin/bridge1";
const APP_ID: &str = "ing.ovenl.rolling_pin.gnome";
const CALL_TIMEOUT: Duration = Duration::from_millis(500);
const HEARTBEAT: Duration = Duration::from_millis(500);

#[derive(Debug)]
pub(super) struct Bridge {
    connection: zbus::blocking::Connection,
    owner: String,
    token: String,
    error: RefCell<Option<String>>,
    last_ping: Cell<Instant>,
    last_press: Cell<Option<u32>>,
}

impl Bridge {
    fn connect() -> Result<Rc<Self>, String> {
        let builder = zbus::connection::Builder::session()
            .map_err(|error| format!("could not connect to the GNOME session bus: {error}"))?;
        let connection = Self::connect_bus(builder)?;
        let owner: String = connection
            .call_method(
                Some("org.freedesktop.DBus"),
                "/org/freedesktop/DBus",
                Some("org.freedesktop.DBus"),
                "GetNameOwner",
                &(BUS,),
            )
            .and_then(|reply| reply.body().deserialize())
            .map_err(|error| {
                format!(
                    "enable the Rolling Pin GNOME Shell extension (ing.ovenl.rolling_pin): {error}"
                )
            })?;
        let bridge = Rc::new(Self {
            connection,
            owner,
            token: Uuid::new_v4().to_string(),
            error: RefCell::new(None),
            last_ping: Cell::new(Instant::now()),
            last_press: Cell::new(None),
        });
        let version: u32 = bridge.call("Register", &(bridge.token.as_str(),))?;
        if version != 1 {
            return Err(format!(
                "unsupported Rolling Pin GNOME bridge version {version}; expected 1"
            ));
        }
        Ok(bridge)
    }

    fn connect_bus(
        builder: zbus::connection::Builder<'_>,
    ) -> Result<zbus::blocking::Connection, String> {
        // A method timeout does not cover socket connection or SASL/Hello.
        // Dropping the losing build future also closes an unfinished socket.
        futures_lite::future::block_on(futures_lite::future::race(
            async {
                builder
                    .method_timeout(CALL_TIMEOUT)
                    .build()
                    .await
                    .map(Into::into)
                    .map_err(|error| format!("could not connect to the GNOME session bus: {error}"))
            },
            async {
                async_io::Timer::after(CALL_TIMEOUT).await;
                Err("connecting to the GNOME session bus timed out".to_owned())
            },
        ))
    }

    fn call<B, R>(&self, method: &str, body: &B) -> Result<R, String>
    where
        B: serde::Serialize + zbus::zvariant::DynamicType,
        R: for<'de> serde::Deserialize<'de> + zbus::zvariant::Type,
    {
        self.connection
            .call_method(Some(self.owner.as_str()), PATH, Some(BUS), method, body)
            .and_then(|reply| reply.body().deserialize())
            .map_err(|error| format!("Rolling Pin GNOME extension {method} failed: {error}"))
    }

    fn record(&self, result: Result<(), String>) {
        if let Err(error) = result {
            self.error.borrow_mut().get_or_insert(error);
        }
    }

    fn check(&self) -> Result<(), String> {
        if let Some(error) = self.error.borrow_mut().take() {
            return Err(error);
        }
        if self.last_ping.get().elapsed() >= HEARTBEAT {
            let healthy: bool = self.call("Ping", &(self.token.as_str(),))?;
            if !healthy {
                return Err("Rolling Pin GNOME extension lost the pin session".to_owned());
            }
            self.last_ping.set(Instant::now());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{io::Read, os::unix::net::UnixListener, sync::mpsc, thread};

    #[test]
    fn stalled_bus_authentication_is_cancelled_and_closes_its_socket() {
        let path = std::env::temp_dir().join(format!("rolling-pin-bus-{}", Uuid::new_v4()));
        let listener = UnixListener::bind(&path).expect("private bus listener");
        let (closed, received) = mpsc::channel();
        let server = thread::spawn(move || {
            let (mut peer, _) = listener.accept().expect("client connected");
            peer.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
            let mut auth = Vec::new();
            let clean_eof = peer.read_to_end(&mut auth).is_ok();
            let _ = closed.send(clean_eof && !auth.is_empty());
        });
        let builder =
            zbus::connection::Builder::address(format!("unix:path={}", path.display()).as_str())
                .unwrap();
        let started = Instant::now();
        let result = Bridge::connect_bus(builder);
        let elapsed = started.elapsed();
        let peer_closed = received.recv_timeout(Duration::from_secs(1)).unwrap();
        server.join().unwrap();
        std::fs::remove_file(path).unwrap();
        assert!(result.unwrap_err().contains("timed out"));
        assert!(
            elapsed < Duration::from_secs(1),
            "authentication took {elapsed:?}"
        );
        assert!(peer_closed, "cancelled authentication retained its socket");
    }
}

impl Drop for Bridge {
    fn drop(&mut self) {
        let _: Result<(), _> = self.call("Unregister", &(self.token.as_str(),));
    }
}

#[derive(Debug)]
pub(super) enum PinShell {
    Layer(LayerShell),
    Gnome {
        shell: XdgShell,
        viewporter: WpViewporter,
        bridge: Rc<Bridge>,
    },
}

impl PinShell {
    pub(super) fn bind(globals: &GlobalList, qh: &QueueHandle<PinRuntime>) -> Result<Self, String> {
        let has_layer_shell = globals.contents().with_list(|list| {
            list.iter()
                .any(|global| global.interface == "zwlr_layer_shell_v1")
        });
        if has_layer_shell {
            return LayerShell::bind(globals, qh)
                .map(Self::Layer)
                .map_err(|error| error.to_string());
        }
        let bridge = Bridge::connect()?;
        let shell = XdgShell::bind(globals, qh)
            .map_err(|error| format!("xdg shell is unavailable: {error}"))?;
        let viewporter = globals
            .bind(qh, 1..=1, ())
            .map_err(|error| format!("GNOME viewporter is unavailable: {error}"))?;
        Ok(Self::Gnome {
            shell,
            viewporter,
            bridge,
        })
    }

    pub(super) fn is_gnome(&self) -> bool {
        matches!(self, Self::Gnome { .. })
    }

    pub(super) fn check(&self) -> Result<(), String> {
        match self {
            Self::Layer(_) => Ok(()),
            Self::Gnome { bridge, .. } => bridge.check(),
        }
    }

    pub(super) fn create_layer_surface(
        &self,
        qh: &QueueHandle<PinRuntime>,
        surface: wl_surface::WlSurface,
        layer: Layer,
        namespace: Option<&str>,
        output: Option<&wl_output::WlOutput>,
    ) -> PinShellSurface {
        match self {
            Self::Layer(shell) => PinShellSurface::Layer(
                shell.create_layer_surface(qh, surface, layer, namespace, output),
            ),
            Self::Gnome {
                shell,
                viewporter,
                bridge,
            } => {
                let id = Uuid::new_v4().to_string();
                let menu = namespace == Some(MENU_NAMESPACE);
                let viewport = menu.then(|| viewporter.get_viewport(&surface, qh, ()));
                let window = shell.create_window(surface, WindowDecorations::ClientOnly, qh);
                window.set_app_id(APP_ID);
                window.set_title(format!("ing.ovenl.rolling_pin:{}:{id}", bridge.token));
                PinShellSurface::Gnome(Box::new(GnomeSurface {
                    window,
                    bridge: Rc::clone(bridge),
                    id,
                    viewport,
                    menu,
                    origin: Cell::new((0, 0)),
                    offset: Cell::new((0, 0)),
                    size: Cell::new((0, 0)),
                    keyboard: Cell::new(false),
                    ready: Cell::new(false),
                }))
            }
        }
    }
}

#[derive(Debug)]
pub(super) enum PinShellSurface {
    Layer(LayerSurface),
    Gnome(Box<GnomeSurface>),
}

#[derive(Debug)]
pub(super) struct GnomeSurface {
    window: Window,
    bridge: Rc<Bridge>,
    id: String,
    viewport: Option<WpViewport>,
    origin: Cell<(i32, i32)>,
    offset: Cell<(i32, i32)>,
    size: Cell<(u32, u32)>,
    keyboard: Cell<bool>,
    ready: Cell<bool>,
    menu: bool,
}

impl GnomeSurface {
    fn place(&self) -> Result<bool, String> {
        let (width, height) = self.size.get();
        if width == 0 || height == 0 {
            return Ok(false);
        }
        let (ox, oy) = self.origin.get();
        let (dx, dy) = self.offset.get();
        let x = ox.checked_add(dx).ok_or("GNOME window x overflowed")?;
        let y = oy.checked_add(dy).ok_or("GNOME window y overflowed")?;
        let ready = self.bridge.call(
            "Place",
            &(
                self.bridge.token.as_str(),
                self.id.as_str(),
                x,
                y,
                width,
                height,
                self.keyboard.get(),
                self.menu,
            ),
        )?;
        self.ready.set(ready);
        Ok(ready)
    }

    fn update(&self) {
        self.bridge.record(self.place().map(|_| ()));
    }
}

impl Drop for GnomeSurface {
    fn drop(&mut self) {
        let _: Result<(), _> = self
            .bridge
            .call("Release", &(self.bridge.token.as_str(), self.id.as_str()));
        if let Some(viewport) = self.viewport.take() {
            viewport.destroy();
        }
    }
}

impl WaylandSurface for PinShellSurface {
    fn wl_surface(&self) -> &wl_surface::WlSurface {
        match self {
            Self::Layer(layer) => layer.wl_surface(),
            Self::Gnome(surface) => surface.window.wl_surface(),
        }
    }
}

impl PartialEq<LayerSurface> for PinShellSurface {
    fn eq(&self, other: &LayerSurface) -> bool {
        self.wl_surface() == other.wl_surface()
    }
}

impl PinShellSurface {
    pub(super) fn set_output_origin(&self, x: f64, y: f64) -> Result<(), String> {
        if let Self::Gnome(surface) = self {
            let origin = (
                checked_rounded_i32(x, "GNOME output x")?,
                checked_rounded_i32(y, "GNOME output y")?,
            );
            if surface.origin.replace(origin) != origin {
                surface.ready.set(false);
                surface.update();
            }
        }
        Ok(())
    }

    pub(super) fn set_size(&self, width: u32, height: u32) {
        match self {
            Self::Layer(layer) => layer.set_size(width, height),
            Self::Gnome(surface) => {
                if surface.size.replace((width, height)) != (width, height) {
                    surface.ready.set(false);
                    surface.window.set_min_size(Some((width, height)));
                    surface.window.set_max_size(Some((width, height)));
                    if let Some(viewport) = &surface.viewport
                        && let (Ok(w), Ok(h)) = (i32::try_from(width), i32::try_from(height))
                    {
                        viewport.set_destination(w, h);
                    }
                    surface.update();
                }
            }
        }
    }

    pub(super) fn set_margin(&self, top: i32, right: i32, bottom: i32, left: i32) {
        match self {
            Self::Layer(layer) => layer.set_margin(top, right, bottom, left),
            Self::Gnome(surface) => {
                if surface.offset.replace((left, top)) != (left, top) {
                    surface.ready.set(false);
                    surface.update();
                }
            }
        }
    }

    pub(super) fn set_anchor(&self, anchor: Anchor) {
        if let Self::Layer(layer) = self {
            layer.set_anchor(anchor);
        }
    }
    pub(super) fn set_exclusive_zone(&self, zone: i32) {
        if let Self::Layer(layer) = self {
            layer.set_exclusive_zone(zone);
        }
    }
    pub(super) fn set_keyboard_interactivity(&self, keyboard: KeyboardInteractivity) {
        match self {
            Self::Layer(layer) => layer.set_keyboard_interactivity(keyboard),
            Self::Gnome(surface) => {
                let enabled = keyboard != KeyboardInteractivity::None;
                if surface.keyboard.replace(enabled) != enabled {
                    surface.update();
                }
            }
        }
    }

    pub(super) fn is_window(&self, window: &Window) -> bool {
        self.wl_surface() == window.wl_surface()
    }
    pub(super) fn set_parent(&self, parent: &Self) {
        if let (Self::Gnome(surface), Self::Gnome(parent)) = (self, parent) {
            surface.window.set_parent(Some(&parent.window));
        }
    }
    pub(super) fn is_gnome(&self) -> bool {
        matches!(self, Self::Gnome(_))
    }
    pub(super) fn is_ready(&self) -> bool {
        match self {
            Self::Layer(_) => true,
            Self::Gnome(surface) => surface.ready.get(),
        }
    }
    pub(super) fn poll_ready(&self) -> Result<bool, String> {
        match self {
            Self::Layer(_) => Ok(true),
            Self::Gnome(surface) => surface.place(),
        }
    }

    fn focus(&self, time: u32) -> Result<(), String> {
        if let Self::Gnome(surface) = self
            && surface.keyboard.get()
        {
            surface.bridge.last_press.set(Some(time));
            let _: bool = surface.bridge.call(
                "Focus",
                &(surface.bridge.token.as_str(), surface.id.as_str(), time),
            )?;
        }
        Ok(())
    }

    pub(super) fn restore_focus(&self) -> Result<(), String> {
        if let Self::Gnome(surface) = self
            && let Some(time) = surface.bridge.last_press.get()
        {
            self.focus(time)?;
        }
        Ok(())
    }
}

impl PinRuntime {
    pub(super) fn gnome_focus_on_press(&self, events: &[PointerEvent]) -> Result<(), String> {
        for event in events {
            if let PointerEventKind::Press { time, .. } = event.kind {
                let layer = self
                    .menu_view
                    .as_ref()
                    .map(|menu| &menu.layer)
                    .filter(|layer| layer.wl_surface() == &event.surface)
                    .or_else(|| {
                        self.layers.values().find_map(|layer| {
                            (layer.layer.wl_surface() == &event.surface).then_some(&layer.layer)
                        })
                    });
                if let Some(layer) = layer {
                    layer.focus(time)?;
                }
            }
        }
        Ok(())
    }

    pub(super) fn gnome_tick(&mut self, qh: &QueueHandle<Self>) -> Result<(), String> {
        self.layer_shell.check()?;
        let mut changed = false;
        for layer in self.layers.values_mut() {
            if layer.layer.is_gnome()
                && layer.mapped
                && (!layer.configured || !layer.layer.is_ready())
                && layer.layer.poll_ready()?
            {
                layer.configured = true;
                changed = true;
            }
        }
        if changed {
            self.synchronize_all_surfaces(qh)?;
        }
        let mut menu_ready = false;
        if let Some(menu) = self.menu_view.as_mut()
            && menu.layer.is_gnome()
            && menu.placeholder.is_some()
            && !menu.configured
            && menu.layer.poll_ready()?
        {
            menu.configured = true;
            menu_ready = true;
        }
        if menu_ready {
            self.draw_menu_view(qh)?;
        }
        Ok(())
    }
}

impl WindowHandler for PinRuntime {
    fn request_close(&mut self, _conn: &Connection, _qh: &QueueHandle<Self>, _window: &Window) {
        // Losing a trusted output root must never leave the owner reporting
        // usable pins while the GNOME desktop has removed their presenter.
        self.fatal = Some("GNOME closed a Rolling Pin presentation window".to_owned());
    }

    fn configure(
        &mut self,
        _conn: &Connection,
        qh: &QueueHandle<Self>,
        window: &Window,
        _configure: WindowConfigure,
        _serial: u32,
    ) {
        if self
            .menu_view
            .as_ref()
            .is_some_and(|menu| menu.layer.is_window(window))
        {
            let result = (|| -> Result<(), String> {
                let menu = self.menu_view.as_mut().expect("matched menu");
                if menu.placeholder.is_none() {
                    let buffer = self
                        .transparent_backing
                        .as_mut()
                        .ok_or("GNOME transparent backing missing")?
                        .create_buffer()?;
                    buffer
                        .attach_to(menu.layer.wl_surface())
                        .map_err(|e| e.to_string())?;
                    menu.layer.wl_surface().damage_buffer(0, 0, 1, 1);
                    menu.layer.commit();
                    menu.placeholder = Some(buffer);
                    menu.placeholder_mapped = true;
                }
                Ok(())
            })();
            if let Err(error) = result {
                self.fatal = Some(error);
            }
            return;
        }
        let id = self
            .layers
            .iter()
            .find_map(|(id, layer)| layer.layer.is_window(window).then_some(id.clone()));
        if let Some(id) = id {
            let layer = self.layers.get_mut(&id).expect("matched output");
            if !layer.mapped {
                let surface = layer.layer.wl_surface();
                if let Err(error) = layer.root_buffer.attach_to(surface) {
                    self.fatal = Some(error.to_string());
                    return;
                }
                surface.damage_buffer(0, 0, 1, 1);
                surface.frame(qh, FrameCallbackData(surface.clone()));
                layer.layer.commit();
                layer.mapped = true;
            }
        }
    }
}
