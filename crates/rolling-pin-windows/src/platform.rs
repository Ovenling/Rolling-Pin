//! Win32 objects stay on the UI thread. The window procedure never borrows app
//! state: nested messages during menus, file dialogs and OLE drags are queued.
use crate::message;
use rolling_pin_core::{OutputGeometry, Rect};
use std::{
    ffi::OsString,
    io,
    mem::size_of,
    os::windows::ffi::OsStringExt,
    path::PathBuf,
    ptr::{null, null_mut},
};
use windows_sys::{
    Win32::{
        Foundation::*,
        Graphics::Gdi::*,
        System::{LibraryLoader::GetModuleHandleW, RemoteDesktop::*},
        UI::{Controls::Dialogs::*, HiDpi::*, Shell::*, WindowsAndMessaging::*},
    },
    core::w,
};

pub const TRAY: u32 = WM_APP + 2;
pub const CLOSE: u32 = WM_APP + 3;
pub const CANCEL: u32 = WM_APP + 4;
pub const DISPLAYS: u32 = WM_APP + 5;
pub const SESSION: u32 = WM_APP + 6;
pub const DROP: u32 = WM_APP + 7;
pub const SHORTCUT: u32 = WM_APP + 8;
pub const MENU_ACTION: u32 = WM_APP + 9;
const CONTROL_CLASS: *const u16 = w!("RollingPin.Control");
const RESTORE_CLASS: *const u16 = w!("RollingPin.Restore");
const PIN_CLASS: *const u16 = w!("RollingPin.Image");

