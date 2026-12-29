//! Live activities and alerts: notifications, timers, alarms, music and
//! charging, and what the closed notch shows for them.
//!
//! Priority in the closed notch: alert > notification banner > charging >
//! running timer > music playing.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::{Rc, Weak};
use std::sync::mpsc::Sender;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use slint::{ComponentHandle, Image, Model, ModelRc, Rgba8Pixel, SharedPixelBuffer, Timer, TimerMode, VecModel};
use windows::core::{HSTRING, PCWSTR};
use windows::Win32::Media::Audio::{PlaySoundW, SND_ASYNC, SND_FILENAME, SND_LOOP, SND_NODEFAULT};

use crate::clock::{self, Clock, Fired};
use crate::notch::{self, Event, Notch, Shape};
use crate::notices::{self, Access};
use crate::{controls, system};
use crate::{Activity, AlarmItem, AppWindow, NoticeItem, Notices, TimerItem, Timers};

const BANNER_FOR: Duration = Duration::from_secs(5);
const CHARGE_FLASH_FOR: Duration = Duration::from_secs(4);
const ALERT_SOUND_FOR: Duration = Duration::from_secs(60);
const ALERT_KEEP_FOR: Duration = Duration::from_secs(300);
const MAX_HISTORY: usize = 100;
const WAVE_BARS: usize = 5;
/// The waveform moves in discrete steps (no continuous animation): each step
/// repaints only a few pixels.
const WAVE_STEP: Duration = Duration::from_millis(110);

const PILL: Shape = Shape {
    width: 240.0,
    height: 32.0,
    radius: 12.0,
    live: true,
    hover_opens: true,
};
const BANNER: Shape = Shape {
    width: 400.0,
    height: 74.0,
    radius: 24.0,
    live: true,
    hover_opens: true,
};
const ALERT: Shape = Shape {
    width: 430.0,
    height: 74.0,
    radius: 24.0,
    live: true,
    hover_opens: false,
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    None = 0,
    Music = 1,
    Timer = 2,
    Banner = 3,
    Alert = 4,
    Charging = 5,
}

struct Banner {
    app: String,
    title: String,
    body: String,
    icon: Option<Image>,
}

struct Alert {
    alarm: bool,
    body: String,
}

thread_local! {
    static HUB: RefCell<Weak<Hub>> = const { RefCell::new(Weak::new()) };
}

/// Whether an activity keeps the closed notch on screen in auto-hide mode (and
/// brings it out when hidden). Music doesn't if "Hide while music plays" is on.
fn stays_visible(kind: Kind, hide_during_music: bool) -> bool {
    match kind {
        Kind::None => false,
        Kind::Music => !hide_during_music,
        Kind::Timer | Kind::Banner | Kind::Alert | Kind::Charging => true,
    }
}

/// Called by the media layer: is something playing right now?
pub fn set_music_playing(playing: bool) {
    let hub = HUB.with(|h| h.borrow().upgrade());
    if let Some(hub) = hub {
        if hub.music.replace(playing) != playing {
            hub.refresh_activity();
        }
    }
}

pub struct Hub {
    ui: slint::Weak<AppWindow>,
    notch: Rc<Notch>,
    clock: RefCell<Clock>,
    notices: Rc<VecModel<NoticeItem>>,
    /// Unix arrival time of each row in `notices`.
    notice_times: RefCell<Vec<i64>>,
    notices_tx: Sender<notices::Command>,
    icons: RefCell<HashMap<usize, (Arc<notices::Icon>, Image)>>,
    timers_model: Rc<VecModel<TimerItem>>,
    alarms_model: Rc<VecModel<AlarmItem>>,
    banner: RefCell<Option<Banner>>,
    banner_timer: Timer,
    alert: RefCell<Option<Alert>>,
    alert_sound_timer: Timer,
    alert_clear_timer: Timer,
    music: Cell<bool>,
    hide_during_music: Cell<bool>,
    charging: Cell<bool>,
    charge_flash: Cell<bool>,
    charge_timer: Timer,
    wake: Timer,
    tick: Timer,
    shown: Cell<Option<i32>>,
    kind: Cell<Kind>,
    wave: Rc<VecModel<f32>>,
    wave_timer: Timer,
    wave_phase: Cell<u32>,
}

