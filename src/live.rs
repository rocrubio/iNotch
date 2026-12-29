//! Live data for the open notch: clock, battery, media, audio, radios and
//! brightness. Everything polls only while the panel that shows it is open.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

use slint::{Color, ComponentHandle, Image, Model, ModelRc, Rgba8Pixel, SharedPixelBuffer, Timer, TimerMode, VecModel};

use crate::controls::{self, BrightnessCommand, RadioCommand};
use crate::notch::{self, Event, Notch};
use crate::{audio, media, system};
use crate::{AppWindow, Media, Mixer, MixerApp, Sys};

const DEFAULT_TINT: Color = Color::from_rgb_u8(0x2C, 0x2C, 0x2E);

/// Playback position as last reported, extrapolated locally while playing.
#[derive(Default)]
struct Playback {
    position: f64,
    duration: f64,
    at: Option<Instant>,
    playing: bool,
}

impl Playback {
    fn now(&self) -> f64 {
        let mut p = self.position;
        if self.playing {
            if let Some(at) = self.at {
                p += at.elapsed().as_secs_f64();
            }
        }
        if self.duration > 0.0 {
            p.min(self.duration)
        } else {
            p
        }
    }
}

thread_local! {
    static PLAYBACK: RefCell<Playback> = RefCell::new(Playback::default());
    static ICONS: RefCell<std::collections::HashMap<String, Image>> = RefCell::new(Default::default());
}

pub struct Live {
    ui: slint::Weak<AppWindow>,
    notch: Rc<Notch>,
    media_tx: Sender<media::Command>,
    radios_tx: Sender<RadioCommand>,
    brightness_tx: Sender<BrightnessCommand>,
    volume_tx: Sender<audio::VolumeSet>,
    mixer: Rc<VecModel<MixerApp>>,
    clock_timer: Timer,
    media_timer: Timer,
    audio_timer: Timer,
    shown: Cell<Option<i32>>,
}

impl Live {
    pub fn start(app: &AppWindow, notch: Rc<Notch>) -> Rc<Live> {
        let media_tx = {
            let weak = app.as_weak();
            media::start(move |snapshot| {
                let _ = weak.upgrade_in_event_loop(move |app| apply_media(&app, snapshot));
            })
        };
        let radios_tx = {
            let weak = app.as_weak();
            controls::start_radios(move |radios| {
                let _ = weak.upgrade_in_event_loop(move |app| {
                    let sys = app.global::<Sys>();
                    sys.set_wifi_available(radios.wifi.is_some());
                    sys.set_wifi_on(radios.wifi.unwrap_or(false));
                    sys.set_wifi_connected(radios.network.is_some());
                    sys.set_wifi_network(radios.network.unwrap_or_default().into());
                    sys.set_bt_available(radios.bluetooth.is_some());
                    sys.set_bt_on(radios.bluetooth.unwrap_or(false));
                    sys.set_airplane_on(radios.airplane);
                });
            })
        };
        let brightness_tx = {
            let weak = app.as_weak();
            controls::start_brightness(move |level| {
                let _ = weak.upgrade_in_event_loop(move |app| {
                    let sys = app.global::<Sys>();
                    sys.set_brightness_available(level.is_some());
                    if let Some(level) = level {
                        sys.set_brightness(level);
                    }
                });
            })
        };

        let mixer = Rc::new(VecModel::<MixerApp>::default());
        app.global::<Mixer>().set_apps(ModelRc::from(mixer.clone()));

        let live = Rc::new(Live {
            ui: app.as_weak(),
            notch: notch.clone(),
            media_tx,
            radios_tx,
            brightness_tx,
            volume_tx: audio::start_volume_worker(),
            mixer,
            clock_timer: Timer::default(),
            media_timer: Timer::default(),
            audio_timer: Timer::default(),
            shown: Cell::new(None),
        });
        live.wire(app);
        live.refresh_clock();
        live
    }

