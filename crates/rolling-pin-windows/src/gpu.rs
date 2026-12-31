//! Rolling Pin's renderer preference and diagnostics.
pub use ovenling_windows::dx12_30::{Frame, Gpu};
use ovenling_windows::dx12_30::{Graphics, SurfaceTarget};
use std::rc::Rc;
use windows_sys::Win32::Foundation::HWND;

pub fn settings(window: impl Into<SurfaceTarget<'static>>) -> Option<Gpu> {
    open(|graphics| Gpu::opaque(graphics, 1, window))
}

pub(crate) fn pin(hwnd: HWND) -> Option<Gpu> {
    // SAFETY: the pin owns its HWND on the renderer thread, and drops its
    // GPU resources before replacing or destroying the window.
    open(|graphics| unsafe { Gpu::composed_raw(graphics, hwnd) })
}

fn open(build: impl FnOnce(Rc<Graphics>) -> Option<Gpu>) -> Option<Gpu> {
    let mode = std::env::var("ROLLING_PIN_RENDERER").unwrap_or_default();
    if mode == "cpu" {
        return None;
    }
    let gpu = Graphics::acquire("rolling-pin", mode == "dx12").and_then(build);
    if !mode.is_empty() {
        if let Some(g) = &gpu {
            eprintln!("Rolling Pin D3D12: {}", g.adapter());
        } else {
            eprintln!("Rolling Pin CPU");
        }
    }
    gpu
}
