//! Notch behaviour: the hidden → closed → open state machine, driven by a cheap
//! cursor poll (the overlay only receives mouse input over its painted pixels).

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant};

use slint::{ComponentHandle, ModelRc, PhysicalPosition, Timer, TimerMode, VecModel};
use windows::Win32::Foundation::{HWND, POINT};
use windows::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, GetForegroundWindow, IsWindow, IsWindowVisible, SetForegroundWindow,
};

use crate::config::Visibility;
use crate::platform;
use crate::system;
use crate::{AppWindow, PanelItem};

/// Canvas of the overlay window, in logical pixels. The notch morphs inside it.
pub const CANVAS_W: f32 = 720.0;
pub const CANVAS_H: f32 = 480.0;

const CLOSED_W: f32 = 196.0;
const CLOSED_H: f32 = 32.0;
const EAR: f32 = 10.0;
/// Fits the panel row with every panel shown; the same when some are hidden.
const OPEN_W: f32 = 504.0;

const HOVER_OPEN_DELAY: Duration = Duration::from_millis(110);
const OPEN_LEAVE_GRACE: Duration = Duration::from_millis(280);
const CLOSED_HIDE_GRACE: Duration = Duration::from_millis(650);
const REOPEN_LAST_PANEL: Duration = Duration::from_secs(5);

/// One panel of the open notch.
pub struct Panel {
    pub label: &'static str,
    /// Height of the open notch for this panel, including the panel row.
    pub height: f32,
    /// Apple system colour (dark variant) used as the panel accent.
    pub accent: (u8, u8, u8),
}

pub const PANELS: &[Panel] = &[
    Panel {
        label: "Overview",
        height: 262.0,
        accent: (0x00, 0x91, 0xFF),
    },
    Panel {
        label: "Control Center",
        height: 315.0,
        accent: (0x8E, 0x8E, 0x93),
    },
    Panel {
        label: "Volume Mixer",
        height: 270.0,
        accent: (0xDB, 0x34, 0xF2),
    },
    Panel {
        label: "Music",
        height: 236.0,
        accent: (0xFF, 0x37, 0x5F),
    },
    Panel {
        label: "Notifications",
        height: 300.0,
        accent: (0xFF, 0x42, 0x45),
    },
    Panel {
        label: "Notes",
        height: 280.0,
        accent: (0xFF, 0xD6, 0x00),
    },
    Panel {
        label: "To-dos",
        height: 290.0,
        accent: (0x30, 0xD1, 0x58),
    },
    Panel {
        label: "Clipboard",
        height: 260.0,
        accent: (0x00, 0xD2, 0xE0),
    },
    Panel {
        label: "Shelf",
        height: 240.0,
        accent: (0xB7, 0x8A, 0x66),
    },
    Panel {
        label: "Timer & Alarms",
        height: 300.0,
        accent: (0xFF, 0x92, 0x30),
    },
    Panel {
        label: "Ask Matthew",
        height: 440.0,
        accent: (0x6D, 0x7C, 0xFF),
    },
    Panel {
        label: "Weather",
        height: 340.0,
        accent: (0x3C, 0xD3, 0xFE),
    },
    Panel {
        label: "Hardware",
        height: 300.0,
        accent: (0x00, 0xDA, 0xC3),
    },
];

pub const PANEL_OVERVIEW: i32 = 0;
pub const PANEL_CONTROL_CENTER: i32 = 1;
pub const PANEL_MIXER: i32 = 2;
pub const PANEL_MUSIC: i32 = 3;
pub const PANEL_NOTIFICATIONS: i32 = 4;
pub const PANEL_CLIPBOARD: i32 = 7;
pub const PANEL_SHELF: i32 = 8;
pub const PANEL_TIMERS: i32 = 9;
pub const PANEL_ASK: i32 = 10;
pub const PANEL_WEATHER: i32 = 11;
pub const PANEL_HARDWARE: i32 = 12;

/// Every panel id exactly once, Overview first: `saved` order, with unknown ids
/// dropped and panels it doesn't mention appended in their default place.
pub fn panel_order(saved: &[i32]) -> Vec<i32> {
    let mut order = vec![PANEL_OVERVIEW];
    for id in saved.iter().copied().chain(0..PANELS.len() as i32) {
        if (0..PANELS.len() as i32).contains(&id) && !order.contains(&id) {
            order.push(id);
        }
    }
    order
}

