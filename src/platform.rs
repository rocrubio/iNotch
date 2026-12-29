//! Minimal Win32 platform for Slint.
//!
//! Every window is a plain Win32 window that Slint's *software* renderer draws into
//! (no GPU context, no WebView: this is what keeps RAM low).
//!
//! * [`Kind::Overlay`] windows are per-pixel-alpha layered windows presented with
//!   `UpdateLayeredWindow`. Fully transparent pixels let clicks through, so the
//!   notch window needs no extra hit-testing to be click-through around the notch.
//! * [`Kind::Normal`] windows are ordinary resizable windows without the Windows
//!   title bar (the Settings window, which draws its own): they keep the sizing
//!   frame's behaviour (snap, shadow, animations) while the client area covers it.
//!
//! The event loop only wakes for messages, Slint timers or running animations.
//! While an animation runs, frames are paced to the compositor with `DwmFlush`.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::{Rc, Weak};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use slint::platform::software_renderer::{PremultipliedRgbaColor, RepaintBufferType, SoftwareRenderer, TargetPixel};
use slint::platform::{
    Clipboard, EventLoopProxy, Key, Platform, PlatformError, PointerEventButton, WindowAdapter, WindowEvent,
    WindowProperties,
};
use slint::{
    EventLoopError, LogicalPosition, LogicalSize, PhysicalPosition, PhysicalSize, SharedString, Window, WindowPosition,
    WindowSize,
};

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HANDLE, HGLOBAL, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DwmExtendFrameIntoClientArea, DwmFlush, DwmSetWindowAttribute, DWMWA_USE_IMMERSIVE_DARK_MODE,
    DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DWM_WINDOW_CORNER_PREFERENCE,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, EndPaint, GetDC, GetMonitorInfoW,
    MonitorFromWindow, ReleaseDC, ScreenToClient, SelectObject, AC_SRC_ALPHA, AC_SRC_OVER, BITMAPINFO,
    BITMAPINFOHEADER, BI_RGB, BLENDFUNCTION, DIB_RGB_COLORS, HBITMAP, HDC, HGDIOBJ, MONITORINFO,
    MONITOR_DEFAULTTONEAREST, PAINTSTRUCT, SRCCOPY,
};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard, SetClipboardData,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::System::Ole::CF_UNICODETEXT;
use windows::Win32::UI::Controls::MARGINS;
use windows::Win32::UI::HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, ReleaseCapture, SetCapture, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT, VIRTUAL_KEY, VK_BACK,
    VK_CONTROL, VK_DELETE, VK_DOWN, VK_END, VK_ESCAPE, VK_HOME, VK_LEFT, VK_MENU, VK_NEXT, VK_PRIOR, VK_RETURN,
    VK_RIGHT, VK_SHIFT, VK_TAB, VK_UP,
};
use windows::Win32::UI::Shell::{
    SHAppBarMessage, ABE_BOTTOM, ABE_LEFT, ABE_RIGHT, ABE_TOP, ABM_GETAUTOHIDEBAREX, APPBARDATA,
};
use windows::Win32::UI::WindowsAndMessaging::*;

const WM_APP_WAKE: u32 = WM_APP + 1;
const WM_MOUSELEAVE: u32 = 0x02A3;
const INFINITE: u32 = u32::MAX;
// installer/iNotch.iss relies on this value, the "iNotchWake" class and main.rs's mutex name to ask iNotch to quit.
const WM_APP_QUIT: u32 = WM_APP + 2;

// The frameless window's resize zones, in logical pixels.
const RESIZE_EDGE: f32 = 6.0;
const RESIZE_CORNER: f32 = 12.0;

/// What the app is told about one of its windows.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum WindowChange {
    Active(bool),
    Maximized(bool),
    /// Windows switched between light and dark (or another system setting changed).
    Settings,
    /// The display scale changed.
    Scale,
}

type Listener = Rc<dyn Fn(WindowChange)>;
/// Whether the point (logical pixels) of the window drags it, like a title bar.
type Caption = Rc<dyn Fn(f32, f32) -> bool>;

/// Which kind of Win32 window the next Slint component gets.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Overlay,
    Normal,
}

thread_local! {
    static NEXT_KIND: Cell<Kind> = const { Cell::new(Kind::Normal) };
    static WINDOWS: RefCell<Vec<Weak<Win32Window>>> = const { RefCell::new(Vec::new()) };
    static QUIT: Cell<bool> = const { Cell::new(false) };
}

type Job = Box<dyn FnOnce() + Send>;
static JOBS: Mutex<VecDeque<Job>> = Mutex::new(VecDeque::new());
static WAKE_HWND: OnceLock<isize> = OnceLock::new();

/// Creates Slint components inside `f` as windows of `kind`.
pub fn with_kind<T>(kind: Kind, f: impl FnOnce() -> T) -> T {
    NEXT_KIND.with(|k| k.set(kind));
    let result = f();
    NEXT_KIND.with(|k| k.set(Kind::Normal));
    result
}

/// Tells DWM whether the window is dark (its border and shadow).
pub fn set_dark_frame(window: &Window, dark: bool) {
    if let Some(hwnd) = hwnd_of(window) {
        let value = windows::core::BOOL::from(dark);
        unsafe {
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_USE_IMMERSIVE_DARK_MODE,
                (&value as *const windows::core::BOOL).cast(),
                std::mem::size_of::<windows::core::BOOL>() as u32,
            );
        }
    }
}

/// Calls `listener` when something about the window changes.
pub fn on_window_change(window: &Window, listener: impl Fn(WindowChange) + 'static) {
    if let Some(w) = adapter_of(window) {
        *w.listener.borrow_mut() = Some(Rc::new(listener));
    }
}

/// Sets the part of a frameless window that acts as its title bar.
pub fn set_caption(window: &Window, caption: impl Fn(f32, f32) -> bool + 'static) {
    if let Some(w) = adapter_of(window) {
        *w.caption.borrow_mut() = Some(Rc::new(caption));
    }
}

/// Brings a shown window to the front, restoring it if minimised.
pub fn bring_to_front(window: &Window) {
    if let Some(hwnd) = hwnd_of(window) {
        unsafe {
            if IsIconic(hwnd).as_bool() {
                let _ = ShowWindow(hwnd, SW_RESTORE);
            }
            let _ = SetForegroundWindow(hwnd);
        }
    }
}