impl Hub {
    pub fn start(app: &AppWindow, notch: Rc<Notch>) -> Rc<Hub> {
        let notices_tx = {
            let weak = app.as_weak();
            notices::start(move |update| {
                let _ = weak.upgrade_in_event_loop(move |_| {
                    let hub = HUB.with(|h| h.borrow().upgrade());
                    if let Some(hub) = hub {
                        hub.on_notices(update);
                    }
                });
            })
        };

        let hub = Rc::new(Hub {
            ui: app.as_weak(),
            notch,
            clock: RefCell::new(Clock::load()),
            notices: Rc::new(VecModel::default()),
            notice_times: RefCell::new(Vec::new()),
            notices_tx,
            icons: RefCell::new(HashMap::new()),
            timers_model: Rc::new(VecModel::default()),
            alarms_model: Rc::new(VecModel::default()),
            banner: RefCell::new(None),
            banner_timer: Timer::default(),
            alert: RefCell::new(None),
            alert_sound_timer: Timer::default(),
            alert_clear_timer: Timer::default(),
            music: Cell::new(false),
            hide_during_music: Cell::new(false),
            charging: Cell::new(system::battery().is_some_and(|b| b.charging)),
            charge_flash: Cell::new(false),
            charge_timer: Timer::default(),
            wake: Timer::default(),
            tick: Timer::default(),
            shown: Cell::new(None),
            kind: Cell::new(Kind::None),
            wave: Rc::new(VecModel::from(vec![0.3f32; WAVE_BARS])),
            wave_timer: Timer::default(),
            wave_phase: Cell::new(0),
        });
        HUB.with(|h| *h.borrow_mut() = Rc::downgrade(&hub));

        app.global::<Notices>().set_items(ModelRc::from(hub.notices.clone()));
        app.global::<Timers>()
            .set_timers(ModelRc::from(hub.timers_model.clone()));
        app.global::<Timers>()
            .set_alarms(ModelRc::from(hub.alarms_model.clone()));
        app.global::<Activity>().set_wave(ModelRc::from(hub.wave.clone()));
        hub.wire(app);
        hub.clock_changed();
        hub
    }

    fn wire(self: &Rc<Self>, app: &AppWindow) {
        let weak = Rc::downgrade(self);
        let with = move |f: fn(&Rc<Hub>)| {
            let weak = weak.clone();
            move || {
                if let Some(hub) = weak.upgrade() {
                    f(&hub);
                }
            }
        };

        // Notifications
        let n = app.global::<Notices>();
        {
            let weak = Rc::downgrade(self);
            n.on_dismiss(move |id| {
                if let Some(hub) = weak.upgrade() {
                    hub.dismiss(id);
                }
            });
        }
        n.on_clear_all(with(|hub| {
            hub.notices.set_vec(Vec::new());
            hub.notice_times.borrow_mut().clear();
        }));
        n.on_allow_access(with(|hub| {
            hub.notch.close();
            controls::open_uri("ms-settings:privacy-notifications");
            let _ = hub.notices_tx.send(notices::Command::Refresh);
        }));

        // Timers and alarms
        let t = app.global::<Timers>();
        macro_rules! clock_cb {
            ($setter:ident, |$c:ident $(, $arg:ident)*| $body:expr) => {{
                let weak = Rc::downgrade(self);
                t.$setter(move |$($arg),*| {
                    if let Some(hub) = weak.upgrade() {
                        {
                            let mut $c = hub.clock.borrow_mut();
                            $body;
                        }
                        hub.clock_changed();
                    }
                });
            }};
        }
        clock_cb!(on_start, |c, secs| c.start_timer(secs.max(0) as u32));
        clock_cb!(on_toggle, |c, id| c.toggle_timer(id as u32));
        clock_cb!(on_cancel, |c, id| c.cancel_timer(id as u32));
        clock_cb!(on_add_alarm, |c, h, m| c
            .add_alarm(h.clamp(0, 23) as u8, m.clamp(0, 59) as u8));
        clock_cb!(on_toggle_alarm, |c, id| c.toggle_alarm(id as u32));
        clock_cb!(on_toggle_daily, |c, id| c.toggle_daily(id as u32));
        clock_cb!(on_delete_alarm, |c, id| c.delete_alarm(id as u32));

        // Alert buttons in the closed notch
        let a = app.global::<Activity>();
        a.on_primary(with(|hub| hub.stop_alert()));
        a.on_secondary(with(|hub| {
            let alarm = hub.alert.borrow().as_ref().is_some_and(|a| a.alarm);
            hub.stop_alert();
            // Timer: one more minute. Alarm: snooze for 9 minutes, as on iPhone.
            hub.clock.borrow_mut().start_timer(if alarm { 9 * 60 } else { 60 });
            hub.clock_changed();
        }));
    }