    fn wire(self: &Rc<Self>, app: &AppWindow) {
        // Media
        let media = app.global::<Media>();
        {
            let tx = self.media_tx.clone();
            media.on_play_pause(move || {
                let _ = tx.send(media::Command::PlayPause);
            });
        }
        {
            let tx = self.media_tx.clone();
            media.on_next(move || {
                let _ = tx.send(media::Command::Next);
            });
        }
        {
            let tx = self.media_tx.clone();
            media.on_previous(move || {
                let _ = tx.send(media::Command::Previous);
            });
        }
        {
            let tx = self.media_tx.clone();
            let weak = self.ui.clone();
            media.on_seek(move |fraction| {
                let target = PLAYBACK.with(|p| {
                    let mut p = p.borrow_mut();
                    let target = fraction.clamp(0.0, 1.0) as f64 * p.duration;
                    p.position = target;
                    p.at = Some(Instant::now());
                    target
                });
                let _ = tx.send(media::Command::Seek(target));
                if let Some(app) = weak.upgrade() {
                    update_progress(&app);
                }
            });
        }

        // System controls
        let sys = app.global::<Sys>();
        {
            let tx = self.radios_tx.clone();
            let weak = self.ui.clone();
            sys.on_toggle_wifi(move || {
                let Some(app) = weak.upgrade() else { return };
                let on = !app.global::<Sys>().get_wifi_on();
                app.global::<Sys>().set_wifi_on(on);
                let _ = tx.send(RadioCommand::SetWifi(on));
            });
        }
        {
            let tx = self.radios_tx.clone();
            let weak = self.ui.clone();
            sys.on_toggle_bluetooth(move || {
                let Some(app) = weak.upgrade() else { return };
                let on = !app.global::<Sys>().get_bt_on();
                app.global::<Sys>().set_bt_on(on);
                let _ = tx.send(RadioCommand::SetBluetooth(on));
            });
        }
        {
            let tx = self.radios_tx.clone();
            let weak = self.ui.clone();
            sys.on_toggle_airplane(move || {
                let Some(app) = weak.upgrade() else { return };
                let on = !app.global::<Sys>().get_airplane_on();
                app.global::<Sys>().set_airplane_on(on);
                let _ = tx.send(RadioCommand::SetAirplane(on));
            });
        }
        {
            let weak = self.ui.clone();
            sys.on_toggle_dark(move || {
                let Some(app) = weak.upgrade() else { return };
                let dark = !app.global::<Sys>().get_dark_on();
                app.global::<Sys>().set_dark_on(dark);
                controls::set_dark_mode(dark);
            });
        }
        {
            let tx = self.brightness_tx.clone();
            let weak = self.ui.clone();
            sys.on_set_brightness(move |level| {
                if let Some(app) = weak.upgrade() {
                    app.global::<Sys>().set_brightness(level);
                }
                let _ = tx.send(BrightnessCommand::Set(level));
            });
        }
        {
            // Shown at once; Core Audio is set on the volume worker.
            let weak = self.ui.clone();
            let tx = self.volume_tx.clone();
            sys.on_set_volume(move |volume| {
                if let Some(app) = weak.upgrade() {
                    let sys = app.global::<Sys>();
                    sys.set_volume(volume);
                    if volume > 0.0 {
                        sys.set_muted(false);
                    }
                }
                let _ = tx.send(audio::VolumeSet::Master(volume));
            });
        }
        {
            let weak = self.ui.clone();
            sys.on_toggle_mute(move || {
                audio::toggle_master_mute();
                if let Some(app) = weak.upgrade() {
                    refresh_master(&app);
                }
            });
        }
        let closing = |f: fn()| {
            let notch = self.notch.clone();
            move || {
                notch.close();
                f();
            }
        };
        sys.on_screenshot(closing(|| controls::open_uri("ms-screenclip:")));
        sys.on_lock(closing(controls::lock));
        sys.on_sleep(closing(controls::sleep));
        sys.on_open_sound_settings(closing(|| controls::open_uri("ms-settings:sound")));
        sys.on_open_battery_settings(closing(|| controls::open_uri("ms-settings:batterysaver")));

        // Per-app volume
        let mixer = app.global::<Mixer>();
        {
            let live = Rc::downgrade(self);
            mixer.on_set_app_volume(move |key, volume| {
                let Some(live) = live.upgrade() else { return };
                for i in 0..live.mixer.row_count() {
                    if let Some(mut row) = live.mixer.row_data(i).filter(|r| r.key == key) {
                        row.volume = volume;
                        if volume > 0.0 {
                            row.muted = false;
                        }
                        live.mixer.set_row_data(i, row);
                    }
                }
                let _ = live.volume_tx.send(audio::VolumeSet::App(key.to_string(), volume));
            });
        }
        {
            let live = Rc::downgrade(self);
            mixer.on_toggle_app_mute(move |key| {
                audio::toggle_app_mute(&key);
                if let Some(live) = live.upgrade() {
                    live.refresh_audio();
                }
            });
        }
    }