pub fn minimize(window: &Window) {
    if let Some(hwnd) = hwnd_of(window) {
        unsafe {
            let _ = ShowWindow(hwnd, SW_MINIMIZE);
        }
    }
}

pub fn toggle_maximized(window: &Window) {
    if let Some(hwnd) = hwnd_of(window) {
        unsafe {
            let cmd = if IsZoomed(hwnd).as_bool() {
                SW_RESTORE
            } else {
                SW_MAXIMIZE
            };
            let _ = ShowWindow(hwnd, cmd);
        }
    }
}

/// Asks the window to close, as Alt+F4 does.
pub fn close(window: &Window) {
    if let Some(hwnd) = hwnd_of(window) {
        unsafe {
            let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
    }
}

fn adapter_of(window: &Window) -> Option<Rc<Win32Window>> {
    WINDOWS.with(|list| {
        list.borrow()
            .iter()
            .filter_map(Weak::upgrade)
            .find(|w| std::ptr::eq(&w.window, window))
    })
}

/// Returns the HWND of a Slint window created by this platform.
pub fn hwnd_of(window: &Window) -> Option<HWND> {
    adapter_of(window).map(|w| w.hwnd.get())
}

// ---------------------------------------------------------------------------
// Pixel type: premultiplied BGRA, the exact layout of a 32-bit top-down DIB.
// Slint renders straight into the DIB section, so there is no extra copy.
// ---------------------------------------------------------------------------

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Bgra {
    b: u8,
    g: u8,
    r: u8,
    a: u8,
}

impl TargetPixel for Bgra {
    fn blend(&mut self, c: PremultipliedRgbaColor) {
        let inv = 255 - c.alpha as u16;
        let mix = |dst: u8, src: u8| -> u8 { (src as u16 + (dst as u16 * inv + 127) / 255).min(255) as u8 };
        self.r = mix(self.r, c.red);
        self.g = mix(self.g, c.green);
        self.b = mix(self.b, c.blue);
        self.a = mix(self.a, c.alpha);
    }

    fn from_rgb(r: u8, g: u8, b: u8) -> Self {
        Bgra { b, g, r, a: 255 }
    }

    fn background() -> Self {
        Bgra::default()
    }
}

/// A 32-bit DIB section selected into a memory DC.
struct Surface {
    dc: HDC,
    bitmap: HBITMAP,
    old: HGDIOBJ,
    bits: *mut Bgra,
    width: u32,
    height: u32,
}

impl Surface {
    fn new(width: u32, height: u32) -> Option<Surface> {
        if width == 0 || height == 0 {
            return None;
        }
        unsafe {
            let dc = CreateCompatibleDC(None);
            let info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: width as i32,
                    biHeight: -(height as i32), // top-down
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits = std::ptr::null_mut();
            let Ok(bitmap) = CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0) else {
                let _ = DeleteDC(dc);
                return None;
            };
            let old = SelectObject(dc, bitmap.into());
            Some(Surface {
                dc,
                bitmap,
                old,
                bits: bits.cast(),
                width,
                height,
            })
        }
    }

    fn pixels(&mut self) -> &mut [Bgra] {
        // SAFETY: the DIB section owns width*height 32-bit pixels for the lifetime of `self`.
        unsafe { std::slice::from_raw_parts_mut(self.bits, (self.width * self.height) as usize) }
    }
}

impl Drop for Surface {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.old);
            let _ = DeleteObject(self.bitmap.into());
            let _ = DeleteDC(self.dc);
        }
    }
}

// ---------------------------------------------------------------------------
// Window adapter
// ---------------------------------------------------------------------------

pub struct Win32Window {
    window: Window,
    renderer: SoftwareRenderer,
    kind: Kind,
    hwnd: Cell<HWND>,
    /// The window's client size.
    size: Cell<PhysicalSize>,
    /// The size Slint was last told, in logical pixels, and the scale then.
    logical: Cell<LogicalSize>,
    synced_scale: Cell<f32>,
    /// Smallest client size, in logical pixels (the component's `min-width`/`-height`).
    min_size: Cell<LogicalSize>,
    listener: RefCell<Option<Listener>>,
    caption: RefCell<Option<Caption>>,
    position: Cell<PhysicalPosition>,
    scale: Cell<f32>,
    visible: Cell<bool>,
    needs_redraw: Cell<bool>,
    tracking_mouse: Cell<bool>,
    surface: RefCell<Option<Surface>>,
    pending_surrogate: Cell<u16>,
}