/// Shape of the closed notch while a live activity shows.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Shape {
    pub width: f32,
    pub height: f32,
    pub radius: f32,
    /// Something is live: stay visible even in auto-hide mode.
    pub live: bool,
    /// Hovering opens the notch (off while it shows buttons, e.g. an alarm).
    pub hover_opens: bool,
}

impl Shape {
    pub const IDLE: Shape = Shape {
        width: CLOSED_W,
        height: CLOSED_H,
        radius: 12.0,
        live: false,
        hover_opens: true,
    };
}

/// What the rest of the app needs to know to start or stop live data.
#[derive(Clone, Copy, Debug)]
pub enum Event {
    /// The open notch now shows this panel.
    Shown(i32),
    /// The notch closed.
    Closed,
    /// The notch slid off screen or back in.
    Slid,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    Hidden = 0,
    Closed = 1,
    Open = 2,
}

/// Receives notch events (see `Notch::set_listener`).
type Listener = Rc<dyn Fn(Event)>;

pub struct Notch {
    ui: slint::Weak<AppWindow>,
    origin: Cell<(i32, i32)>,
    scale: Cell<f32>,
    mode: Cell<Mode>,
    pinned: Cell<bool>,
    visibility: Cell<Visibility>,
    /// Opened by hotkey/tray: stays open until the cursor has visited it or focus is lost.
    sticky: Cell<bool>,
    hover_since: Cell<Option<Instant>>,
    leave_since: Cell<Option<Instant>>,
    last_close: Cell<Option<Instant>>,
    poll: Timer,
    listener: RefCell<Option<Listener>>,
    shape: Cell<Shape>,
    /// A text field has the keyboard: stay open until focus moves elsewhere.
    typing: Cell<bool>,
    /// Files are being dragged over the notch.
    drag_over: Cell<bool>,
    /// The window that had the keyboard before the notch took it (given back on close).
    previous_focus: Cell<isize>,
}

impl Notch {
    pub fn new(ui: &AppWindow, visibility: Visibility) -> Rc<Notch> {
        let panels: Vec<PanelItem> = PANELS.iter().map(|p| PanelItem { height: p.height }).collect();
        ui.set_panels(ModelRc::new(VecModel::from(panels)));
        ui.set_tabs(ModelRc::new(VecModel::from(panel_order(&[]))));

        let notch = Rc::new(Notch {
            ui: ui.as_weak(),
            origin: Cell::new((0, 0)),
            scale: Cell::new(1.0),
            mode: Cell::new(Mode::Hidden),
            pinned: Cell::new(false),
            visibility: Cell::new(visibility),
            sticky: Cell::new(false),
            hover_since: Cell::new(None),
            leave_since: Cell::new(None),
            last_close: Cell::new(None),
            poll: Timer::default(),
            listener: RefCell::new(None),
            shape: Cell::new(Shape::IDLE),
            typing: Cell::new(false),
            drag_over: Cell::new(false),
            previous_focus: Cell::new(0),
        });
        notch.place();
        notch.set_mode(if visibility == Visibility::Always {
            Mode::Closed
        } else {
            Mode::Hidden
        });
        notch
    }

    /// Puts the overlay at the top centre of the primary monitor.
    pub fn place(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        let ((left, top, width, _), scale) = system::primary_monitor();
        let canvas_w = (CANVAS_W * scale).round() as i32;
        let x = left + (width - canvas_w) / 2;
        self.origin.set((x, top));
        self.scale.set(scale);
        ui.window().set_size(slint::LogicalSize::new(CANVAS_W, CANVAS_H));
        ui.window().set_position(PhysicalPosition::new(x, top));
    }

    pub fn set_listener(&self, listener: impl Fn(Event) + 'static) {
        *self.listener.borrow_mut() = Some(Rc::new(listener));
    }

    fn emit(&self, event: Event) {
        let listener = self.listener.borrow().clone();
        if let Some(listener) = listener {
            listener(event);
        }
    }

    /// Resizes the closed notch for a live activity (or back to idle).
    pub fn set_shape(self: &Rc<Self>, shape: Shape) {
        if self.shape.replace(shape) == shape {
            return;
        }
        if let Some(ui) = self.ui.upgrade() {
            ui.set_closed_width(shape.width);
            ui.set_closed_height(shape.height);
            ui.set_closed_radius(shape.radius);
        }
        if shape.live && self.mode.get() == Mode::Hidden {
            self.set_mode(Mode::Closed);
        }
        self.leave_since.set(None);
    }