    /// Panel the notch should open on when the live activity is clicked.
    pub fn click_target(&self) -> Option<i32> {
        match self.kind.get() {
            Kind::Banner => Some(notch::PANEL_NOTIFICATIONS),
            Kind::Timer | Kind::Alert => Some(notch::PANEL_TIMERS),
            Kind::Music => Some(notch::PANEL_MUSIC),
            Kind::Charging | Kind::None => None,
        }
    }

    pub fn on_event(&self, event: Event) {
        match event {
            Event::Shown(panel) => {
                self.shown.set(Some(panel));
                let on_notices = panel == notch::PANEL_NOTIFICATIONS;
                let _ = self.notices_tx.send(notices::Command::Fast(on_notices));
                if on_notices {
                    self.set_unread(0);
                    self.refresh_notice_times();
                }
                if self.banner.borrow_mut().take().is_some() {
                    self.banner_timer.stop();
                }
                self.refresh_clock_ui();
            }
            Event::Closed => {
                self.shown.set(None);
                let _ = self.notices_tx.send(notices::Command::Fast(false));
            }
            Event::Slid => return self.update_wave(),
        }
        self.refresh_activity();
    }

    pub fn power_changed(self: &Rc<Self>) {
        let charging = system::battery().is_some_and(|b| b.charging);
        if self.charging.replace(charging) == charging || !charging {
            return;
        }
        // Just plugged in: flash the charge level.
        self.charge_flash.set(true);
        let weak = Rc::downgrade(self);
        self.charge_timer
            .start(TimerMode::SingleShot, CHARGE_FLASH_FOR, move || {
                if let Some(hub) = weak.upgrade() {
                    hub.charge_flash.set(false);
                    hub.refresh_activity();
                }
            });
        self.refresh_activity();
    }

    // --- Notifications ----------------------------------------------------