impl Win32Window {
    fn new(kind: Kind) -> Result<Rc<Win32Window>, PlatformError> {
        let this = Rc::new_cyclic(|weak: &Weak<Win32Window>| Win32Window {
            window: Window::new(weak.clone() as Weak<dyn WindowAdapter>),
            renderer: SoftwareRenderer::new_with_repaint_buffer_type(RepaintBufferType::ReusedBuffer),
            kind,
            hwnd: Cell::new(HWND::default()),
            size: Cell::new(PhysicalSize::new(0, 0)),
            logical: Cell::new(LogicalSize::new(0.0, 0.0)),
            synced_scale: Cell::new(1.0),
            min_size: Cell::new(LogicalSize::new(0.0, 0.0)),
            listener: RefCell::new(None),
            caption: RefCell::new(None),
            position: Cell::new(PhysicalPosition::new(0, 0)),
            scale: Cell::new(1.0),
            visible: Cell::new(false),
            needs_redraw: Cell::new(true),
            tracking_mouse: Cell::new(false),
            surface: RefCell::new(None),
            pending_surrogate: Cell::new(0),
        });

        let hwnd = unsafe {
            let instance = GetModuleHandleW(None).map_err(|e| PlatformError::Other(e.to_string()))?;
            let (class, ex_style, style) = match kind {
                Kind::Overlay => (
                    w!("iNotchOverlay"),
                    WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                    WS_POPUP,
                ),
                Kind::Normal => (w!("iNotchWindow"), WINDOW_EX_STYLE(0), WS_OVERLAPPEDWINDOW),
            };
            register_class(class);
            let (width, height) = if kind == Kind::Normal {
                (CW_USEDEFAULT, CW_USEDEFAULT)
            } else {
                (1, 1)
            };
            CreateWindowExW(
                ex_style,
                class,
                w!("iNotch"),
                style,
                if kind == Kind::Normal { CW_USEDEFAULT } else { 0 },
                if kind == Kind::Normal { CW_USEDEFAULT } else { 0 },
                width,
                height,
                None,
                None,
                Some(instance.into()),
                None,
            )
            .map_err(|e| PlatformError::Other(e.to_string()))?
        };
        this.hwnd.set(hwnd);
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, Rc::as_ptr(&this) as isize);
        }
        WINDOWS.with(|list| list.borrow_mut().push(Rc::downgrade(&this)));

        let scale = unsafe { GetDpiForWindow(hwnd) } as f32 / 96.0;
        this.scale.set(if scale > 0.0 { scale } else { 1.0 });
        this.window.dispatch_event(WindowEvent::ScaleFactorChanged {
            scale_factor: this.scale.get(),
        });
        if kind == Kind::Normal {
            this.remove_frame();
        }
        Ok(this)
    }

    fn logical(&self, x: i32, y: i32) -> LogicalPosition {
        let s = self.scale.get();
        LogicalPosition::new(x as f32 / s, y as f32 / s)
    }

    /// Keeps Slint's size in step with the window's size and scale.
    fn resized(&self, size: PhysicalSize) {
        let s = self.scale.get();
        if size == self.size.get() && s == self.synced_scale.get() {
            return;
        }
        self.size.set(size);
        self.synced_scale.set(s);
        let logical = LogicalSize::new(size.width as f32 / s, size.height as f32 / s);
        self.logical.set(logical);
        self.window.dispatch_event(WindowEvent::Resized { size: logical });
        self.needs_redraw.set(true);
    }

    /// Frameless: the client area covers the frame, with rounded corners and a shadow.
    fn remove_frame(&self) {
        let hwnd = self.hwnd.get();
        unsafe {
            let round = DWMWCP_ROUND;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                (&round as *const DWM_WINDOW_CORNER_PREFERENCE).cast(),
                std::mem::size_of_val(&round) as u32,
            );
            // One pixel of DWM frame under the client area keeps the shadow.
            let margins = MARGINS {
                cxLeftWidth: 0,
                cxRightWidth: 0,
                cyTopHeight: 1,
                cyBottomHeight: 0,
            };
            let _ = DwmExtendFrameIntoClientArea(hwnd, &margins);
            // Sends WM_NCCALCSIZE again, now that it reaches `handle`.
            let _ = SetWindowPos(
                hwnd,
                None,
                0,
                0,
                0,
                0,
                SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    }

    fn notify(&self, change: WindowChange) {
        let listener = self.listener.borrow().clone();
        if let Some(listener) = listener {
            listener(change);
        }
    }

    /// Renders and presents if something changed. Returns nothing; cheap when idle.
    fn draw(&self) {
        if !self.visible.get() || !self.needs_redraw.replace(false) {
            return;
        }
        let size = buffer_size(self.size.get(), self.logical.get(), self.window.scale_factor());
        let mut slot = self.surface.borrow_mut();
        let stale = slot
            .as_ref()
            .is_none_or(|s| s.width != size.width || s.height != size.height);
        if stale {
            *slot = Surface::new(size.width, size.height);
            // A new buffer is empty, so Slint's cache of what it already holds
            // must go: every item is then drawn again. The cache is only cleared
            // when the type changes, hence away and back.
            self.renderer.set_repaint_buffer_type(RepaintBufferType::NewBuffer);
            self.renderer.set_repaint_buffer_type(RepaintBufferType::ReusedBuffer);
        }
        let Some(surface) = slot.as_mut() else { return };
        let width = surface.width as usize;
        let region = self.renderer.render(surface.pixels(), width);
        let (origin, extent) = (region.bounding_box_origin(), region.bounding_box_size());
        if extent.width == 0 || extent.height == 0 {
            return;
        }

        let hwnd = self.hwnd.get();
        unsafe {
            match self.kind {
                Kind::Overlay => {
                    let pos = self.position.get();
                    let screen = GetDC(None);
                    let blend = BLENDFUNCTION {
                        BlendOp: AC_SRC_OVER as u8,
                        BlendFlags: 0,
                        SourceConstantAlpha: 255,
                        AlphaFormat: AC_SRC_ALPHA as u8,
                    };
                    let dst = POINT { x: pos.x, y: pos.y };
                    let size = SIZE {
                        cx: surface.width as i32,
                        cy: surface.height as i32,
                    };
                    let src = POINT { x: 0, y: 0 };
                    // Only the changed rectangle is pushed to the compositor
                    // (small live-activity updates stay cheap).
                    let dirty = RECT {
                        left: origin.x,
                        top: origin.y,
                        right: origin.x + extent.width as i32,
                        bottom: origin.y + extent.height as i32,
                    };
                    let info = UPDATELAYEREDWINDOWINFO {
                        cbSize: std::mem::size_of::<UPDATELAYEREDWINDOWINFO>() as u32,
                        hdcDst: screen,
                        pptDst: &dst,
                        psize: &size,
                        hdcSrc: surface.dc,
                        pptSrc: &src,
                        crKey: COLORREF(0),
                        pblend: &blend,
                        dwFlags: ULW_ALPHA,
                        prcDirty: &dirty,
                    };
                    if !UpdateLayeredWindowIndirect(hwnd, &info).as_bool() {
                        // Some systems reject a dirty rect: fall back to a full update.
                        let _ = UpdateLayeredWindow(
                            hwnd,
                            Some(screen),
                            Some(&dst),
                            Some(&size),
                            Some(surface.dc),
                            Some(&src),
                            COLORREF(0),
                            Some(&blend),
                            ULW_ALPHA,
                        );
                    }
                    ReleaseDC(None, screen);
                }
                Kind::Normal => {
                    let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), None, false);
                }
            }
        }
    }

    fn paint(&self) {
        let hwnd = self.hwnd.get();
        unsafe {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut ps);
            if let Ok(slot) = self.surface.try_borrow() {
                if let Some(s) = slot.as_ref() {
                    let _ = BitBlt(hdc, 0, 0, s.width as i32, s.height as i32, Some(s.dc), 0, 0, SRCCOPY);
                }
            }
            let _ = EndPaint(hwnd, &ps);
        }
    }

    fn handle(&self, msg: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
        let hwnd = self.hwnd.get();
        let point = || {
            let x = (lparam.0 & 0xffff) as i16 as i32;
            let y = ((lparam.0 >> 16) & 0xffff) as i16 as i32;
            self.logical(x, y)
        };
        match msg {
            // Frameless: the whole window is client area (a maximised one hangs
            // over the screen's edges by the frame, which is taken off again).
            WM_NCCALCSIZE if self.kind == Kind::Normal && wparam.0 != 0 => {
                let params = unsafe { &mut *(lparam.0 as *mut NCCALCSIZE_PARAMS) };
                if unsafe { IsZoomed(hwnd) }.as_bool() {
                    inset_maximized(hwnd, &mut params.rgrc[0]);
                }
                Some(LRESULT(0))
            }
            // -1: don't paint the frame Windows thinks is there.
            WM_NCACTIVATE if self.kind == Kind::Normal => {
                Some(unsafe { DefWindowProcW(hwnd, msg, wparam, LPARAM(-1)) })
            }
            WM_NCHITTEST if self.kind == Kind::Normal => {
                let mut pt = POINT {
                    x: (lparam.0 & 0xffff) as i16 as i32,
                    y: ((lparam.0 >> 16) & 0xffff) as i16 as i32,
                };
                unsafe {
                    let _ = ScreenToClient(hwnd, &mut pt);
                }
                let size = self.size.get();
                if pt.x < 0 || pt.y < 0 || pt.x >= size.width as i32 || pt.y >= size.height as i32 {
                    return None;
                }
                let p = self.logical(pt.x, pt.y);
                let logical = self.logical.get();
                let maximized = unsafe { IsZoomed(hwnd) }.as_bool();
                if let Some(edge) = (!maximized)
                    .then(|| resize_hit(p.x, p.y, logical.width, logical.height))
                    .flatten()
                {
                    return Some(LRESULT(edge as isize));
                }
                let caption = self.caption.borrow().clone();
                let hit = if caption.is_some_and(|drags| drags(p.x, p.y)) {
                    HTCAPTION
                } else {
                    HTCLIENT
                };
                Some(LRESULT(hit as isize))
            }
            WM_GETMINMAXINFO if self.kind == Kind::Normal => {
                let info = unsafe { &mut *(lparam.0 as *mut MINMAXINFO) };
                let (min, scale) = (self.min_size.get(), self.scale.get());
                let (mut x, mut y) = ((min.width * scale).round() as i32, (min.height * scale).round() as i32);
                // On a small screen at a high scale, the work area is the limit.
                let mut monitor = MONITORINFO {
                    cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                    ..Default::default()
                };
                if unsafe { GetMonitorInfoW(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST), &mut monitor) }.as_bool()
                {
                    x = x.min(monitor.rcWork.right - monitor.rcWork.left);
                    y = y.min(monitor.rcWork.bottom - monitor.rcWork.top);
                }
                info.ptMinTrackSize = POINT { x, y };
                Some(LRESULT(0))
            }
            WM_SETTINGCHANGE if self.kind == Kind::Normal => {
                self.notify(WindowChange::Settings);
                None
            }
            WM_MOUSEMOVE => {
                if !self.tracking_mouse.get() {
                    let mut tme = TRACKMOUSEEVENT {
                        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: hwnd,
                        dwHoverTime: 0,
                    };
                    unsafe {
                        let _ = TrackMouseEvent(&mut tme);
                    }
                    self.tracking_mouse.set(true);
                }
                self.window
                    .dispatch_event(WindowEvent::PointerMoved { position: point() });
                Some(LRESULT(0))
            }
            WM_MOUSELEAVE => {
                self.tracking_mouse.set(false);
                self.window.dispatch_event(WindowEvent::PointerExited);
                Some(LRESULT(0))
            }
            WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN => {
                unsafe { SetCapture(hwnd) };
                let button = button_of(msg);
                self.window.dispatch_event(WindowEvent::PointerPressed {
                    position: point(),
                    button,
                });
                Some(LRESULT(0))
            }
            WM_LBUTTONUP | WM_RBUTTONUP | WM_MBUTTONUP => {
                unsafe {
                    let _ = ReleaseCapture();
                }
                let button = button_of(msg);
                self.window.dispatch_event(WindowEvent::PointerReleased {
                    position: point(),
                    button,
                });
                Some(LRESULT(0))
            }
            WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
                let mut pt = POINT {
                    x: (lparam.0 & 0xffff) as i16 as i32,
                    y: ((lparam.0 >> 16) & 0xffff) as i16 as i32,
                };
                unsafe {
                    let _ = ScreenToClient(hwnd, &mut pt);
                }
                let delta = ((wparam.0 >> 16) & 0xffff) as i16 as f32 / 120.0 * 48.0;
                let (delta_x, delta_y) = if msg == WM_MOUSEWHEEL {
                    (0.0, delta)
                } else {
                    (-delta, 0.0)
                };
                self.window.dispatch_event(WindowEvent::PointerScrolled {
                    position: self.logical(pt.x, pt.y),
                    delta_x,
                    delta_y,
                });
                Some(LRESULT(0))
            }
            WM_KEYDOWN | WM_SYSKEYDOWN | WM_KEYUP | WM_SYSKEYUP => {
                let pressed = msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN;
                let vk = VIRTUAL_KEY(wparam.0 as u16);
                let text: Option<SharedString> = special_key(vk).map(Into::into).or_else(|| {
                    // Ctrl+letter shortcuts (copy, paste, select all…): WM_CHAR only gives a control code.
                    let ctrl = unsafe { GetKeyState(VK_CONTROL.0 as i32) } < 0;
                    (ctrl && (0x41..=0x5A).contains(&vk.0))
                        .then(|| SharedString::from(((vk.0 as u8) as char).to_ascii_lowercase().to_string()))
                });
                if let Some(text) = text {
                    let event = if pressed {
                        WindowEvent::KeyPressed { text }
                    } else {
                        WindowEvent::KeyReleased { text }
                    };
                    self.window.dispatch_event(event);
                }
                // Let Alt combinations reach DefWindowProc (Alt+F4, system menu).
                if msg == WM_SYSKEYDOWN || msg == WM_SYSKEYUP {
                    None
                } else {
                    Some(LRESULT(0))
                }
            }
            WM_CHAR => {
                let unit = wparam.0 as u16;
                let ch = if (0xD800..0xDC00).contains(&unit) {
                    self.pending_surrogate.set(unit);
                    return Some(LRESULT(0));
                } else if (0xDC00..0xE000).contains(&unit) {
                    let high = self.pending_surrogate.replace(0);
                    char::decode_utf16([high, unit]).next().and_then(Result::ok)
                } else {
                    char::from_u32(unit as u32)
                };
                if let Some(ch) = ch.filter(|c| !c.is_control()) {
                    let text = SharedString::from(ch.to_string());
                    self.window
                        .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
                    self.window.dispatch_event(WindowEvent::KeyReleased { text });
                }
                Some(LRESULT(0))
            }
            WM_ACTIVATE => {
                let active = (wparam.0 & 0xffff) as u32 != WA_INACTIVE;
                self.window.dispatch_event(WindowEvent::WindowActiveChanged(active));
                self.notify(WindowChange::Active(active));
                None
            }
            WM_MOUSEACTIVATE if self.kind == Kind::Overlay => Some(LRESULT(MA_NOACTIVATE as isize)),
            WM_CLOSE => {
                self.window.dispatch_event(WindowEvent::CloseRequested);
                Some(LRESULT(0))
            }
            WM_SIZE if self.kind == Kind::Normal => {
                let width = (lparam.0 & 0xffff) as u32;
                let height = ((lparam.0 >> 16) & 0xffff) as u32;
                if width > 0 && height > 0 {
                    self.resized(PhysicalSize::new(width, height));
                    self.notify(WindowChange::Maximized(wparam.0 == SIZE_MAXIMIZED as usize));
                    // Draw here too: the event loop waits while Windows resizes.
                    self.draw();
                }
                None
            }
            WM_MOVE => {
                let x = (lparam.0 & 0xffff) as i16 as i32;
                let y = ((lparam.0 >> 16) & 0xffff) as i16 as i32;
                if self.kind == Kind::Normal {
                    self.position.set(PhysicalPosition::new(x, y));
                }
                None
            }
            WM_DPICHANGED => {
                let dpi = (wparam.0 & 0xffff) as f32;
                self.scale.set(dpi / 96.0);
                self.window.dispatch_event(WindowEvent::ScaleFactorChanged {
                    scale_factor: dpi / 96.0,
                });
                if self.kind == Kind::Overlay {
                    // Same logical size, so the window and buffer grow or shrink.
                    let size = self.logical.get().to_physical(dpi / 96.0);
                    self.resized(size);
                } else {
                    let rect = unsafe { &*(lparam.0 as *const RECT) };
                    unsafe {
                        let _ = SetWindowPos(
                            hwnd,
                            None,
                            rect.left,
                            rect.top,
                            rect.right - rect.left,
                            rect.bottom - rect.top,
                            SWP_NOZORDER | SWP_NOACTIVATE,
                        );
                    }
                    // Even if the size in pixels stayed, the logical one changed.
                    self.resized(self.size.get());
                }
                self.needs_redraw.set(true);
                self.notify(WindowChange::Scale);
                Some(LRESULT(0))
            }
            WM_PAINT if self.kind == Kind::Normal => {
                self.paint();
                Some(LRESULT(0))
            }
            WM_ERASEBKGND => Some(LRESULT(1)),
            _ => None,
        }
    }
}

