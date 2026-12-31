//! Let USER32 track focus, submenus, capture and dismissal. Draw only the
//! current pin's tagged items, leaving the notification area menu untouched.
use crate::{app::View, controls};
use rolling_pin_core::{OutputGeometry, PinConstraints};
use rolling_pin_menu::{Action, Page, Painter, ROW, SEPARATOR, WIDTH};
use std::{cell::RefCell, mem::size_of, ptr::null};
use windows_sys::{
    Win32::{
        Foundation::*,
        Graphics::Gdi::*,
        System::{Registry::*, Threading::GetCurrentThreadId},
        UI::{
            Controls::{DRAWITEMSTRUCT, MEASUREITEMSTRUCT, ODS_SELECTED, ODT_MENU},
            HiDpi::*,
            WindowsAndMessaging::*,
        },
    },
    core::w,
};

struct Popup {
    owner: HWND,
    rows: Vec<Option<Action>>,
    steps: Vec<(HMENU, u32, Action)>,
    renderer: Painter,
    dpi: u32,
    dark: bool,
}
thread_local! {static ACTIVE:RefCell<Option<Popup>>=const{RefCell::new(None)};}
const BASE: usize = 0x5240;
struct Menu(HMENU);
impl Drop for Menu {
    fn drop(&mut self) {
        // SAFETY: an attached submenu transfers ownership to the parent.
        unsafe {
            DestroyMenu(self.0);
        }
    }
}

impl Popup {
    fn build(&mut self, page: Page) -> Option<Menu> {
        // SAFETY: InsertMenuItem copies the string. dwItemData is an integer
        // index, never a pointer into the growing vector.
        unsafe {
            let handle = CreatePopupMenu();
            if handle.is_null() {
                return None;
            }
            let menu = Menu(handle);
            let skip = if page == Page::Main { 0 } else { 2 };
            for (position, &item) in page.rows()[skip..].iter().enumerate() {
                let mut text = Vec::new();
                let index = BASE + self.rows.len();
                self.rows.push(item);
                let mut info = MENUITEMINFOW {
                    cbSize: size_of::<MENUITEMINFOW>() as u32,
                    fMask: MIIM_DATA | MIIM_ID | MIIM_FTYPE,
                    fType: MFT_OWNERDRAW,
                    wID: index as u32,
                    dwItemData: index,
                    ..Default::default()
                };
                let mut child = None;
                if let Some(action) = item {
                    if action.keeps_menu_open() {
                        self.steps.push((handle, position as u32, action));
                    }
                    text.extend(action.label().encode_utf16());
                    text.push(0);
                    info.fMask |= MIIM_STRING;
                    info.dwTypeData = text.as_mut_ptr();
                    if let Some(next) = action.page() {
                        let nested = self.build(next)?;
                        info.fMask |= MIIM_SUBMENU;
                        info.hSubMenu = nested.0;
                        child = Some(nested);
                    }
                } else {
                    info.fType |= MFT_SEPARATOR;
                }
                if InsertMenuItemW(handle, u32::MAX, 1, &info) == 0 {
                    return None;
                }
                if let Some(child) = child {
                    std::mem::forget(child);
                }
            }
            Some(menu)
        }
    }
}

struct Adjustments {
    view: View,
    outputs: Vec<OutputGeometry>,
    policy: PinConstraints,
    error: Option<String>,
}
thread_local! {
    static ADJUSTMENTS: RefCell<Option<Adjustments>> = const { RefCell::new(None) };
}

pub(super) fn show(
    view: View,
    outputs: &[OutputGeometry],
    policy: PinConstraints,
) -> (View, Result<Option<Action>, String>) {
    let owner = view.window.0;
    ADJUSTMENTS.set(Some(Adjustments {
        view,
        outputs: outputs.to_vec(),
        policy,
        error: None,
    }));
    let action = track(owner);
    let state = ADJUSTMENTS
        .take()
        .expect("menu owns the pin until tracking ends");
    (state.view, state.error.map_or(Ok(action), Err))
}

// USER32 normally closes the whole menu tree on button-up. Consume only
// releases on a highlighted step in a visible submenu of this thread's pin.
unsafe extern "system" fn filter(code: i32, w: WPARAM, l: LPARAM) -> LRESULT {
    // SAFETY: MSGF_MENU supplies a MSG for the duration of this callback.
    if code == MSGF_MENU as i32 && l != 0 {
        let msg = unsafe { &*(l as *const MSG) };
        if msg.message == WM_LBUTTONUP && step_at(msg.pt).is_some_and(apply_step) {
            return 1;
        }
    }
    // SAFETY: pass unhandled hook arguments through unchanged.
    unsafe { CallNextHookEx(null_mut(), code, w, l) }
}

fn step_at(point: POINT) -> Option<Action> {
    ACTIVE.with(|slot| {
        let guard = slot.try_borrow().ok()?;
        let popup = guard.as_ref()?;
        popup.steps.iter().find_map(|&(menu, index, action)| {
            // SAFETY: all submenu handles belong to the tracked menu.
            unsafe {
                let state = GetMenuState(menu, index, MF_BYPOSITION);
                let mut rect = RECT::default();
                (state != u32::MAX
                    && state & MF_HILITE != 0
                    && GetMenuItemRect(null_mut(), menu, index, &mut rect) != 0
                    && PtInRect(&rect, point) != 0)
                    .then_some(action)
            }
        })
    })
}

