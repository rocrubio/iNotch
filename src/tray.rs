//! Tray icon (with its menu) and the global Ctrl+Alt+Space hotkey.
//!
//! Both live on one hidden top-level window. Events are forwarded to a handler
//! closure installed by the app.

use std::cell::RefCell;

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateBitmap, CreateDIBSection, DeleteObject, GetDC, ReleaseDC, BITMAPINFO, BITMAPINFOHEADER, BI_RGB,
    DIB_RGB_COLORS,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{RegisterHotKey, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, VK_SPACE};
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_SETVERSION, NOTIFYICONDATAW,
    NOTIFYICON_VERSION_4,
};
use windows::Win32::UI::WindowsAndMessaging::*;

const WM_TRAY: u32 = WM_APP + 20;
const HOTKEY_ID: i32 = 1;

const CMD_OPEN: usize = 1;
const CMD_SETTINGS: usize = 2;
const CMD_AUTOSTART: usize = 3;
const CMD_QUIT: usize = 4;

#[derive(Clone, Copy, Debug)]
pub enum TrayEvent {
    Open,
    Settings,
    ToggleAutostart,
    Quit,
    Hotkey,
    DisplayChanged,
    /// AC power plugged in or out, or the battery level changed.
    PowerChanged,
}

pub struct TrayOptions {
    pub autostart_checked: Box<dyn Fn() -> bool>,
}

type Handler = Box<dyn Fn(TrayEvent)>;

thread_local! {
    static HANDLER: RefCell<Option<Handler>> = const { RefCell::new(None) };
    static OPTIONS: RefCell<Option<TrayOptions>> = const { RefCell::new(None) };
    static STATE: RefCell<Option<TrayState>> = const { RefCell::new(None) };
}

struct TrayState {
    hwnd: HWND,
    icon: HICON,
    taskbar_created: u32,
    show_icon: bool,
}

/// Creates the hidden window, registers the hotkey and (optionally) adds the tray icon.
/// Returns false if the hotkey is already taken by another program.
pub fn init(show_icon: bool, options: TrayOptions, handler: impl Fn(TrayEvent) + 'static) -> bool {
    HANDLER.with(|h| *h.borrow_mut() = Some(Box::new(handler)));
    OPTIONS.with(|o| *o.borrow_mut() = Some(options));
    unsafe {
        let instance = GetModuleHandleW(None).unwrap_or_default();
        let class = WNDCLASSW {
            lpfnWndProc: Some(tray_proc),
            hInstance: instance.into(),
            lpszClassName: w!("iNotchTray"),
            ..Default::default()
        };
        RegisterClassW(&class);
        let Ok(hwnd) = CreateWindowExW(
            WS_EX_TOOLWINDOW,
            w!("iNotchTray"),
            w!("iNotch"),
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(instance.into()),
            None,
        ) else {
            return false;
        };
        let taskbar_created = RegisterWindowMessageW(w!("TaskbarCreated"));
        let icon = make_icon();
        STATE.with(|s| {
            *s.borrow_mut() = Some(TrayState {
                hwnd,
                icon,
                taskbar_created,
                show_icon,
            })
        });
        if show_icon {
            add_icon();
        }
        RegisterHotKey(
            Some(hwnd),
            HOTKEY_ID,
            MOD_CONTROL | MOD_ALT | MOD_NOREPEAT,
            VK_SPACE.0 as u32,
        )
        .is_ok()
    }
}

pub fn set_icon_visible(show: bool) {
    let changed = STATE.with(|s| {
        let mut s = s.borrow_mut();
        let Some(state) = s.as_mut() else { return false };
        let changed = state.show_icon != show;
        state.show_icon = show;
        changed
    });
    if changed {
        if show {
            add_icon();
        } else {
            remove_icon();
        }
    }
}

pub fn shutdown() {
    remove_icon();
}

fn icon_data() -> Option<NOTIFYICONDATAW> {
    STATE.with(|s| {
        let s = s.borrow();
        let state = s.as_ref()?;
        let mut data = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: state.hwnd,
            uID: 1,
            uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
            uCallbackMessage: WM_TRAY,
            hIcon: state.icon,
            ..Default::default()
        };
        let tip: Vec<u16> = "iNotch".encode_utf16().collect();
        data.szTip[..tip.len()].copy_from_slice(&tip);
        data.Anonymous.uVersion = NOTIFYICON_VERSION_4;
        Some(data)
    })
}

fn add_icon() {
    if let Some(data) = icon_data() {
        unsafe {
            let _ = Shell_NotifyIconW(NIM_ADD, &data);
            let _ = Shell_NotifyIconW(NIM_SETVERSION, &data);
        }
    }
}

fn remove_icon() {
    if let Some(data) = icon_data() {
        unsafe {
            let _ = Shell_NotifyIconW(NIM_DELETE, &data);
        }
    }
}

fn emit(event: TrayEvent) {
    // Take the handler out while it runs, so it may safely call back into this module.
    let handler = HANDLER.with(|h| h.borrow_mut().take());
    if let Some(handler) = handler {
        handler(event);
        HANDLER.with(|h| {
            let mut slot = h.borrow_mut();
            if slot.is_none() {
                *slot = Some(handler);
            }
        });
    }
}