    pub fn current_panel(&self) -> i32 {
        self.ui.upgrade().map_or(0, |ui| ui.get_current_panel())
    }

    /// The closed notch is on screen (not hidden, not open).
    pub fn is_closed(&self) -> bool {
        self.mode.get() == Mode::Closed
    }

    pub fn is_open(&self) -> bool {
        self.mode.get() == Mode::Open
    }

    /// Switches the open notch to another panel.
    pub fn show_panel(&self, index: i32) {
        let Some(ui) = self.ui.upgrade() else { return };
        if !(0..PANELS.len() as i32).contains(&index) {
            return;
        }
        ui.set_current_panel(index);
        // A text field of the previous panel is gone with it.
        self.typing.set(false);
        if self.is_open() {
            self.emit(Event::Shown(index));
        }
    }

    fn set_mode(self: &Rc<Self>, mode: Mode) {
        let previous = self.mode.replace(mode);
        self.hover_since.set(None);
        self.leave_since.set(None);
        if let Some(ui) = self.ui.upgrade() {
            ui.set_mode(mode as i32);
        }
        if previous != mode {
            if mode == Mode::Open {
                self.emit(Event::Shown(self.current_panel()));
            } else if previous == Mode::Open {
                self.emit(Event::Closed);
            }
            if (previous == Mode::Hidden) != (mode == Mode::Hidden) {
                self.emit(Event::Slid);
            }
        }
        if previous == mode && self.poll.running() {
            return;
        }
        // Poll the cursor just often enough for the current state.
        let interval = match mode {
            Mode::Hidden => 70,
            Mode::Closed => 45,
            Mode::Open => 30,
        };
        let weak = Rc::downgrade(self);
        self.poll
            .start(TimerMode::Repeated, Duration::from_millis(interval), move || {
                if let Some(notch) = weak.upgrade() {
                    notch.tick();
                }
            });
    }

    pub fn open(self: &Rc<Self>) {
        if self.mode.get() == Mode::Open {
            return;
        }
        if let Some(ui) = self.ui.upgrade() {
            let recent = self.last_close.get().is_some_and(|t| t.elapsed() < REOPEN_LAST_PANEL);
            if !recent {
                ui.set_current_panel(PANEL_OVERVIEW);
            }
        }
        self.set_mode(Mode::Open);
    }

    pub fn close(self: &Rc<Self>) {
        if self.mode.get() != Mode::Open {
            return;
        }
        self.set_pinned(false);
        self.sticky.set(false);
        self.typing.set(false);
        self.drag_over.set(false);
        self.last_close.set(Some(Instant::now()));
        self.set_mode(Mode::Closed);
        self.give_back_focus();
    }

    fn hwnd(&self) -> Option<HWND> {
        self.ui.upgrade().and_then(|ui| platform::hwnd_of(ui.window()))
    }

    fn has_focus(&self) -> bool {
        self.hwnd().is_some_and(|h| h == unsafe { GetForegroundWindow() })
    }

    /// Gives the notch the keyboard, remembering who had it.
    fn take_focus(&self) {
        let Some(ours) = self.hwnd() else { return };
        unsafe {
            let foreground = GetForegroundWindow();
            if foreground != ours {
                self.previous_focus.set(foreground.0 as isize);
            }
            // Allowed: this process just received the click or hotkey.
            let _ = SetForegroundWindow(ours);
        }
    }

    /// After closing, the window the user was in gets the keyboard back.
    fn give_back_focus(&self) {
        let previous = HWND(self.previous_focus.replace(0) as *mut _);
        if previous.is_invalid() || !self.has_focus() {
            return;
        }
        unsafe {
            if IsWindow(Some(previous)).as_bool() && IsWindowVisible(previous).as_bool() {
                let _ = SetForegroundWindow(previous);
            }
        }
    }

    /// A text field was focused: take the keyboard and stay open while typing.
    pub fn begin_typing(&self) {
        if self.mode.get() != Mode::Open {
            return;
        }
        self.typing.set(true);
        if !self.has_focus() {
            self.take_focus();
        }
    }

    /// Files dragged onto the notch: open the Shelf and stay open while hovering.
    pub fn drag_entered(self: &Rc<Self>) {
        self.drag_over.set(true);
        self.open();
        self.show_panel(PANEL_SHELF);
    }

