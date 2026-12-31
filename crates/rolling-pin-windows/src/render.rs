//! Premultiplied BGRA surfaces. Windows retains the submitted bitmap, so a
//! position-only drag can move an unclipped pin without touching its pixels.
use crate::media::Bitmap;
mod accelerated;
mod allocation;
use crate::{app::View, message};
pub(super) use accelerated::PinGpu;
use rolling_pin_core::reference::SampleAxis;
use std::ptr::null_mut;
use windows_sys::Win32::{Foundation::*, UI::WindowsAndMessaging::*};

use ovenling_windows::layered::Surface;

fn sample(image: &Bitmap, index: usize) -> [u8; 4] {
    let p = &image.rgba.as_chunks::<4>().0[index];
    let premul = |c: u8| ((u16::from(c) * u16::from(p[3]) + 127) / 255) as u8;
    [premul(p[2]), premul(p[1]), premul(p[0]), p[3]]
}

fn weight(fraction: f64) -> u16 {
    (fraction * 256.) as u16
}

fn blend(a: [u8; 4], b: [u8; 4], w: u16) -> [u8; 4] {
    std::array::from_fn(|i| ((u16::from(a[i]) * (256 - w) + u16::from(b[i]) * w + 128) >> 8) as u8)
}

fn scaled(image: &Bitmap, x: SampleAxis<u16>, y: SampleAxis<u16>) -> [u8; 4] {
    let row = |j| {
        let a = sample(image, x.first + j);
        if x.blend == 0 {
            a
        } else {
            blend(a, sample(image, x.second + j), x.blend)
        }
    };
    let a = row(y.first);
    if y.blend == 0 {
        a
    } else {
        blend(a, row(y.second), y.blend)
    }
}

pub(crate) fn paint_handle(
    v: &View,
    handle: &crate::platform::Window,
    outputs: &[rolling_pin_core::OutputGeometry],
) -> Result<(), String> {
    use rolling_pin_core::restore::{self, Handle};
    // The pin remains transparent to hit testing. Only this small layered
    // window receives clicks, even when the image is almost invisible.
    // SAFETY: the UI thread owns the pin and has not destroyed its HWND.
    let dpi = unsafe { windows_sys::Win32::UI::HiDpi::GetDpiForWindow(v.window.0) };
    let button = Handle::for_pin(&v.pin, outputs.iter(), restore::EDGE * dpi.max(96) / 96)
        .map_err(message)?
        .ok_or("Pin is off screen")?;
    let side = button.edge as i32;
    let mut surface = Surface::new(SIZE { cx: side, cy: side })?;
    let n = button.edge as usize;
    restore::paint(surface.pixels(), n * 4, 0, 0, n, n);
    let pos = v.pin.global_origin();
    // SAFETY: the UI thread owns this live layered restore button.
    unsafe {
        surface.submit(
            handle.0,
            Some(POINT {
                x: pos.x.round() as i32 + button.left,
                y: pos.y.round() as i32 + button.top,
            }),
            1.,
        )
    }
}

pub(crate) fn paint(v: &mut View, moving: bool) -> Result<(), String> {
    present(v, moving, false)
}

pub(crate) fn paint_layered(v: &mut View) -> Result<(), String> {
    present(v, false, true)
}