fn show_menu(hwnd: HWND) {
    let autostart = OPTIONS.with(|o| o.borrow().as_ref().map(|o| (o.autostart_checked)()).unwrap_or(false));
    unsafe {
        let Ok(menu) = CreatePopupMenu() else { return };
        let _ = AppendMenuW(menu, MF_STRING, CMD_OPEN, w!("Open iNotch"));
        let _ = AppendMenuW(menu, MF_STRING, CMD_SETTINGS, w!("Settings…"));
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let flags = if autostart { MF_STRING | MF_CHECKED } else { MF_STRING };
        let _ = AppendMenuW(menu, flags, CMD_AUTOSTART, w!("Start with Windows"));
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(menu, MF_STRING, CMD_QUIT, w!("Quit iNotch"));

        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        // Required so the menu closes when clicking elsewhere.
        let _ = SetForegroundWindow(hwnd);
        let cmd = TrackPopupMenu(
            menu,
            TPM_RIGHTBUTTON | TPM_RETURNCMD | TPM_NONOTIFY | TPM_BOTTOMALIGN,
            pt.x,
            pt.y,
            None,
            hwnd,
            None,
        );
        let _ = DestroyMenu(menu);
        match cmd.0 as usize {
            CMD_OPEN => emit(TrayEvent::Open),
            CMD_SETTINGS => emit(TrayEvent::Settings),
            CMD_AUTOSTART => emit(TrayEvent::ToggleAutostart),
            CMD_QUIT => emit(TrayEvent::Quit),
            _ => {}
        }
    }
}

unsafe extern "system" fn tray_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let taskbar_created = STATE.with(|s| s.borrow().as_ref().map(|s| (s.taskbar_created, s.show_icon)));
    if let Some((created, show)) = taskbar_created {
        if msg == created && created != 0 {
            // Explorer restarted: the icon must be added again.
            if show {
                add_icon();
            }
            return LRESULT(0);
        }
    }
    match msg {
        WM_POWERBROADCAST if wparam.0 == PBT_APMPOWERSTATUSCHANGE as usize => {
            emit(TrayEvent::PowerChanged);
            LRESULT(1)
        }
        WM_DISPLAYCHANGE => {
            emit(TrayEvent::DisplayChanged);
            LRESULT(0)
        }
        WM_HOTKEY if wparam.0 as i32 == HOTKEY_ID => {
            emit(TrayEvent::Hotkey);
            LRESULT(0)
        }
        WM_TRAY => {
            // NOTIFYICON_VERSION_4: the event is in the low word of lparam.
            match (lparam.0 & 0xffff) as u32 {
                WM_LBUTTONUP | NIN_SELECT_U32 | NIN_KEYSELECT_U32 => emit(TrayEvent::Open),
                WM_RBUTTONUP | WM_CONTEXTMENU => show_menu(hwnd),
                _ => {}
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

// NIN_SELECT = WM_USER + 0, NIN_KEYSELECT = NIN_SELECT | 1.
const NIN_SELECT_U32: u32 = WM_USER;
const NIN_KEYSELECT_U32: u32 = WM_USER | 1;

/// Draws the tray icon at runtime (no icon files needed): a white screen outline with
/// a filled notch at the top, with a dark rim so it reads on light and dark taskbars.
fn make_icon() -> HICON {
    let size = unsafe { GetSystemMetrics(SM_CXSMICON) }.max(16) as usize;
    let s = size as f32 / 16.0;
    let mut pixels = vec![0u32; size * size];

    // Signed distance to a rounded box centred at (cx, cy) with half-extent (hw, hh).
    let rbox = |px: f32, py: f32, cx: f32, cy: f32, hw: f32, hh: f32, r: f32| -> f32 {
        let qx = (px - cx).abs() - hw + r;
        let qy = (py - cy).abs() - hh + r;
        let outside = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt();
        outside + qx.max(qy).min(0.0) - r
    };
    for y in 0..size {
        for x in 0..size {
            let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
            let c = size as f32 / 2.0;
            // Screen outline: ring between the outer and inner rounded boxes.
            let outer = rbox(px, py, c, c + 0.5 * s, 7.5 * s, 6.0 * s, 2.5 * s);
            let ring = outer.max(-(outer + 1.6 * s));
            // Notch: hangs from the top edge of the screen outline.
            let notch = rbox(px, py, c, 3.2 * s, 3.2 * s, 1.8 * s, 1.0 * s);
            let shape = ring.min(notch);
            let white = (0.5 - shape).clamp(0.0, 1.0);
            let rim = (0.5 - (shape - 0.9 * s)).clamp(0.0, 1.0);
            // Composite: white shape over a dark rim.
            let a = white + rim * (1.0 - white) * 0.55;
            let v = if a > 0.0 { white / a } else { 0.0 };
            let alpha = (a * 255.0).round() as u32;
            let level = (v * a * 255.0).round() as u32; // premultiplied
            pixels[y * size + x] = (alpha << 24) | (level << 16) | (level << 8) | level;
        }
    }

    unsafe {
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: size as i32,
                biHeight: -(size as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let screen = GetDC(None);
        let mut bits = std::ptr::null_mut();
        let color = CreateDIBSection(Some(screen), &info, DIB_RGB_COLORS, &mut bits, None, 0);
        ReleaseDC(None, screen);
        let Ok(color) = color else { return HICON::default() };
        std::ptr::copy_nonoverlapping(pixels.as_ptr(), bits.cast::<u32>(), pixels.len());
        let mask = CreateBitmap(size as i32, size as i32, 1, 1, None);
        let info = ICONINFO {
            fIcon: true.into(),
            xHotspot: 0,
            yHotspot: 0,
            hbmMask: mask,
            hbmColor: color,
        };
        let icon = CreateIconIndirect(&info).unwrap_or_default();
        let _ = DeleteObject(color.into());
        let _ = DeleteObject(mask.into());
        icon
    }
}