    fn on_notices(self: &Rc<Self>, update: notices::Update) {
        let Some(ui) = self.ui.upgrade() else { return };
        match update {
            notices::Update::Access(access) => {
                ui.global::<Notices>().set_access(match access {
                    Access::Unknown => 0,
                    Access::Allowed => 1,
                    Access::Denied => 2,
                });
            }
            notices::Update::New(list) => {
                let Some(latest) = list.last() else { return };
                let banner = Banner {
                    app: latest.app.clone(),
                    title: latest.title.clone(),
                    body: latest.body.replace('\n', " "),
                    icon: latest.icon.as_ref().map(|i| self.icon(i)),
                };
                let count = list.len();
                for n in list {
                    let icon = n.icon.as_ref().map(|i| self.icon(i));
                    self.notices.insert(
                        0,
                        NoticeItem {
                            id: n.id as i32,
                            app: n.app.into(),
                            title: n.title.into(),
                            body: n.body.into(),
                            time: "now".into(),
                            has_icon: icon.is_some(),
                            icon: icon.unwrap_or_default(),
                        },
                    );
                    self.notice_times.borrow_mut().insert(0, n.time);
                }
                while self.notices.row_count() > MAX_HISTORY {
                    self.notices.remove(MAX_HISTORY);
                    self.notice_times.borrow_mut().truncate(MAX_HISTORY);
                }

                if self.shown.get() == Some(notch::PANEL_NOTIFICATIONS) {
                    self.refresh_notice_times();
                    return;
                }
                self.set_unread(ui.global::<Notices>().get_unread() + count as i32);
                if !self.notch.is_open() {
                    *self.banner.borrow_mut() = Some(banner);
                    let weak = Rc::downgrade(self);
                    self.banner_timer.start(TimerMode::SingleShot, BANNER_FOR, move || {
                        if let Some(hub) = weak.upgrade() {
                            hub.banner.borrow_mut().take();
                            hub.refresh_activity();
                        }
                    });
                    self.refresh_activity();
                }
            }
        }
    }