/// The buffer Slint can render into: it draws its own idea of the window's size
/// (logical size times scale), which must fit even while the window's size is
/// still catching up.
fn buffer_size(window: PhysicalSize, logical: LogicalSize, scale: f32) -> PhysicalSize {
    let pixels = |v: f32| (v * scale - 0.01).ceil().max(0.0) as u32;
    PhysicalSize::new(
        window.width.max(pixels(logical.width)),
        window.height.max(pixels(logical.height)),
    )
}

/// The resize zone at (x, y) of a window of `width` x `height`, in logical pixels.
fn resize_hit(x: f32, y: f32, width: f32, height: f32) -> Option<u32> {
    let near = |v: f32, max: f32, zone: f32| {
        if v < zone {
            -1
        } else if v >= max - zone {
            1
        } else {
            0
        }
    };
    let (edge_x, edge_y) = (near(x, width, RESIZE_EDGE), near(y, height, RESIZE_EDGE));
    if edge_x == 0 && edge_y == 0 {
        return None;
    }
    // Near a corner, an edge hit sizes both ways.
    let (x, y) = (near(x, width, RESIZE_CORNER), near(y, height, RESIZE_CORNER));
    Some(match (x, y) {
        (-1, -1) => HTTOPLEFT,
        (1, -1) => HTTOPRIGHT,
        (-1, 1) => HTBOTTOMLEFT,
        (1, 1) => HTBOTTOMRIGHT,
        (-1, _) => HTLEFT,
        (1, _) => HTRIGHT,
        (_, -1) => HTTOP,
        _ => HTBOTTOM,
    })
}