fn present(v: &mut View, moving: bool, force_layered: bool) -> Result<(), String> {
    let rect = v.pin.presentation_rect().map_err(message)?;
    let (x, y) = (rect.min.x.round(), rect.min.y.round());
    let (width, height) = (rect.width().round().max(1.), rect.height().round().max(1.));
    // SAFETY: GetSystemMetrics does not dereference caller-provided pointers.
    let desktop = unsafe {
        (
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
        )
    };
    let full = width <= desktop.2 as f64 && height <= desktop.3 as f64;
    let (left, top, right, bottom) = if full {
        (x, y, x + width, y + height)
    } else {
        (
            x.max(desktop.0.into()),
            y.max(desktop.1.into()),
            (x + width).min((desktop.0 + desktop.2).into()),
            (y + height).min((desktop.1 + desktop.3).into()),
        )
    };
    let origin = POINT {
        x: left as i32,
        y: top as i32,
    };
    let size = SIZE {
        cx: (right - left) as i32,
        cy: (bottom - top) as i32,
    };
    if size.cx <= 0 || size.cy <= 0 || i64::from(size.cx) * i64::from(size.cy) > 64_000_000 {
        return Err("Pin exceeds the visible display buffer".into());
    }
    if moving && full && v.full_buffer && v.crop.is_none() {
        // SAFETY: moving an existing layered HWND keeps its current backing store.
        if unsafe {
            SetWindowPos(
                v.window.0,
                null_mut(),
                origin.x,
                origin.y,
                0,
                0,
                SWP_NOACTIVATE | SWP_NOSIZE | SWP_NOZORDER,
            )
        } != 0
        {
            return Ok(());
        }
    }
    let bytes = size.cx as u64 * size.cy as u64 * 4;
    if bytes > v.surface_limit {
        return Err("The pin's display buffer exceeds the configured memory limit".into());
    }
    let first = v.surface_bytes == 0;
    let mut gpu = if force_layered {
        None
    } else if first {
        PinGpu::new(v)
    } else {
        v.gpu.take()
    };
    if let Some(renderer) = gpu.as_mut() {
        // Bound both the resident source texture and presentation buffers.
        if let Some(cost) = renderer.draw(v, origin, size, [x, y, width, height]) {
            v.gpu = gpu;
            v.surface_bytes = cost;
            v.full_buffer = full;
            return Ok(());
        }
    }
    let replace = first || gpu.is_some() || force_layered;
    drop(gpu);
    let mut surface = Surface::new(size)?;
    let (sw, sh) = v.view.dimensions();
    let dx = f64::from(sw) / width;
    let dy = f64::from(sh) / height;
    let crop = v
        .crop
        .as_ref()
        .map(|crop| crop.bounds().unwrap_or((x, y, x + width, y + height)));
    let stride = v.image.width as usize;
    let columns = size.cx as usize;
    // Bound sampling metadata even for very wide, thin surfaces.
    const BLOCK: usize = 512;
    let mut horizontal = [SampleAxis {
        first: 0,
        second: 0,
        blend: 0,
    }; BLOCK];
    for start in (0..columns).step_by(BLOCK) {
        let end = (start + BLOCK).min(columns);
        let horizontal = &mut horizontal[..end - start];
        for (i, axis) in horizontal.iter_mut().enumerate() {
            let px = left - x + (start + i) as f64;
            *axis = v.view.sample_column((px + 0.5) * dx - 0.5, stride, weight);
        }
        for (j, row) in surface.pixels().chunks_exact_mut(columns * 4).enumerate() {
            let py = top - y + j as f64;
            let vertical = v.view.sample_row((py + 0.5) * dy - 0.5, stride, weight);
            for (i, (pixel, &axis)) in row[start * 4..end * 4]
                .chunks_exact_mut(4)
                .zip(horizontal.iter())
                .enumerate()
            {
                let px = left - x + (start + i) as f64;
                let mut bgra = scaled(&v.image, axis, vertical);
                if px == 0. || py == 0. || px == width - 1. || py == height - 1. {
                    bgra = [46, 42, 38, 230];
                }
                if let Some((l, t, r, b)) = crop {
                    let distance = (px + x - l)
                        .min(py + y - t)
                        .min(r - x - px - 1.)
                        .min(b - y - py - 1.);
                    if distance < 0. {
                        for channel in &mut bgra[..3] {
                            *channel /= 2;
                        }
                    } else if distance < 2. {
                        bgra = [75, 194, 255, 255];
                    }
                }
                pixel.copy_from_slice(&bgra);
            }
        }
    }
    if replace {
        let next = crate::platform::Window::layered()?;
        // SAFETY: this is the live layered pin window on its owning thread.
        unsafe {
            surface.submit(next.0, Some(origin), v.pin.opacity())?;
        }
        v.gpu = None;
        v.window.transfer_visibility(&next);
        if v.drag.is_some() && !crate::controls::Drag::transfer(v.window.0, next.0) {
            v.drag = None;
        }
        v.window = next;
        v.resume_gpu = force_layered;
    } else {
        // SAFETY: this is the live layered pin window on its owning thread.
        unsafe {
            surface.submit(v.window.0, Some(origin), v.pin.opacity())?;
        }
    }
    v.surface_bytes = bytes;
    v.full_buffer = full;
    Ok(())
}