    pub fn on_event(self: &Rc<Self>, event: Event) {
        match event {
            Event::Shown(panel) => {
                let first = self.shown.replace(Some(panel)).is_none();
                if first {
                    self.refresh_clock();
                    let weak = Rc::downgrade(self);
                    self.clock_timer
                        .start(TimerMode::Repeated, Duration::from_secs(1), move || {
                            if let Some(live) = weak.upgrade() {
                                live.refresh_clock();
                            }
                        });
                }

                let shows_media = matches!(
                    panel,
                    notch::PANEL_OVERVIEW | notch::PANEL_CONTROL_CENTER | notch::PANEL_MUSIC
                );
                if shows_media {
                    if let Some(app) = self.ui.upgrade() {
                        update_progress(&app);
                    }
                    if !self.media_timer.running() {
                        let weak = self.ui.clone();
                        self.media_timer
                            .start(TimerMode::Repeated, Duration::from_millis(500), move || {
                                if let Some(app) = weak.upgrade() {
                                    update_progress(&app);
                                }
                            });
                    }
                } else {
                    self.media_timer.stop();
                }

                let shows_audio = matches!(panel, notch::PANEL_CONTROL_CENTER | notch::PANEL_MIXER);
                if shows_audio {
                    self.refresh_audio();
                    if !self.audio_timer.running() {
                        let weak = Rc::downgrade(self);
                        self.audio_timer
                            .start(TimerMode::Repeated, Duration::from_secs(1), move || {
                                if let Some(live) = weak.upgrade() {
                                    live.refresh_audio();
                                }
                            });
                    }
                } else {
                    self.audio_timer.stop();
                }

                // Network changes are followed only while the Wi-Fi tile shows.
                let _ = self
                    .radios_tx
                    .send(RadioCommand::Watch(panel == notch::PANEL_CONTROL_CENTER));
                if panel == notch::PANEL_CONTROL_CENTER {
                    let _ = self.brightness_tx.send(BrightnessCommand::Refresh);
                    if let Some(app) = self.ui.upgrade() {
                        app.global::<Sys>().set_dark_on(system::apps_dark_mode());
                    }
                }
            }
            Event::Slid => {}
            Event::Closed => {
                let _ = self.radios_tx.send(RadioCommand::Watch(false));
                self.shown.set(None);
                self.clock_timer.stop();
                self.media_timer.stop();
                self.audio_timer.stop();
            }
        }
    }

    fn refresh_clock(&self) {
        let Some(app) = self.ui.upgrade() else { return };
        let sys = app.global::<Sys>();
        let (time, weekday, day_month) = system::clock();
        sys.set_time_text(time.into());
        sys.set_weekday_short(weekday.chars().take(3).collect::<String>().into());
        sys.set_weekday(weekday.into());
        sys.set_day_month(day_month.into());
        sys.set_seconds(system::local_now().1 as i32);
        match system::battery() {
            Some(b) => {
                sys.set_has_battery(true);
                sys.set_battery_percent(b.percent as i32);
                sys.set_charging(b.charging);
            }
            None => sys.set_has_battery(false),
        }
    }