/// Cuts a maximised window's proposed rectangle down to what is on screen.
fn inset_maximized(hwnd: HWND, rect: &mut RECT) {
    unsafe {
        let dpi = GetDpiForWindow(hwnd);
        let padding = GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi);
        let x = GetSystemMetricsForDpi(SM_CXSIZEFRAME, dpi) + padding;
        let y = GetSystemMetricsForDpi(SM_CYSIZEFRAME, dpi) + padding;
        rect.left += x;
        rect.right -= x;
        rect.top += y;
        rect.bottom -= y;

        // A window over the whole screen would hide an auto-hidden taskbar for good.
        let mut monitor = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if !GetMonitorInfoW(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST), &mut monitor).as_bool() {
            return;
        }
        let hidden_bar = |edge: u32| {
            let mut data = APPBARDATA {
                cbSize: std::mem::size_of::<APPBARDATA>() as u32,
                uEdge: edge,
                rc: monitor.rcMonitor,
                ..Default::default()
            };
            SHAppBarMessage(ABM_GETAUTOHIDEBAREX, &mut data) != 0
        };
        if hidden_bar(ABE_BOTTOM) {
            rect.bottom -= 2;
        }
        if hidden_bar(ABE_TOP) {
            rect.top += 2;
        }
        if hidden_bar(ABE_LEFT) {
            rect.left += 2;
        }
        if hidden_bar(ABE_RIGHT) {
            rect.right -= 2;
        }
    }
}

fn button_of(msg: u32) -> PointerEventButton {
    match msg {
        WM_RBUTTONDOWN | WM_RBUTTONUP => PointerEventButton::Right,
        WM_MBUTTONDOWN | WM_MBUTTONUP => PointerEventButton::Middle,
        _ => PointerEventButton::Left,
    }
}

