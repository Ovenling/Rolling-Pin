//! The native display must outlive Vulkan's surface. The pin worker owns all
//! windows and drops the swapchain before destroying its window.
use std::{num::NonZeroU32, ptr::NonNull};
use wayland_client::{Proxy, backend::Backend, protocol::wl_surface::WlSurface};
use wgpu::rwh::{WaylandDisplayHandle, WaylandWindowHandle, XcbDisplayHandle, XcbWindowHandle};
use x11rb::xcb_ffi::XCBConnection;

pub(in crate::pins) enum Window<'a> {
    Wayland(&'a WlSurface),
    X11(&'a ovenling_x11::Surface),
}

enum Display {
    Wayland { _backend: Backend },
    X11 { _connection: Box<XCBConnection> },
}

pub(super) struct Native {
    pub surface: wgpu::Surface<'static>,
    // Drop order matters. Vulkan may access the connection during teardown.
    _display: Display,
}

impl Window<'_> {
    #[allow(
        unsafe_code,
        reason = "wgpu needs the native handles of existing compositor-owned windows"
    )]
    pub(super) fn create(self, instance: &wgpu::Instance) -> Option<Native> {
        let (display, raw_display_handle, raw_window_handle) = match self {
            Self::Wayland(image) => {
                let backend = image.backend().upgrade()?;
                let d = WaylandDisplayHandle::new(NonNull::new(backend.display_ptr().cast())?);
                let w = WaylandWindowHandle::new(NonNull::new(image.id().as_ptr().cast())?);
                (Display::Wayland { _backend: backend }, d.into(), w.into())
            }
            Self::X11(win) => {
                // The event loop uses a RustConnection. Give WSI its own
                // libxcb connection to the same server for Present events.
                let (connection, screen) = XCBConnection::connect(None).ok()?;
                let ptr = NonNull::new(connection.get_raw_xcb_connection())?;
                let d = XcbDisplayHandle::new(Some(ptr), screen.try_into().ok()?);
                let w = XcbWindowHandle::new(NonZeroU32::new(win.id)?);
                (
                    Display::X11 {
                        _connection: Box::new(connection),
                    },
                    d.into(),
                    w.into(),
                )
            }
        };
        // SAFETY: The pointers come from live proxies/connections above. Native
        // retains the display, PinView::drop releases Native before wl_surface
        // destruction, and X11 View declares its swapchain before its window.
        // No surface escapes the owning view or the pin worker.
        let surface = unsafe {
            instance.create_surface_unsafe(wgpu::SurfaceTargetUnsafe::RawHandle {
                raw_display_handle: Some(raw_display_handle),
                raw_window_handle,
            })
        }
        .ok()?;
        Some(Native {
            surface,
            _display: display,
        })
    }
}