    fn icon(&self, icon: &Arc<notices::Icon>) -> Image {
        let key = Arc::as_ptr(icon) as usize;
        self.icons
            .borrow_mut()
            .entry(key)
            .or_insert_with(|| {
                let buf = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&icon.rgba, icon.size, icon.size);
                (icon.clone(), Image::from_rgba8(buf))
            })
            .1
            .clone()
    }

    fn dismiss(&self, id: i32) {
        if let Some(row) = self.notices.iter().position(|n| n.id == id) {
            self.notices.remove(row);
            self.notice_times.borrow_mut().remove(row);
        }
    }

    fn set_unread(&self, unread: i32) {
        if let Some(ui) = self.ui.upgrade() {
            ui.global::<Notices>().set_unread(unread);
        }
    }

    fn refresh_notice_times(&self) {
        let now = unix_now();
        let times = self.notice_times.borrow();
        for (row, t) in times.iter().enumerate() {
            if let Some(mut item) = self.notices.row_data(row) {
                let text = relative_time(*t, now);
                if item.time != text.as_str() {
                    item.time = text.into();
                    self.notices.set_row_data(row, item);
                }
            }
        }
    }

    // --- Timers and alarms --------------------------------------------------

    /// After any change to timers/alarms: fire what is due, reschedule, redraw.
    fn clock_changed(self: &Rc<Self>) {
        let fired = self.clock.borrow_mut().take_due();
        for f in fired {
            self.fire(f);
        }

        let next = self.clock.borrow().next_wake();
        match next {
            Some(d) => {
                let weak = Rc::downgrade(self);
                self.wake.start(TimerMode::SingleShot, d, move || {
                    if let Some(hub) = weak.upgrade() {
                        hub.clock_changed();
                    }
                });
            }
            None => self.wake.stop(),
        }

        // Count down on screen once a second while a timer runs.
        if self.clock.borrow().any_running() {
            if !self.tick.running() {
                let weak = Rc::downgrade(self);
                self.tick.start(TimerMode::Repeated, Duration::from_secs(1), move || {
                    if let Some(hub) = weak.upgrade() {
                        hub.refresh_clock_ui();
                        hub.refresh_activity();
                    }
                });
            }
        } else {
            self.tick.stop();
        }

        self.refresh_clock_ui();
        self.refresh_activity();
    }

    fn fire(self: &Rc<Self>, fired: Fired) {
        let (alarm, body) = match fired {
            Fired::Timer { label } => (false, format!("{label} timer finished")),
            Fired::Alarm { time } => (true, format!("It's {time}")),
        };
        *self.alert.borrow_mut() = Some(Alert { alarm, body });
        play_alarm_sound();

        let weak = Rc::downgrade(self);
        self.alert_sound_timer
            .start(TimerMode::SingleShot, ALERT_SOUND_FOR, move || {
                if weak.upgrade().is_some() {
                    stop_sound();
                }
            });
        let weak = Rc::downgrade(self);
        self.alert_clear_timer
            .start(TimerMode::SingleShot, ALERT_KEEP_FOR, move || {
                if let Some(hub) = weak.upgrade() {
                    hub.stop_alert();
                }
            });
        // The alert lives in the closed notch: close an open (even pinned) notch.
        if self.notch.is_open() && self.shown.get() != Some(notch::PANEL_TIMERS) {
            self.notch.close();
        }
    }

    fn stop_alert(&self) {
        stop_sound();
        self.alert_sound_timer.stop();
        self.alert_clear_timer.stop();
        self.alert.borrow_mut().take();
        self.refresh_activity();
    }

    fn refresh_clock_ui(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        let clock = self.clock.borrow();
        let now = std::time::Instant::now();
        let timers: Vec<TimerItem> = clock
            .timers
            .iter()
            .map(|t| {
                let left = t.remaining(now);
                TimerItem {
                    id: t.id as i32,
                    label: t.label().into(),
                    remaining: clock::format_remaining(left).into(),
                    progress: 1.0 - left.as_secs_f32() / t.total.as_secs_f32().max(1.0),
                    running: t.deadline.is_some(),
                }
            })
            .collect();
        self.timers_model.set_vec(timers);

        let (_, secs_now) = system::local_now();
        let alarms: Vec<AlarmItem> = clock
            .alarms
            .iter()
            .map(|a| {
                let until = (a.hour as u32 * 3600 + a.minute as u32 * 60 + 86_400 - secs_now % 86_400) % 86_400;
                let when = clock::format_until(until.max(1));
                AlarmItem {
                    id: a.id as i32,
                    time: a.time_text().into(),
                    detail: match (a.enabled, a.daily) {
                        (false, true) => "Daily · off".into(),
                        (false, false) => "Off".into(),
                        (true, true) => format!("Daily · {when}").into(),
                        (true, false) => format!("Once · {when}").into(),
                    },
                    enabled: a.enabled,
                    daily: a.daily,
                }
            })
            .collect();
        self.alarms_model.set_vec(alarms);

        let t = ui.global::<Timers>();
        t.set_can_add_timer(clock.timers.len() < clock::MAX_TIMERS);
        t.set_can_add_alarm(clock.alarms.len() < clock::MAX_ALARMS);
        if let Some((left, _)) = clock.soonest() {
            t.set_up_next_title(clock::format_remaining(left).into());
            let others = clock.timers.len() - 1;
            t.set_up_next_detail(
                if others > 0 {
                    format!("Timer · {others} more")
                } else {
                    "Timer".to_string()
                }
                .into(),
            );
        } else if let Some((alarm, secs)) = clock.next_alarm() {
            t.set_up_next_title(alarm.time_text().into());
            t.set_up_next_detail(format!("Alarm · {}", clock::format_until(secs.max(1))).into());
        } else {
            t.set_up_next_title("".into());
            t.set_up_next_detail("".into());
        }
    }

    // --- Closed notch -------------------------------------------------------

    fn refresh_activity(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        let a = ui.global::<Activity>();
        let soonest = self.clock.borrow().soonest();

        let kind = if let Some(alert) = self.alert.borrow().as_ref() {
            a.set_title(if alert.alarm { "Alarm" } else { "Timer" }.into());
            a.set_body(alert.body.as_str().into());
            a.set_secondary_label(if alert.alarm { "Snooze" } else { "+1 min" }.into());
            Kind::Alert
        } else if let Some(b) = self.banner.borrow().as_ref() {
            a.set_app(b.app.as_str().into());
            a.set_title(b.title.as_str().into());
            a.set_body(b.body.as_str().into());
            a.set_has_icon(b.icon.is_some());
            a.set_icon(b.icon.clone().unwrap_or_default());
            Kind::Banner
        } else if self.charge_flash.get() {
            let percent = system::battery().map_or(0, |b| b.percent);
            a.set_value(format!("{percent} %").into());
            Kind::Charging
        } else if let Some((left, _)) = soonest {
            a.set_value(clock::format_remaining(left).into());
            Kind::Timer
        } else if self.music.get() {
            Kind::Music
        } else {
            Kind::None
        };

        self.kind.set(kind);
        a.set_kind(kind as i32);
        let shape = match kind {
            Kind::None => Shape::IDLE,
            Kind::Music | Kind::Timer | Kind::Charging => PILL,
            Kind::Banner => BANNER,
            Kind::Alert => ALERT,
        };
        // May slide the notch out, which the waveform depends on.
        self.notch.set_shape(Shape {
            live: stays_visible(kind, self.hide_during_music.get()),
            ..shape
        });
        self.update_wave();
    }

    /// Settings › General: "Hide while music plays".
    pub fn set_hide_during_music(&self, hide: bool) {
        if self.hide_during_music.replace(hide) != hide {
            self.refresh_activity();
        }
    }
}

