use crate::{app::View, media, message, platform, render::paint};
use rolling_pin_core::{OutputGeometry, PinConstraints, Point, reference::ReferenceView};
use std::ptr::null;
use windows_sys::Win32::{
    Foundation::*,
    UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};

pub const OPEN: usize = 1;
pub const PASTE: usize = 2;
pub const RESTORE: usize = 3;
pub const HIDE: usize = 4;
pub const CLOSE_ALL: usize = 5;
pub const QUIT: usize = 6;
pub const SETTINGS: usize = 60;
pub const ABOUT: usize = 61;
const COPY: usize = 7;
const SAVE: usize = 8;
const FLIP: usize = 9;
const RIGHT: usize = 10;
const LEFT: usize = 11;
const CROP: usize = 12;
const RESET_VIEW: usize = 13;
const BIGGER: usize = 14;
const SMALLER: usize = 15;
const SIZE: usize = 16;
const UP: usize = 17;
const DOWN: usize = 18;
const OPACITY: usize = 19;
const PASS: usize = 20;
const CLOSE: usize = 21;
const LINE: (usize, &str) = (0, "");

fn popup(window: HWND, entries: &[(usize, &str)]) -> usize {
    // SAFETY: all strings remain allocated until copied by AppendMenuW. The
    // modal menu is destroyed after TrackPopupMenu returns a command ID.
    unsafe {
        let menu = CreatePopupMenu();
        if menu.is_null() {
            return 0;
        }
        for &(id, text) in entries {
            let label: Vec<_> = text.encode_utf16().chain(Some(0)).collect();
            AppendMenuW(
                menu,
                if id == 0 { MF_SEPARATOR } else { MF_STRING },
                id,
                label.as_ptr(),
            );
        }
        let mut pt = POINT::default();
        GetCursorPos(&mut pt);
        SetForegroundWindow(window);
        let action = TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_NONOTIFY,
            pt.x,
            pt.y,
            0,
            window,
            null(),
        );
        PostMessageW(window, WM_NULL, 0, 0);
        DestroyMenu(menu);
        action as usize
    }
}
pub fn tray_menu(window: HWND, hidden: bool) -> usize {
    popup(
        window,
        &[
            (OPEN, "Pin an image…"),
            (PASTE, "Pin from clipboard"),
            LINE,
            (HIDE, if hidden { "Show pins" } else { "Hide pins" }),
            (RESTORE, "Restore interaction"),
            (CLOSE_ALL, "Close all pins"),
            LINE,
            (SETTINGS, "Settings…"),
            (ABOUT, "About Rolling Pin"),
            LINE,
            (QUIT, "Quit Rolling Pin"),
        ],
    )
}
pub(super) fn menu_action(hwnd: HWND, action: rolling_pin_menu::Action) -> MSG {
    use rolling_pin_menu::Action as A;
    let command = match action {
        A::Copy => COPY,
        A::Save => SAVE,
        A::FlipHorizontal => FLIP,
        A::RotateClockwise => RIGHT,
        A::RotateCounterclockwise => LEFT,
        A::CropView => CROP,
        A::ResetView => RESET_VIEW,
        A::SizeUp => BIGGER,
        A::SizeDown => SMALLER,
        A::ResetSize => SIZE,
        A::OpacityUp => UP,
        A::OpacityDown => DOWN,
        A::ResetOpacity => OPACITY,
        A::ClickThrough => PASS,
        A::Close => CLOSE,
        A::Size | A::Opacity | A::Back => 0,
    };
    MSG {
        hwnd,
        message: platform::MENU_ACTION,
        wParam: command,
        ..Default::default()
    }
}

#[derive(Default)]
pub struct Crop {
    start: Option<POINT>,
    current: POINT,
}
impl Crop {
    pub fn bounds(&self) -> Option<(f64, f64, f64, f64)> {
        let a = self.start?;
        let b = self.current;
        Some((
            a.x.min(b.x).into(),
            a.y.min(b.y).into(),
            a.x.max(b.x).into(),
            a.y.max(b.y).into(),
        ))
    }
}
// Keep the original grab point even when motion is coalesced or the pin
// temporarily reaches a desktop constraint.
#[derive(Clone, Copy)]
pub(crate) struct Drag {
    offset_x: f64,
    offset_y: f64,
}

const DRAG_TIMER: usize = 1;

impl Drag {
    fn capture(window: HWND) {
        // SAFETY: this is the pin's live HWND on its owning UI thread. A
        // window timer posts WM_TIMER to our normal, non-reentrant loop.
        unsafe {
            SetCapture(window);
            SetTimer(window, DRAG_TIMER, USER_TIMER_MINIMUM, None);
        }
    }

    pub(crate) fn transfer(old: HWND, next: HWND) -> bool {
        // SAFETY: both windows are alive on this thread during GPU fallback.
        unsafe {
            KillTimer(old, DRAG_TIMER);
            if GetCapture() != old {
                return false;
            }
        }
        Self::capture(next);
        true
    }