    pub fn drag_left(&self) {
        self.drag_over.set(false);
        self.leave_since.set(None);
    }

    /// Opened from the keyboard or tray: take focus (for Esc) and stay open until used.
    pub fn open_sticky(self: &Rc<Self>) {
        self.open();
        self.sticky.set(true);
        self.take_focus();
    }

    pub fn toggle(self: &Rc<Self>) {
        if self.mode.get() == Mode::Open {
            self.close();
        } else {
            self.open_sticky();
        }
    }

    pub fn set_pinned(&self, pinned: bool) {
        self.pinned.set(pinned);
        if let Some(ui) = self.ui.upgrade() {
            ui.set_pinned(pinned);
        }
    }

    pub fn toggle_pin(&self) {
        self.set_pinned(!self.pinned.get());
    }

    pub fn set_visibility(self: &Rc<Self>, visibility: Visibility) {
        self.visibility.set(visibility);
        if visibility == Visibility::Always && self.mode.get() == Mode::Hidden {
            self.set_mode(Mode::Closed);
        }
    }

    /// Cursor position relative to the canvas, in logical pixels.
    fn cursor(&self) -> (f32, f32) {
        let mut pt = POINT::default();
        unsafe {
            let _ = GetCursorPos(&mut pt);
        }
        let (ox, oy) = self.origin.get();
        let s = self.scale.get();
        ((pt.x - ox) as f32 / s, (pt.y - oy) as f32 / s)
    }

    fn tick(self: &Rc<Self>) {
        let (x, y) = self.cursor();
        let dx = (x - CANVAS_W / 2.0).abs();
        let now = Instant::now();

        match self.mode.get() {
            Mode::Hidden => {
                // Cursor pushed against the top edge, around the notch.
                let near = (-2.0..=4.0).contains(&y) && dx <= CLOSED_W / 2.0 + 80.0;
                if near {
                    self.set_mode(Mode::Closed);
                }
            }
            Mode::Closed => {
                let shape = self.shape.get();
                let over = (-2.0..=shape.height + 2.0).contains(&y) && dx <= shape.width / 2.0 + EAR;
                if over && shape.hover_opens {
                    let since = *self.hover_since.get().get_or_insert(now);
                    self.hover_since.set(Some(since));
                    if now - since >= HOVER_OPEN_DELAY {
                        self.open();
                        return;
                    }
                } else {
                    self.hover_since.set(None);
                }

                if self.visibility.get() == Visibility::AutoHide && !shape.live {
                    let around = (-2.0..=shape.height + 30.0).contains(&y) && dx <= shape.width / 2.0 + 60.0;
                    if around {
                        self.leave_since.set(None);
                    } else {
                        let since = *self.leave_since.get().get_or_insert(now);
                        self.leave_since.set(Some(since));
                        if now - since >= CLOSED_HIDE_GRACE {
                            self.set_mode(Mode::Hidden);
                        }
                    }
                }
            }
            Mode::Open => {
                let height = PANELS.get(self.current_panel() as usize).map_or(260.0, |p| p.height);
                let inside = (-2.0..=height + 6.0).contains(&y) && dx <= OPEN_W / 2.0 + 6.0;

                if self.typing.get() {
                    if self.has_focus() {
                        // Typing: the cursor may wander; clicking elsewhere ends it.
                        self.leave_since.set(None);
                        return;
                    }
                    self.typing.set(false);
                }

                if self.sticky.get() {
                    if inside {
                        // The user reached it: normal hover rules from now on.
                        self.sticky.set(false);
                    } else {
                        if !self.has_focus() && !self.pinned.get() {
                            self.close();
                        }
                        return;
                    }
                }

                if self.pinned.get() || inside || self.drag_over.get() {
                    self.leave_since.set(None);
                    return;
                }
                let since = *self.leave_since.get().get_or_insert(now);
                self.leave_since.set(Some(since));
                if now - since >= OPEN_LEAVE_GRACE {
                    self.close();
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn panel_order_is_complete_with_overview_first() {
        let all: Vec<i32> = (0..PANELS.len() as i32).collect();
        assert_eq!(panel_order(&[]), all);
        let order = panel_order(&[3, 0, 99, 3, 12]);
        assert_eq!(&order[..3], &[0, 3, 12]);
        assert_eq!(order.len(), PANELS.len());
        let mut sorted = order.clone();
        sorted.sort();
        assert_eq!(sorted, all);
    }
}