pub fn configure_dpi() {
    // SAFETY: called exactly once before the first HWND is created.
    unsafe {
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
}
pub fn show_error(error: &str) {
    let msg: Vec<_> = error.encode_utf16().chain(Some(0)).collect();
    // SAFETY: both strings are NUL terminated and live through this call.
    unsafe {
        MessageBoxW(
            null_mut(),
            msg.as_ptr(),
            w!("Rolling Pin"),
            MB_OK | MB_ICONERROR | MB_TOPMOST,
        );
    }
}
pub fn choose_file(owner: HWND) -> Result<Option<PathBuf>, String> {
    let mut path = vec![0u16; 32768];
    let mut dialog = OPENFILENAMEW {
        lStructSize: size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: owner,
        lpstrFilter: w!(
            "Images\0*.png;*.jpg;*.jpeg;*.avif;*.webp;*.gif;*.bmp;*.jxl;*.svg;*.tif;*.tiff;*.ico;*.tga;*.pnm;*.qoi\0All files\0*.*\0"
        ),
        lpstrTitle: w!("Pin an image"),
        lpstrFile: path.as_mut_ptr(),
        nMaxFile: path.len() as u32,
        Flags: OFN_EXPLORER | OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR,
        ..Default::default()
    };
    // SAFETY: the dialog owns no pointers beyond its synchronous lifetime.
    if unsafe { GetOpenFileNameW(&mut dialog) } == 0 {
        let code = unsafe { CommDlgExtendedError() };
        return if code == 0 {
            Ok(None)
        } else {
            Err(format!("Could not select an image ({code})"))
        };
    }
    let len = path.iter().position(|n| *n == 0).unwrap_or(path.len());
    Ok(Some(OsString::from_wide(&path[..len]).into()))
}

// Common dialogs, OLE and popup menus run nested message pumps. The
// procedure must not dispatch Rust commands recursively or repost an event
// into the same modal pump. Defer it and wake the outer loop with WM_NULL.
thread_local! {
    static DEFERRED: std::cell::RefCell<std::collections::VecDeque<MSG>> =
        const {std::cell::RefCell::new(std::collections::VecDeque::new())};
}

// Menu teardown can enqueue focus and capture loss. Apply the selected
// command after those cancellations, before reading the next input event.
pub fn defer_menu_action(action: MSG) {
    DEFERRED.with_borrow_mut(|queue| queue.push_back(action));
}

pub fn deferred() -> Option<MSG> {
    DEFERRED.with_borrow_mut(|queue| queue.pop_front())
}

unsafe extern "system" fn procedure(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    if matches!(msg, WM_MEASUREITEM | WM_DRAWITEM) && w==0 && l!=0
        // SAFETY: these synchronous menu messages carry a Win32-provided structure.
        && unsafe { crate::pin_menu::handle(hwnd,msg,l) }
    {
        return 1;
    }
    let forward = match msg {
        WM_CLOSE => CLOSE,
        WM_KILLFOCUS | WM_CAPTURECHANGED => CANCEL,
        WM_WTSSESSION_CHANGE => SESSION,
        // Pins and pointer deltas use physical desktop pixels. Crossing
        // a DPI boundary neither changes topology nor ends mouse capture.
        WM_DPICHANGED => return 0,
        WM_DISPLAYCHANGE => DISPLAYS,
        WM_DROPFILES => DROP,
        crate::ipc::INCOMING | SHORTCUT => msg,
        TRAY if matches!(l as u32, WM_LBUTTONUP | WM_RBUTTONUP | WM_CONTEXTMENU) => TRAY,
        TRAY => return 0,
        _ => return unsafe { DefWindowProcW(hwnd, msg, w, l) },
    };
    // Only retain integer arguments, including the transferred HDROP.
    let wake = DEFERRED.with_borrow_mut(|queue| {
        let empty = queue.is_empty();
        queue.push_back(MSG {
            hwnd,
            message: forward,
            wParam: w,
            lParam: if msg == TRAY { l } else { 0 },
            ..Default::default()
        });
        empty
    });
    if wake {
        // SAFETY: WM_NULL carries no data.
        unsafe {
            PostMessageW(hwnd, WM_NULL, 0, 0);
        }
    }
    0
}

pub fn confirm_hidden() -> Result<(), String> {
    // SAFETY: no parameters. Do not grant a capture hold before DWM has
    // processed the preceding window visibility changes.
    let result = unsafe { windows_sys::Win32::Graphics::Dwm::DwmFlush() };
    if result < 0 {
        Err(format!("Could not confirm hidden pins ({result:#x})"))
    } else {
        Ok(())
    }
}

pub fn register() -> Result<(), String> {
    // SAFETY: all class names and the window procedure live for the entire process.
    unsafe {
        let module = GetModuleHandleW(null());
        for class in [CONTROL_CLASS, PIN_CLASS, RESTORE_CLASS] {
            let wc = WNDCLASSW {
                lpfnWndProc: Some(procedure),
                hInstance: module,
                lpszClassName: class,
                hCursor: LoadCursorW(
                    null_mut(),
                    if class == RESTORE_CLASS {
                        IDC_HAND
                    } else {
                        IDC_ARROW
                    },
                ),
                hIcon: LoadIconW(module, 1usize as _),
                ..Default::default()
            };
            if RegisterClassW(&wc) == 0 {
                return Err(message(io::Error::last_os_error()));
            }
        }
    }
    Ok(())
}
pub struct Window(pub HWND);
impl Window {
    pub fn new(control: bool) -> Result<Self, String> {
        let class = if control { CONTROL_CLASS } else { PIN_CLASS };
        let style = WS_EX_TOOLWINDOW
            | if control {
                0
            } else {
                WS_EX_TOPMOST | WS_EX_NOREDIRECTIONBITMAP | WS_EX_ACCEPTFILES
            };
        Self::create(class, style)
    }
    pub fn restore_button() -> Result<Self, String> {
        Self::create(
            RESTORE_CLASS,
            WS_EX_TOPMOST | WS_EX_LAYERED | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
        )
    }
    fn create(class: *const u16, style: u32) -> Result<Self, String> {
        // SAFETY: registered class, valid null-terminated title, no borrowed creation data.
        let window = unsafe {
            CreateWindowExW(
                style,
                class,
                w!("Rolling Pin"),
                WS_POPUP,
                0,
                0,
                1,
                1,
                null_mut(),
                null_mut(),
                GetModuleHandleW(null()),
                null(),
            )
        };
        if window.is_null() {
            return Err(message(io::Error::last_os_error()));
        }
        Ok(Self(window))
    }
    pub fn show(&self, visible: bool) {
        // SAFETY: this window is owned by the current thread.
        unsafe {
            ShowWindow(self.0, if visible { SW_SHOWNOACTIVATE } else { SW_HIDE });
        }
    }
    pub(crate) fn layered() -> Result<Self, String> {
        // A no-redirection HWND cannot reliably switch to UpdateLayeredWindow.
        Self::create(
            PIN_CLASS,
            WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_LAYERED | WS_EX_ACCEPTFILES,
        )
    }

    pub(crate) fn transfer_visibility(&self, next: &Self) {
        // SAFETY: both handles belong to this thread. Keep a hidden pin hidden.
        unsafe {
            if IsWindowVisible(self.0) != 0 {
                next.show(true);
            }
            if GetForegroundWindow() == self.0 {
                SetForegroundWindow(next.0);
            }
        }
    }
    pub fn transparent(&self, enabled: bool) -> Result<(), String> {
        // SAFETY: only the click-through flag on our own window is changed.
        unsafe {
            let old = GetWindowLongW(self.0, GWL_EXSTYLE) as u32;
            let style = if enabled {
                old | WS_EX_TRANSPARENT
            } else {
                old & !WS_EX_TRANSPARENT
            };
            if SetWindowLongW(self.0, GWL_EXSTYLE, style as i32) == 0 {
                return Err(message(io::Error::last_os_error()));
            }
        }
        Ok(())
    }
}
impl Drop for Window {
    fn drop(&mut self) {
        crate::media::release_drag(self.0);
        // SAFETY: the window procedure intercepts WM_CLOSE, leaving a single owner.
        unsafe {
            DestroyWindow(self.0);
        }
    }
}

pub struct Controller {
    pub window: Window,
    tray: NOTIFYICONDATAW,
    pub taskbar_created: u32,
}
impl Controller {
    pub fn new() -> Result<Self, String> {
        register()?;
        let window = Window::new(true)?;
        // SAFETY: the hidden owner lives as long as the notification icon.
        unsafe {
            let mut tray = NOTIFYICONDATAW {
                cbSize: size_of::<NOTIFYICONDATAW>() as u32,
                hWnd: window.0,
                uID: 1,
                uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
                uCallbackMessage: TRAY,
                hIcon: LoadIconW(GetModuleHandleW(null()), 1usize as _),
                ..Default::default()
            };
            for (cell, c) in tray.szTip.iter_mut().zip("Rolling Pin".encode_utf16()) {
                *cell = c;
            }
            Shell_NotifyIconW(NIM_ADD, &tray);
            WTSRegisterSessionNotification(window.0, NOTIFY_FOR_THIS_SESSION);
            Ok(Self {
                window,
                tray,
                taskbar_created: RegisterWindowMessageW(w!("TaskbarCreated")),
            })
        }
    }
    pub fn restore_icon(&self) {
        // SAFETY: called when Explorer has restarted and discarded its icons.
        unsafe {
            Shell_NotifyIconW(NIM_ADD, &self.tray);
        }
    }
}
impl Drop for Controller {
    fn drop(&mut self) {
        // SAFETY: the owner is destroyed after its registrations are removed.
        unsafe {
            Shell_NotifyIconW(NIM_DELETE, &self.tray);
            WTSUnRegisterSessionNotification(self.window.0);
        }
    }
}

pub fn outputs() -> Result<Vec<OutputGeometry>, String> {
    unsafe extern "system" fn collect(
        monitor: HMONITOR,
        _dc: HDC,
        _bounds: *mut RECT,
        param: LPARAM,
    ) -> i32 {
        let mut info = MONITORINFOEXW::default();
        info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
        // SAFETY: lParam points to the caller's local vector, enumeration is synchronous.
        unsafe {
            if GetMonitorInfoW(monitor, &mut info.monitorInfo) == 0 {
                return 1;
            }
            let r = info.monitorInfo.rcMonitor;
            let name = String::from_utf16_lossy(&info.szDevice)
                .trim_end_matches('\0')
                .to_owned();
            let Ok(rect) = Rect::from_xywh(
                r.left.into(),
                r.top.into(),
                f64::from(r.right - r.left),
                f64::from(r.bottom - r.top),
            ) else {
                return 1;
            };
            if let Ok(geometry) = OutputGeometry::new(name, rect) {
                let out = &mut *(param as *mut Vec<OutputGeometry>);
                if info.monitorInfo.dwFlags & MONITORINFOF_PRIMARY != 0 {
                    out.insert(0, geometry);
                } else {
                    out.push(geometry);
                }
            }
        }
        1
    }
    let mut out = Vec::new();
    // SAFETY: out stays valid and exclusively borrowed through the callback.
    unsafe {
        EnumDisplayMonitors(
            null_mut(),
            null(),
            Some(collect),
            std::ptr::addr_of_mut!(out) as isize,
        );
    }
    if out.is_empty() {
        return Err("Windows reported no active display".into());
    }
    Ok(out)
}
pub fn dropped(handle: usize) -> Vec<PathBuf> {
    let mut files = Vec::new();
    // SAFETY: WM_DROPFILES transfers an HDROP which we release exactly once.
    unsafe {
        let drop = handle as HDROP;
        let count = DragQueryFileW(drop, u32::MAX, null_mut(), 0);
        for i in 0..count.min(100) {
            let len = DragQueryFileW(drop, i, null_mut(), 0);
            if len == 0 || len > 32767 {
                continue;
            }
            let mut path = vec![0u16; len as usize + 1];
            if DragQueryFileW(drop, i, path.as_mut_ptr(), len + 1) == len {
                files.push(OsString::from_wide(&path[..len as usize]).into());
            }
        }
        DragFinish(drop);
    }
    files
}