fn apply_step(action: Action) -> bool {
    // Keep the painter independently accessible during synchronous redraws.
    ADJUSTMENTS.with(|slot| {
        let Ok(mut guard) = slot.try_borrow_mut() else {
            return false;
        };
        let Some(state) = guard.as_mut() else {
            return false;
        };
        let msg = controls::menu_action(state.view.window.0, action);
        if let Err(error) = controls::event(&mut state.view, &msg, &state.outputs, state.policy) {
            state.error = Some(error);
            // SAFETY: the filter runs inside this thread's menu loop.
            unsafe {
                EndMenu();
            }
        }
        true
    })
}

fn track(owner: HWND) -> Option<Action> {
    let mut pos = POINT::default();
    let mut light = 1u32;
    let mut dpi = 96;
    // SAFETY: all output arguments point to live storage, DPI falls back
    // to the owner's when the monitor cannot be queried.
    unsafe {
        if GetCursorPos(&mut pos) == 0 {
            return None;
        }
        let mut y = 96;
        if GetDpiForMonitor(
            MonitorFromPoint(pos, MONITOR_DEFAULTTONEAREST),
            MDT_EFFECTIVE_DPI,
            &mut dpi,
            &mut y,
        ) != 0
        {
            dpi = GetDpiForWindow(owner).max(96);
        }
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
            w!("AppsUseLightTheme"),
            RRF_RT_REG_DWORD,
            null_mut(),
            (&raw mut light).cast(),
            &mut 4,
        );
    }
    let mut popup = Popup {
        owner,
        rows: vec![],
        steps: vec![],
        renderer: Painter::default(),
        dpi,
        dark: light == 0,
    };
    let menu = popup.build(Page::Main)?;
    ACTIVE.set(Some(popup));
    // SAFETY: the synchronous menu pump owns no Rust borrows. Only the
    // window procedure above can access the thread-local painter during it.
    let id = unsafe {
        SetForegroundWindow(owner);
        let hook = SetWindowsHookExW(WH_MSGFILTER, Some(filter), null_mut(), GetCurrentThreadId());
        let id = TrackPopupMenu(
            menu.0,
            TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_NONOTIFY,
            pos.x,
            pos.y,
            0,
            owner,
            null(),
        );
        if !hook.is_null() {
            UnhookWindowsHookEx(hook);
        }
        PostMessageW(owner, WM_NULL, 0, 0);
        id as usize
    };
    let active = ACTIVE.take()?;
    *active.rows.get(id.checked_sub(BASE)?)?
}
use std::ptr::null_mut;

pub(super) unsafe fn handle(hwnd: HWND, msg: u32, l: LPARAM) -> bool {
    ACTIVE.with(|slot| {
        let Ok(mut guard) = slot.try_borrow_mut() else {
            return false;
        };
        let Some(menu) = guard.as_mut().filter(|m| m.owner == hwnd) else {
            return false;
        };
        // SAFETY: caller dispatches only non-null WM_MEASUREITEM / WM_DRAWITEM
        // for menu items, and the structures are used only during dispatch.
        unsafe {
            if msg == WM_MEASUREITEM {
                let r = &mut *(l as *mut MEASUREITEMSTRUCT);
                if r.CtlType != ODT_MENU {
                    return false;
                }
                let Some(item) = menu.rows.get(r.itemData.wrapping_sub(BASE)) else {
                    return false;
                };
                r.itemWidth = (WIDTH * menu.dpi + 48) / 96;
                r.itemHeight =
                    ((if item.is_some() { ROW } else { SEPARATOR }) * menu.dpi + 48) / 96;
                return true;
            }
            let r = &*(l as *const DRAWITEMSTRUCT);
            if r.CtlType != ODT_MENU {
                return false;
            }
            let Some(&action) = menu.rows.get(r.itemData.wrapping_sub(BASE)) else {
                return false;
            };
            let rc = r.rcItem;
            let w = rc.right.saturating_sub(rc.left);
            let h = rc.bottom.saturating_sub(rc.top);
            if !(1..=4096).contains(&w) || !(1..=512).contains(&h) {
                return false;
            }
            let mut pixels = vec![0; (w * h * 4) as usize];
            let hover = action.filter(|_| r.itemState & ODS_SELECTED != 0);
            if menu
                .renderer
                .paint(
                    &mut pixels,
                    [w as u32, h as u32],
                    &[action],
                    hover,
                    menu.dark,
                    true,
                )
                .is_err()
            {
                return false;
            }
            let info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    biHeight: -h,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB,
                    ..Default::default()
                },
                ..Default::default()
            };
            StretchDIBits(
                r.hDC,
                rc.left,
                rc.top,
                w,
                h,
                0,
                0,
                w,
                h,
                pixels.as_ptr().cast(),
                &info,
                DIB_RGB_COLORS,
                SRCCOPY,
            );
            true
        }
    })
}