fn special_key(vk: VIRTUAL_KEY) -> Option<Key> {
    Some(match vk {
        VK_BACK => Key::Backspace,
        VK_TAB => Key::Tab,
        VK_RETURN => Key::Return,
        VK_ESCAPE => Key::Escape,
        VK_DELETE => Key::Delete,
        VK_LEFT => Key::LeftArrow,
        VK_RIGHT => Key::RightArrow,
        VK_UP => Key::UpArrow,
        VK_DOWN => Key::DownArrow,
        VK_HOME => Key::Home,
        VK_END => Key::End,
        VK_PRIOR => Key::PageUp,
        VK_NEXT => Key::PageDown,
        VK_SHIFT => Key::Shift,
        VK_CONTROL => Key::Control,
        VK_MENU => Key::Alt,
        _ => return None,
    })
}

impl WindowAdapter for Win32Window {
    fn window(&self) -> &Window {
        &self.window
    }

    fn size(&self) -> PhysicalSize {
        self.size.get()
    }

    fn renderer(&self) -> &dyn slint::platform::Renderer {
        &self.renderer
    }

    fn request_redraw(&self) {
        self.needs_redraw.set(true);
    }

    fn set_visible(&self, visible: bool) -> Result<(), PlatformError> {
        let hwnd = self.hwnd.get();
        self.visible.set(visible);
        unsafe {
            let cmd = match (visible, self.kind) {
                (false, _) => SW_HIDE,
                (true, Kind::Overlay) => SW_SHOWNOACTIVATE,
                (true, Kind::Normal) => SW_SHOW,
            };
            let cmd = if visible && self.kind == Kind::Normal && IsIconic(hwnd).as_bool() {
                SW_RESTORE
            } else {
                cmd
            };
            // Tests never put a window on the screen or take the focus.
            let cmd = if cfg!(test) { SW_HIDE } else { cmd };
            let _ = ShowWindow(hwnd, cmd);
            if visible && self.kind == Kind::Normal && !cfg!(test) {
                let _ = SetForegroundWindow(hwnd);
            }
        }
        if visible {
            self.needs_redraw.set(true);
            self.draw();
        }
        Ok(())
    }

    fn position(&self) -> Option<PhysicalPosition> {
        Some(self.position.get())
    }