    fn refresh_audio(&self) {
        let Some(app) = self.ui.upgrade() else { return };
        refresh_master(&app);
        if self.shown.get() != Some(notch::PANEL_MIXER) {
            return;
        }
        let apps: Vec<MixerApp> = audio::apps()
            .into_iter()
            .map(|a| {
                let icon = a.icon.as_ref().map(|icon| {
                    ICONS.with(|cache| {
                        cache
                            .borrow_mut()
                            .entry(a.key.clone())
                            .or_insert_with(|| {
                                let buf =
                                    SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&icon.rgba, icon.size, icon.size);
                                Image::from_rgba8(buf)
                            })
                            .clone()
                    })
                });
                MixerApp {
                    key: a.key.into(),
                    name: a.name.into(),
                    has_icon: icon.is_some(),
                    icon: icon.unwrap_or_default(),
                    volume: a.volume,
                    muted: a.muted,
                }
            })
            .collect();

        // Update rows in place so a slider being dragged is not rebuilt.
        let same_keys = self.mixer.row_count() == apps.len()
            && apps
                .iter()
                .enumerate()
                .all(|(i, a)| self.mixer.row_data(i).is_some_and(|r| r.key == a.key));
        if same_keys {
            for (i, a) in apps.into_iter().enumerate() {
                if self.mixer.row_data(i).as_ref() != Some(&a) {
                    self.mixer.set_row_data(i, a);
                }
            }
        } else {
            self.mixer.set_vec(apps);
        }
    }
}

fn refresh_master(app: &AppWindow) {
    let sys = app.global::<Sys>();
    match audio::master() {
        Some(m) => {
            sys.set_volume(m.volume);
            sys.set_muted(m.muted);
            sys.set_output_name(m.device.into());
        }
        None => {
            sys.set_volume(0.0);
            sys.set_output_name("No output".into());
        }
    }
}

fn apply_media(app: &AppWindow, s: media::Snapshot) {
    crate::hub::set_music_playing(s.has_session && s.playing);
    let m = app.global::<Media>();
    m.set_has_session(s.has_session);
    m.set_title(s.title.into());
    m.set_artist(s.artist.into());
    m.set_app(s.app.into());
    m.set_playing(s.playing);
    m.set_can_previous(s.can_previous);
    m.set_can_next(s.can_next);
    if let Some(art) = s.new_art {
        match art {
            Some(a) => {
                let buf = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&a.rgba, a.width, a.height);
                m.set_art(Image::from_rgba8(buf));
                m.set_has_art(true);
                m.set_tint(Color::from_rgb_u8(a.tint.0, a.tint.1, a.tint.2));
                m.set_accent(Color::from_rgb_u8(a.accent.0, a.accent.1, a.accent.2));
            }
            None => {
                m.set_art(Image::default());
                m.set_has_art(false);
                m.set_tint(DEFAULT_TINT);
                m.set_accent(Color::from_rgb_u8(0xFF, 0x37, 0x5F));
            }
        }
    }
    PLAYBACK.with(|p| {
        *p.borrow_mut() = Playback {
            position: s.position,
            duration: s.duration,
            at: Some(Instant::now()),
            playing: s.playing,
        }
    });
    update_progress(app);
}

fn update_progress(app: &AppWindow) {
    let (position, duration) = PLAYBACK.with(|p| {
        let p = p.borrow();
        (p.now(), p.duration)
    });
    let m = app.global::<Media>();
    if duration > 0.0 {
        m.set_progress((position / duration) as f32);
        m.set_elapsed(format_time(position).into());
        m.set_remaining(format!("-{}", format_time(duration - position)).into());
    } else {
        m.set_progress(0.0);
        m.set_elapsed("".into());
        m.set_remaining("".into());
    }
}

fn format_time(seconds: f64) -> String {
    let s = seconds.max(0.0).round() as u64;
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}