impl Hub {
    /// Runs the waveform only while it is on screen.
    fn update_wave(&self) {
        if self.kind.get() != Kind::Music || !self.notch.is_closed() {
            self.wave_timer.stop();
            return;
        }
        if self.wave_timer.running() {
            return;
        }
        let weak = HUB.with(|h| h.borrow().clone());
        self.wave_timer.start(TimerMode::Repeated, WAVE_STEP, move || {
            if let Some(hub) = weak.upgrade() {
                hub.step_wave();
            }
        });
    }

    fn step_wave(&self) {
        let t = self.wave_phase.get().wrapping_add(1);
        self.wave_phase.set(t);
        for i in 0..WAVE_BARS {
            // Two sines at different speeds per bar plus a little hash noise:
            // reads as music without being regular.
            let x = t as f32 * 0.55;
            let base = ((x * (0.9 + i as f32 * 0.37) + i as f32 * 1.7).sin() * 0.5 + 0.5)
                * ((x * 0.31 + i as f32 * 2.3).sin() * 0.3 + 0.7);
            let noise = (((t.wrapping_mul(2654435761).wrapping_add(i as u32 * 40503)) >> 16) & 0xff) as f32 / 255.0;
            self.wave.set_row_data(i, (0.15 + base * 0.7 + noise * 0.15).min(1.0));
        }
    }
}

fn play_alarm_sound() {
    let windir = std::env::var("WINDIR").unwrap_or_else(|_| "C:\\Windows".into());
    let path = HSTRING::from(format!("{windir}\\Media\\Alarm01.wav"));
    unsafe {
        let _ = PlaySoundW(&path, None, SND_FILENAME | SND_ASYNC | SND_LOOP | SND_NODEFAULT);
    }
}

fn stop_sound() {
    unsafe {
        let _ = PlaySoundW(PCWSTR::null(), None, SND_ASYNC);
    }
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

/// "now", "5m", "2h", or the local clock time for older ones.
fn relative_time(t: i64, now: i64) -> String {
    let age = (now - t).max(0);
    if age < 60 {
        "now".into()
    } else if age < 3600 {
        format!("{}m", age / 60)
    } else if age < 6 * 3600 {
        format!("{}h", age / 3600)
    } else {
        // Local clock time: shift by the current UTC offset.
        let (_, local_secs) = system::local_now();
        let offset = (local_secs as i64 - now.rem_euclid(86_400) + 86_400 + 43_200).rem_euclid(86_400) - 43_200;
        let s = (t + offset).rem_euclid(86_400);
        format!("{:02}:{:02}", s / 3600, s / 60 % 60)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn music_alone_stays_hidden_only_when_asked() {
        assert!(stays_visible(Kind::Music, false));
        assert!(!stays_visible(Kind::Music, true));
        for hide in [false, true] {
            assert!(!stays_visible(Kind::None, hide));
            for kind in [Kind::Timer, Kind::Banner, Kind::Alert, Kind::Charging] {
                assert!(stays_visible(kind, hide));
            }
        }
    }
}