    fn set_position(&self, position: WindowPosition) {
        let p = position.to_physical(self.scale.get());
        self.position.set(p);
        unsafe {
            let _ = SetWindowPos(
                self.hwnd.get(),
                None,
                p.x,
                p.y,
                0,
                0,
                SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
        self.needs_redraw.set(true);
    }

    fn set_size(&self, size: WindowSize) {
        let p = size.to_physical(self.scale.get());
        if self.kind == Kind::Normal {
            // The client area is the whole window (see WM_NCCALCSIZE).
            unsafe {
                let _ = SetWindowPos(
                    self.hwnd.get(),
                    None,
                    0,
                    0,
                    p.width as i32,
                    p.height as i32,
                    SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
                );
                // Windows limits the size (the minimum, the screen): Slint gets
                // what the window got. A minimised one has no size to read.
                let mut client = RECT::default();
                if !IsIconic(self.hwnd.get()).as_bool() && GetClientRect(self.hwnd.get(), &mut client).is_ok() {
                    return self.resized(PhysicalSize::new(client.right as u32, client.bottom as u32));
                }
            }
        }
        self.resized(p);
    }

    fn update_window_properties(&self, properties: WindowProperties<'_>) {
        if self.kind == Kind::Normal {
            if let Some(min) = properties.layout_constraints().min {
                self.min_size.set(min);
            }
            let title: Vec<u16> = properties.title().encode_utf16().chain(Some(0)).collect();
            unsafe {
                let _ = SetWindowTextW(self.hwnd.get(), PCWSTR(title.as_ptr()));
            }
        }
    }
}

fn register_class(name: PCWSTR) {
    unsafe {
        let instance = GetModuleHandleW(None).unwrap_or_default();
        let class = WNDCLASSW {
            lpfnWndProc: Some(wnd_proc),
            hInstance: instance.into(),
            lpszClassName: name,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            // The app icon linked into the exe (build.rs), for title bars and the taskbar.
            hIcon: LoadIconW(
                Some(instance.into()),
                PCWSTR(std::ptr::without_provenance(1)), /* MAKEINTRESOURCE(1) */
            )
            .unwrap_or_default(),
            ..Default::default()
        };
        // Registering twice fails harmlessly.
        RegisterClassW(&class);
    }
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const Win32Window;
    if !ptr.is_null() {
        // Keep the adapter alive while it handles the message (handlers can re-enter).
        let strong = WINDOWS.with(|list| {
            list.borrow()
                .iter()
                .filter_map(Weak::upgrade)
                .find(|w| Rc::as_ptr(w) == ptr)
        });
        if let Some(window) = strong {
            if let Some(result) = window.handle(msg, wparam, lparam) {
                return result;
            }
        }
    }
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

// ---------------------------------------------------------------------------
// Platform + event loop
// ---------------------------------------------------------------------------

pub struct Win32Platform {
    start: Instant,
}

impl Win32Platform {
    pub fn new() -> Win32Platform {
        create_wake_window();
        Win32Platform { start: Instant::now() }
    }
}

fn create_wake_window() {
    unsafe {
        let instance = GetModuleHandleW(None).unwrap_or_default();
        let class = WNDCLASSW {
            lpfnWndProc: Some(wake_proc),
            hInstance: instance.into(),
            lpszClassName: w!("iNotchWake"),
            ..Default::default()
        };
        RegisterClassW(&class);
        if let Ok(hwnd) = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("iNotchWake"),
            w!(""),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            Some(instance.into()),
            None,
        ) {
            let _ = WAKE_HWND.set(hwnd.0 as isize);
        }
    }
}

unsafe extern "system" fn wake_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_APP_WAKE => {
            loop {
                let job = JOBS.lock().ok().and_then(|mut q| q.pop_front());
                match job {
                    Some(job) => job(),
                    None => break,
                }
            }
            LRESULT(0)
        }
        WM_APP_QUIT => {
            QUIT.with(|q| q.set(true));
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn post_wake(msg: u32) -> Result<(), EventLoopError> {
    let hwnd = *WAKE_HWND.get().ok_or(EventLoopError::EventLoopTerminated)?;
    unsafe { PostMessageW(Some(HWND(hwnd as *mut _)), msg, WPARAM(0), LPARAM(0)) }
        .map_err(|_| EventLoopError::EventLoopTerminated)
}

struct Proxy;

impl EventLoopProxy for Proxy {
    fn quit_event_loop(&self) -> Result<(), EventLoopError> {
        post_wake(WM_APP_QUIT)
    }

    fn invoke_from_event_loop(&self, event: Box<dyn FnOnce() + Send>) -> Result<(), EventLoopError> {
        JOBS.lock()
            .map_err(|_| EventLoopError::EventLoopTerminated)?
            .push_back(event);
        post_wake(WM_APP_WAKE)
    }
}

/// Puts plain text on the clipboard.
pub fn write_clipboard_text(text: &str) {
    let bytes: Vec<u8> = text.encode_utf16().chain(Some(0)).flat_map(u16::to_le_bytes).collect();
    write_clipboard(&[(CF_UNICODETEXT.0 as u32, &bytes)]);
}

/// Replaces the clipboard with these formats (format id, raw bytes).
/// Returns false if another program held the clipboard.
pub fn write_clipboard(formats: &[(u32, &[u8])]) -> bool {
    // The clipboard needs an owner window: with none, SetClipboardData fails after EmptyClipboard.
    let owner = WAKE_HWND.get().map(|h| HWND(*h as *mut _));
    unsafe {
        if OpenClipboard(owner).is_err() {
            return false;
        }
        let _ = EmptyClipboard();
        for (format, data) in formats {
            if let Ok(mem) = GlobalAlloc(GMEM_MOVEABLE, data.len().max(1)) {
                let dst = GlobalLock(mem) as *mut u8;
                if dst.is_null() {
                    continue;
                }
                std::ptr::copy_nonoverlapping(data.as_ptr(), dst, data.len());
                let _ = GlobalUnlock(mem);
                // On success the system owns the memory.
                if SetClipboardData(*format, Some(HANDLE(mem.0))).is_err() {
                    let _ = windows::Win32::Foundation::GlobalFree(Some(mem));
                }
            }
        }
        let _ = CloseClipboard();
        true
    }
}

/// Ends a pointer press that an OLE drag took over (the button-up went to OLE).
pub fn cancel_pointer(window: &Window) {
    unsafe {
        let _ = ReleaseCapture();
    }
    let outside = LogicalPosition::new(-100.0, -100.0);
    window.dispatch_event(WindowEvent::PointerReleased {
        position: outside,
        button: PointerEventButton::Left,
    });
    window.dispatch_event(WindowEvent::PointerExited);
}

/// Asks the event loop to stop.
pub fn quit() {
    QUIT.with(|q| q.set(true));
}

impl Platform for Win32Platform {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        let kind = NEXT_KIND.with(Cell::get);
        Ok(Win32Window::new(kind)? as Rc<dyn WindowAdapter>)
    }

    fn duration_since_start(&self) -> Duration {
        self.start.elapsed()
    }

    fn new_event_loop_proxy(&self) -> Option<Box<dyn EventLoopProxy>> {
        Some(Box::new(Proxy))
    }

    fn run_event_loop(&self) -> Result<(), PlatformError> {
        loop {
            slint::platform::update_timers_and_animations();

            let windows: Vec<Rc<Win32Window>> =
                WINDOWS.with(|list| list.borrow().iter().filter_map(Weak::upgrade).collect());
            let mut animating = false;
            for window in &windows {
                window.draw();
                animating |= window.visible.get() && window.window.has_active_animations();
            }
            drop(windows);

            if QUIT.with(Cell::get) {
                return Ok(());
            }

            if animating {
                // Pace frames to the compositor (vsync) instead of a coarse timer.
                if unsafe { DwmFlush() }.is_err() {
                    std::thread::sleep(Duration::from_millis(8));
                }
            } else {
                let timeout = slint::platform::duration_until_next_timer_update()
                    .map(|d| d.as_micros().div_ceil(1000).min(u32::MAX as u128 - 1) as u32)
                    .unwrap_or(INFINITE);
                if timeout > 0 {
                    unsafe {
                        MsgWaitForMultipleObjectsEx(None, timeout, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
                    }
                }
            }

            let mut msg = MSG::default();
            while unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
                if msg.message == WM_QUIT {
                    return Ok(());
                }
                unsafe {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
        }
    }

    fn set_clipboard_text(&self, text: &str, clipboard: Clipboard) {
        if clipboard == Clipboard::DefaultClipboard {
            write_clipboard_text(text);
        }
    }

    fn clipboard_text(&self, clipboard: Clipboard) -> Option<String> {
        if clipboard != Clipboard::DefaultClipboard {
            return None;
        }
        unsafe {
            IsClipboardFormatAvailable(CF_UNICODETEXT.0 as u32).ok()?;
            OpenClipboard(None).ok()?;
            let result = (|| {
                let handle = GetClipboardData(CF_UNICODETEXT.0 as u32).ok()?;
                let mem = HGLOBAL(handle.0);
                let ptr = GlobalLock(mem) as *const u16;
                if ptr.is_null() {
                    return None;
                }
                let mut len = 0;
                while *ptr.add(len) != 0 {
                    len += 1;
                }
                let text = String::from_utf16_lossy(std::slice::from_raw_parts(ptr, len));
                let _ = GlobalUnlock(mem);
                Some(text)
            })();
            let _ = CloseClipboard();
            result
        }
    }
}

/// The real platform for a test thread. Without the event loop proxy, which
/// Slint keeps once per process while tests run on several threads.
#[cfg(test)]
pub fn set_test_platform() {
    struct TestPlatform(Win32Platform);
    impl Platform for TestPlatform {
        fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
            self.0.create_window_adapter()
        }
        fn duration_since_start(&self) -> Duration {
            self.0.duration_since_start()
        }
    }
    slint::platform::set_platform(Box::new(TestPlatform(Win32Platform::new()))).unwrap();
}

#[cfg(test)]
mod tests {
    use super::*;
    use slint::ComponentHandle;

    #[test]
    fn buffer_fits_what_slint_draws() {
        let canvas = LogicalSize::new(720.0, 480.0);
        // The scale changed but the window has not been resized yet.
        assert_eq!(
            buffer_size(PhysicalSize::new(720, 480), canvas, 1.5),
            PhysicalSize::new(1080, 720)
        );
        // The window is already bigger (or in step): it wins.
        assert_eq!(
            buffer_size(PhysicalSize::new(1080, 720), canvas, 1.0),
            PhysicalSize::new(1080, 720)
        );
        // Rounding a logical size back gives the same pixels.
        for (pixels, scale) in [(1173u32, 1.25f32), (1001, 1.5), (977, 1.75), (1999, 2.0)] {
            let logical = LogicalSize::new(pixels as f32 / scale, 100.0);
            let size = buffer_size(PhysicalSize::new(pixels, 100), logical, scale);
            assert_eq!(size.width, pixels);
        }
    }

    #[test]
    fn edges_and_corners_resize() {
        let hit = |x, y| resize_hit(x, y, 800.0, 600.0);
        assert_eq!(hit(400.0, 300.0), None);
        assert_eq!(hit(2.0, 300.0), Some(HTLEFT));
        assert_eq!(hit(798.0, 300.0), Some(HTRIGHT));
        assert_eq!(hit(400.0, 1.0), Some(HTTOP));
        assert_eq!(hit(400.0, 597.0), Some(HTBOTTOM));
        assert_eq!(hit(1.0, 9.0), Some(HTTOPLEFT));
        assert_eq!(hit(790.0, 1.0), Some(HTTOPRIGHT));
        assert_eq!(hit(3.0, 595.0), Some(HTBOTTOMLEFT));
        assert_eq!(hit(796.0, 596.0), Some(HTBOTTOMRIGHT));
        // Inside the corner square but off both edges: still the window's own.
        assert_eq!(hit(9.0, 9.0), None);
        // The close button's hit area.
        assert_eq!(hit(774.0, 28.0), None);
    }

    /// The crash of 0.1.0: a scale change left the window and buffer at their old
    /// size while Slint drew at the new scale. Both window kinds, never shown.
    #[test]
    fn drawing_after_a_scale_change_does_not_crash() {
        set_test_platform();
        let notch = with_kind(Kind::Overlay, crate::AppWindow::new).unwrap();
        let settings = with_kind(Kind::Normal, crate::SettingsWindow::new).unwrap();
        notch.window().set_size(LogicalSize::new(720.0, 480.0));
        settings.window().set_size(LogicalSize::new(780.0, 560.0));
        for window in [notch.window(), settings.window()] {
            let adapter = adapter_of(window).unwrap();
            // Drawn as if visible; the Win32 window stays hidden.
            adapter.visible.set(true);
            adapter.draw();
            for dpi in [144usize, 96, 192, 120, 96] {
                let hwnd = adapter.hwnd.get();
                let mut rect = RECT::default();
                unsafe {
                    // Windows suggests a rectangle; here, the size it has already.
                    let _ = GetWindowRect(hwnd, &mut rect);
                    SendMessageW(
                        hwnd,
                        WM_DPICHANGED,
                        Some(WPARAM(dpi | (dpi << 16))),
                        Some(LPARAM(&rect as *const RECT as isize)),
                    );
                }
                adapter.needs_redraw.set(true);
                window.request_redraw();
                adapter.draw();
                let size = adapter.surface.borrow().as_ref().map(|s| (s.width, s.height)).unwrap();
                let wanted = buffer_size(adapter.size.get(), adapter.logical.get(), dpi as f32 / 96.0);
                assert_eq!(size, (wanted.width, wanted.height));
                if adapter.kind == Kind::Overlay {
                    let scale = dpi as u32;
                    assert_eq!(
                        adapter.size.get(),
                        PhysicalSize::new(720 * scale / 96, 480 * scale / 96)
                    );
                }
            }
        }
    }

    /// After a scale change the new buffer holds a whole frame, also where the
    /// logical layout did not change (the notch was left nearly blank).
    #[test]
    fn a_scale_change_repaints_everything() {
        set_test_platform();
        let notch = with_kind(Kind::Overlay, crate::AppWindow::new).unwrap();
        let settings = with_kind(Kind::Normal, crate::SettingsWindow::new).unwrap();
        notch.window().set_size(LogicalSize::new(720.0, 480.0));
        settings.window().set_size(LogicalSize::new(780.0, 560.0));
        // The open notch.
        notch.set_mode(2);
        let logical = [(720, 480), (780, 560)];
        for (window, (width, height)) in [notch.window(), settings.window()].into_iter().zip(logical) {
            let adapter = adapter_of(window).unwrap();
            adapter.visible.set(true);
            // Animations run on real time.
            let settle = || {
                for _ in 0..12 {
                    std::thread::sleep(Duration::from_millis(50));
                    slint::platform::update_timers_and_animations();
                    adapter.needs_redraw.set(true);
                    adapter.draw();
                }
            };
            settle();
            for dpi in [96usize, 144, 96, 192] {
                let mut rect = RECT {
                    left: 0,
                    top: 0,
                    right: (width * dpi / 96) as i32,
                    bottom: (height * dpi / 96) as i32,
                };
                unsafe {
                    SendMessageW(
                        adapter.hwnd.get(),
                        WM_DPICHANGED,
                        Some(WPARAM(dpi | (dpi << 16))),
                        Some(LPARAM(&mut rect as *mut RECT as isize)),
                    );
                }
                settle();
                let mut slot = adapter.surface.borrow_mut();
                let surface = slot.as_mut().unwrap();
                let (stride, shown) = (surface.width as usize, surface.pixels());
                // The same moment drawn from nothing.
                let mut full = vec![Bgra::default(); shown.len()];
                adapter.renderer.set_repaint_buffer_type(RepaintBufferType::NewBuffer);
                adapter.renderer.render(&mut full, stride);
                adapter
                    .renderer
                    .set_repaint_buffer_type(RepaintBufferType::ReusedBuffer);
                // Fill Slint's cache again, as after any frame on screen: empty,
                // it would repaint everything by itself at the next change.
                adapter.renderer.render(&mut vec![Bgra::default(); full.len()], stride);
                let lit = |p: &[Bgra]| p.iter().filter(|p| p.a != 0).count();
                assert!(lit(&full) > 100_000, "nothing to compare with");
                assert_eq!(lit(shown), lit(&full), "lit pixels of {width}x{height} at {dpi} dpi");
            }
        }
    }

    /// Windows limits the size of a resizable window: Slint gets the real one.
    #[test]
    fn a_limited_size_reaches_slint() {
        set_test_platform();
        let settings = with_kind(Kind::Normal, crate::SettingsWindow::new).unwrap();
        let adapter = adapter_of(settings.window()).unwrap();
        settings.window().set_size(LogicalSize::new(780.0, 560.0));
        // Below the minimum of 700 x 500.
        settings.window().set_size(LogicalSize::new(100.0, 100.0));
        let mut client = RECT::default();
        unsafe { GetClientRect(adapter.hwnd.get(), &mut client) }.unwrap();
        assert!(client.right > 100, "Windows did not limit the size");
        assert_eq!(
            adapter.size.get(),
            PhysicalSize::new(client.right as u32, client.bottom as u32)
        );
    }
}