    fn cursor() -> Option<POINT> {
        let mut point = POINT::default();
        // SAFETY: the key queries take no pointers and point is writable.
        unsafe {
            // GetAsyncKeyState reports physical buttons, even when swapped.
            let button = if GetSystemMetrics(SM_SWAPBUTTON) != 0 {
                VK_RBUTTON
            } else {
                VK_LBUTTON
            };
            (GetAsyncKeyState(i32::from(button)) < 0 && GetCursorPos(&mut point) != 0)
                .then_some(point)
        }
    }
}

pub fn cancel(v: &mut View) {
    if v.drag.take().is_some() {
        // SAFETY: only the timer belonging to this pin is removed.
        unsafe { KillTimer(v.window.0, DRAG_TIMER) };
    }
    if v.crop.take().is_some() {
        let _ = paint(v, false);
    }
    // SAFETY: release only this window's capture.
    unsafe {
        if GetCapture() == v.window.0 {
            ReleaseCapture();
        }
    }
}
pub enum ResultKind {
    Done,
    Pass,
    Close,
}
use ResultKind::{Close, Done, Pass};

fn transform(
    v: &mut View,
    view: ReferenceView,
    outputs: &[OutputGeometry],
    policy: PinConstraints,
) -> Result<(), String> {
    let size = view.logical_size(v.pin.source_logical_size(), v.image.width, v.image.height);
    v.pin
        .set_view_logical_size(size, outputs, policy)
        .map_err(message)?;
    v.view = view;
    Ok(())
}
fn finish_crop(
    v: &mut View,
    crop: Crop,
    outputs: &[OutputGeometry],
    policy: PinConstraints,
) -> Result<(), String> {
    let Some((l, t, r, b)) = crop.bounds() else {
        return Ok(());
    };
    let rect = v.pin.presentation_rect().map_err(message)?;
    let (w, h) = v.view.dimensions();
    let x =
        |n: f64| (((n - rect.min.x) / rect.width()).clamp(0., 1.) * f64::from(w)).round() as u32;
    let y =
        |n: f64| (((n - rect.min.y) / rect.height()).clamp(0., 1.) * f64::from(h)).round() as u32;
    if r - l >= 2.
        && b - t >= 2.
        && let Some(cropped) = v.view.cropped(x(l), y(t), x(r), y(b))
    {
        let left = rect.min.x + f64::from(x(l)) * rect.width() / f64::from(w);
        let top = rect.min.y + f64::from(y(t)) * rect.height() / f64::from(h);
        transform(v, cropped, outputs, policy)?;
        let origin = v.pin.global_origin();
        v.pin
            .drag_across_outputs(left - origin.x, top - origin.y, outputs, policy)
            .map_err(message)?;
    }
    Ok(())
}
fn key_down(code: VIRTUAL_KEY) -> bool {
    // SAFETY: reads only this UI thread's keyboard state.
    unsafe { GetKeyState(i32::from(code)) < 0 }
}
pub fn event(
    v: &mut View,
    msg: &MSG,
    outputs: &[OutputGeometry],
    policy: PinConstraints,
) -> Result<ResultKind, String> {
    // The pin may still hold keyboard focus after the context menu closes.
    if v.restore.is_some() && msg.message != platform::CLOSE && msg.message != platform::CANCEL {
        return Ok(Pass);
    }
    let window = v.window.0;
    let ctrl = key_down(VK_CONTROL);
    let shift = key_down(VK_SHIFT);
    let pt = msg.pt;
    let mut moving = false;
    let before = (v.pin.clone(), v.view);
    let action = match msg.message {
        platform::CLOSE => return Ok(Close),
        platform::CANCEL => {
            cancel(v);
            return Ok(Done);
        }
        WM_LBUTTONDOWN => {
            // SAFETY: process the user's click on this thread's pin.
            unsafe {
                SetForegroundWindow(window);
                SetFocus(window);
            }
            if ctrl && v.crop.is_none() {
                media::drag(window, &v.image)?;
                return Ok(Done);
            }
            if let Some(crop) = &mut v.crop {
                // SAFETY: crop uses the same live pin HWND on this UI thread.
                unsafe { SetCapture(window) };
                crop.start = Some(pt);
                crop.current = pt;
            } else {
                let origin = v.pin.global_origin();
                v.drag = Some(Drag {
                    offset_x: f64::from(pt.x) - origin.x,
                    offset_y: f64::from(pt.y) - origin.y,
                });
                Drag::capture(window);
            }
            return Ok(Done);
        }
        WM_TIMER if msg.wParam != DRAG_TIMER || v.drag.is_none() => return Ok(Pass),
        WM_MOUSEMOVE | WM_LBUTTONUP | WM_TIMER => {
            let released = msg.message == WM_LBUTTONUP;
            if let Some(drag) = v.drag {
                // A fast jump can leave the HWND before another move is
                // delivered. Sample the desktop cursor while held, but use
                // the actual release position even if the cursor moved on.
                let cursor = if released {
                    cancel(v);
                    pt
                } else if let Some(cursor) = Drag::cursor() {
                    cursor
                } else {
                    // Button-up may be queued behind a move. A timer runs
                    // after input and also cleans up a missed release.
                    if msg.message == WM_TIMER {
                        cancel(v);
                    }
                    return Ok(Done);
                };
                let origin = v.pin.global_origin();
                let dx = f64::from(cursor.x) - drag.offset_x - origin.x;
                let dy = f64::from(cursor.y) - drag.offset_y - origin.y;
                if dx == 0.0 && dy == 0.0 {
                    return Ok(Done);
                }
                v.pin
                    .drag_across_outputs(dx, dy, outputs, policy)
                    .map_err(message)?;
                moving = true;
            } else if let Some(crop) = &mut v.crop
                && crop.start.is_some()
            {
                crop.current = pt;
                if released {
                    let selected = v.crop.take().expect("active selection");
                    cancel(v);
                    finish_crop(v, selected, outputs, policy)?;
                }
            } else {
                return Ok(Done);
            }
            0
        }
        WM_RBUTTONUP => {
            cancel(v);
            return Ok(Done);
        }
        platform::MENU_ACTION => msg.wParam,
        WM_MOUSEWHEEL => {
            let steps = f64::from((msg.wParam >> 16) as i16) / 120.;
            if ctrl || msg.wParam & 8 != 0 {
                v.pin
                    .zoom_across_outputs(
                        Point::new(pt.x.into(), pt.y.into()),
                        steps,
                        outputs,
                        policy,
                    )
                    .map_err(message)?;
            } else {
                v.pin
                    .set_opacity(v.pin.opacity() + steps * 0.1, policy)
                    .map_err(message)?;
            }
            0
        }
        WM_KEYDOWN => match msg.wParam as u16 {
            VK_ESCAPE if v.crop.is_some() => {
                cancel(v);
                return Ok(Done);
            }
            VK_ESCAPE | VK_DELETE => CLOSE,
            VK_C if ctrl => COPY,
            VK_S if ctrl => SAVE,
            VK_C => CROP,
            VK_F => FLIP,
            VK_R if shift => LEFT,
            VK_R => RIGHT,
            VK_0 | VK_NUMPAD0 if ctrl => SIZE,
            VK_0 | VK_NUMPAD0 => OPACITY,
            VK_LEFT | VK_RIGHT | VK_UP | VK_DOWN => {
                let step = if shift { 10. } else { 1. };
                let (dx, dy) = match msg.wParam as u16 {
                    VK_LEFT => (-step, 0.),
                    VK_RIGHT => (step, 0.),
                    VK_UP => (0., -step),
                    _ => (0., step),
                };
                v.pin
                    .drag_across_outputs(dx, dy, outputs, policy)
                    .map_err(message)?;
                moving = true;
                0
            }
            _ => return Ok(Pass),
        },
        _ => return Ok(Pass),
    };
    match action {
        CLOSE => return Ok(Close),
        COPY => {
            media::copy(
                window,
                &v.image,
                v.surface_limit.saturating_sub(v.surface_bytes),
            )?;
            return Ok(Done);
        }
        SAVE => {
            media::save(window, &v.image)?;
            return Ok(Done);
        }
        PASS => {
            if v.drag.is_some() {
                cancel(v);
            }
            let handle = platform::Window::restore_button()?;
            crate::render::paint_handle(v, &handle, outputs)?;
            // Windows requires a layered HWND for cross-process click-through.
            if v.gpu.is_some() {
                crate::render::paint_layered(v)?;
            }
            v.window.transparent(true)?;
            handle.show(true);
            v.restore = Some(handle);
            return Ok(Done);
        }
        CROP => v.crop = Some(Crop::default()),
        FLIP | RIGHT | LEFT | RESET_VIEW => {
            v.crop = None;
            let mut next = v.view;
            match action {
                FLIP => next.flip_horizontal(),
                RIGHT => next.rotate_clockwise(),
                LEFT => next.rotate_counterclockwise(),
                _ => next = ReferenceView::new(v.image.width, v.image.height),
            }
            transform(v, next, outputs, policy)?;
        }
        SIZE => {
            v.pin
                .reset_size_across_outputs(outputs, policy)
                .map_err(message)?;
        }
        BIGGER | SMALLER => {
            let center = v.pin.center().map_err(message)?;
            v.pin
                .zoom_across_outputs(
                    center,
                    if action == BIGGER { 1. } else { -1. },
                    outputs,
                    policy,
                )
                .map_err(message)?;
        }
        UP | DOWN | OPACITY => {
            let value = match action {
                UP => v.pin.opacity() + 0.1,
                DOWN => v.pin.opacity() - 0.1,
                _ => policy.default_opacity,
            };
            v.pin.set_opacity(value, policy).map_err(message)?;
        }
        _ => {}
    }
    v.pin.select_output_for_position(outputs).map_err(message)?;
    if let Err(error) = paint(v, moving) {
        (v.pin, v.view) = before;
        cancel(v);
        return Err(error);
    }
    Ok(Done)
}
