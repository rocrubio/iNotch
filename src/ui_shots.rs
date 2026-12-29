//! Renders the notch panels and the Settings window to PNGs in
//! `target\ui-shots`, with made-up data, using Slint's software renderer:
//! `cargo test ui_shots -- --ignored`.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use slint::platform::software_renderer::{MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType};
use slint::platform::{Platform, PlatformError, PointerEventButton, WindowAdapter, WindowEvent};
use slint::{ComponentHandle, Image, LogicalPosition, ModelRc, PhysicalSize, Rgba8Pixel, SharedPixelBuffer, VecModel};

use crate::imaging::{self, Pixels};
use crate::notch::{self, PANELS};
use crate::{
    AppWindow, CityItem, ClipItem, HourItem, Media, PanelItem, PanelRow, SettingsWindow, Sys, Theme, Timers, Weather,
};

thread_local! {
    static TIME: Cell<Duration> = const { Cell::new(Duration::ZERO) };
    static LAST_WINDOW: RefCell<Option<Rc<MinimalSoftwareWindow>>> = const { RefCell::new(None) };
}

struct Shots;

impl Platform for Shots {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        LAST_WINDOW.with(|w| *w.borrow_mut() = Some(window.clone()));
        Ok(window)
    }

    fn duration_since_start(&self) -> Duration {
        TIME.with(Cell::get)
    }
}

/// Lets animations and `changed` handlers finish.
fn settle() {
    TIME.with(|t| t.set(t.get() + Duration::from_secs(2)));
    slint::platform::update_timers_and_animations();
}

/// A rendered picture in BGRA.
#[derive(Clone)]
struct Picture {
    width: u32,
    height: u32,
    bgra: Vec<u8>,
}

impl Picture {
    fn filled(width: u32, height: u32, rgb: (u8, u8, u8)) -> Picture {
        Picture {
            width,
            height,
            bgra: [rgb.2, rgb.1, rgb.0, 255].repeat((width * height) as usize),
        }
    }

    fn paste(&mut self, other: &Picture, x: u32, y: u32) {
        for row in 0..other.height.min(self.height.saturating_sub(y)) {
            let len = other.width.min(self.width.saturating_sub(x)) as usize * 4;
            let from = (row * other.width) as usize * 4;
            let to = ((y + row) * self.width + x) as usize * 4;
            self.bgra[to..to + len].copy_from_slice(&other.bgra[from..from + len]);
        }
    }

    fn crop(&self, x: u32, y: u32, width: u32, height: u32) -> Picture {
        let (width, height) = (width.min(self.width - x), height.min(self.height - y));
        let mut out = Picture::filled(width, height, (0, 0, 0));
        for row in 0..height {
            let from = ((y + row) * self.width + x) as usize * 4;
            let to = (row * width) as usize * 4;
            out.bgra[to..to + width as usize * 4].copy_from_slice(&self.bgra[from..from + width as usize * 4]);
        }
        out
    }

    fn save(&self, name: &str) {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/ui-shots");
        std::fs::create_dir_all(&dir).unwrap();
        let png = imaging::png_from_pixels(&Pixels {
            width: self.width,
            height: self.height,
            bgra: self.bgra.clone(),
        })
        .unwrap();
        std::fs::write(dir.join(format!("{name}.png")), png).unwrap();
    }

    /// Pictures side by side in `columns`, on grey: an overview of variants.
    fn sheet(pictures: &[Picture], columns: usize, name: &str) {
        const GAP: u32 = 12;
        let width = pictures.iter().map(|p| p.width).max().unwrap();
        let height = pictures.iter().map(|p| p.height).max().unwrap();
        let rows = pictures.len().div_ceil(columns) as u32;
        let mut sheet = Picture::filled(
            GAP + columns as u32 * (width + GAP),
            GAP + rows * (height + GAP),
            (128, 128, 128),
        );
        for (i, p) in pictures.iter().enumerate() {
            let (col, row) = ((i % columns) as u32, (i / columns) as u32);
            sheet.paste(p, GAP + col * (width + GAP), GAP + row * (height + GAP));
        }
        sheet.save(name);
    }
}

/// A component with the window it renders into.
struct Stage<T> {
    ui: T,
    window: Rc<MinimalSoftwareWindow>,
    scale: f32,
}

impl<T: ComponentHandle> Stage<T> {
    fn new(create: impl FnOnce() -> Result<T, PlatformError>, width: f32, height: f32, scale: f32) -> Stage<T> {
        let ui = create().unwrap();
        let window = LAST_WINDOW.with(|w| w.borrow_mut().take()).unwrap();
        window.dispatch_event(WindowEvent::ScaleFactorChanged { scale_factor: scale });
        window.set_size(PhysicalSize::new(
            (width * scale).round() as u32,
            (height * scale).round() as u32,
        ));
        ui.show().unwrap();
        Stage { ui, window, scale }
    }

    /// Renders over a desktop-like blue.
    fn render(&self) -> Picture {
        let size = self.window.size();
        let mut pixels = vec![PremultipliedRgbaColor::default(); (size.width * size.height) as usize];
        for _ in 0..3 {
            settle();
            self.window.request_redraw();
            self.window.draw_if_needed(|renderer| {
                renderer.render(&mut pixels, size.width as usize);
            });
        }
        let under = |c: u8, a: u8, bg: u16| (c as u16 + (bg * (255 - a as u16) + 127) / 255).min(255) as u8;
        let bgra = pixels
            .iter()
            .flat_map(|p| {
                [
                    under(p.blue, p.alpha, 150),
                    under(p.green, p.alpha, 110),
                    under(p.red, p.alpha, 78),
                    255,
                ]
            })
            .collect();
        Picture {
            width: size.width,
            height: size.height,
            bgra,
        }
    }

    fn point(&self, x: f32, y: f32) {
        self.window.dispatch_event(WindowEvent::PointerMoved {
            position: LogicalPosition::new(x, y),
        });
    }

    fn click(&self, x: f32, y: f32) {
        let position = LogicalPosition::new(x, y);
        let button = PointerEventButton::Left;
        self.point(x, y);
        self.window
            .dispatch_event(WindowEvent::PointerPressed { position, button });
        self.window
            .dispatch_event(WindowEvent::PointerReleased { position, button });
    }
}

#[derive(Clone, Copy)]
struct Look {
    name: &'static str,
    light: bool,
    mono: bool,
    accent: i32,
}

const DARK: Look = Look {
    name: "dark",
    light: false,
    mono: false,
    accent: -1,
};
const LIGHT: Look = Look {
    name: "light",
    light: true,
    ..DARK
};
const BW_DARK: Look = Look {
    name: "bw-dark",
    mono: true,
    ..DARK
};
const BW_LIGHT: Look = Look {
    name: "bw-light",
    mono: true,
    ..LIGHT
};
const PURPLE_DARK: Look = Look {
    name: "purple-dark",
    accent: 8,
    ..DARK
};
const PURPLE_LIGHT: Look = Look {
    name: "purple-light",
    accent: 8,
    ..LIGHT
};
const LOOKS: [Look; 6] = [DARK, LIGHT, BW_DARK, BW_LIGHT, PURPLE_DARK, PURPLE_LIGHT];

fn percent(scale: f32) -> u32 {
    (scale * 100.0) as u32
}

fn model<T: Clone + 'static>(items: Vec<T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(items))
}

/// Made-up album art: a two-colour sweep.
fn art() -> Image {
    let mut buffer = SharedPixelBuffer::<Rgba8Pixel>::new(96, 96);
    for (i, p) in buffer.make_mut_slice().iter_mut().enumerate() {
        let t = ((i % 96 + i / 96) * 255 / 190) as u8;
        *p = Rgba8Pixel {
            r: 255 - t / 2,
            g: 110 + t / 3,
            b: 90 + t / 2,
            a: 255,
        };
    }
    Image::from_rgba8(buffer)
}

/// The open notch showing `panel`, filled with invented data.
fn notch_stage(look: Look, scale: f32, panel: i32) -> Stage<AppWindow> {
    let stage = Stage::new(AppWindow::new, notch::CANVAS_W, notch::CANVAS_H, scale);
    let app = &stage.ui;
    app.set_panels(model(PANELS.iter().map(|p| PanelItem { height: p.height }).collect()));
    app.set_tabs(model(notch::panel_order(&[])));
    app.set_current_panel(panel);
    app.set_mode(2);
    let theme = app.global::<Theme>();
    theme.set_light(look.light);
    theme.set_mono(look.mono);
    theme.set_accent(look.accent);

    let sys = app.global::<Sys>();
    sys.set_time_text("09:41".into());
    sys.set_weekday("Tuesday".into());
    sys.set_weekday_short("Tue".into());
    sys.set_day_month("29 September".into());
    sys.set_seconds(10 * 3600 + 9 * 60 + 32);
    sys.set_has_battery(true);
    sys.set_battery_percent(87);
    sys.set_wifi_available(true);
    sys.set_wifi_on(true);
    sys.set_wifi_connected(true);
    sys.set_wifi_network("Home".into());
    sys.set_bt_available(true);
    sys.set_bt_on(true);
    sys.set_dark_on(!look.light);
    sys.set_brightness_available(true);
    sys.set_brightness(0.68);
    sys.set_volume(0.45);
    sys.set_output_name("Speakers (Studio Audio)".into());

    let weather = app.global::<Weather>();
    weather.set_has_city(true);
    weather.set_has_data(true);
    weather.set_city("Springfield".into());
    weather.set_temp("18°".into());
    weather.set_condition("Partly Cloudy".into());
    weather.set_glyph("\u{26C5}".into());
    weather.set_high_low("H:21°  L:12°".into());
    weather.set_sky(1);
    weather.set_hours(model(
        [("Now", "18°"), ("11", "19°"), ("12", "20°"), ("13", "21°")]
            .iter()
            .map(|&(label, temp)| HourItem {
                label: label.into(),
                glyph: "\u{2600}".into(),
                tint: 1,
                temp: temp.into(),
            })
            .collect(),
    ));
    let timers = app.global::<Timers>();
    timers.set_up_next_title("07:30".into());
    timers.set_up_next_detail("Alarm · in 9 h".into());
    music(app, true);
    stage
}

fn music(app: &AppWindow, on: bool) {
    let media = app.global::<Media>();
    media.set_has_session(on);
    media.set_playing(on);
    media.set_title("Paper Lanterns".into());
    media.set_artist("The Quiet Harbour".into());
    media.set_art(art());
    media.set_has_art(on);
    media.set_tint(slint::Color::from_rgb_u8(0x4A, 0x2A, 0x30));
}

/// The part of the canvas the open notch covers.
fn crop_notch(picture: &Picture, scale: f32, panel: i32) -> Picture {
    let px = |v: f32| (v * scale).round() as u32;
    let height = PANELS[panel as usize].height;
    picture.crop(px(94.0), 0, px(532.0), px(height + 10.0))
}

fn shoot_notch(stage: &Stage<AppWindow>, panel: i32, name: &str) -> Picture {
    let picture = crop_notch(&stage.render(), stage.scale, panel);
    picture.save(name);
    picture
}

fn overview() {
    let batteries: [(&str, i32, bool); 7] = [
        ("87", 87, false),
        ("100", 100, false),
        ("55-charging", 55, true),
        ("20", 20, false),
        ("9", 9, false),
        ("9-charging", 9, true),
        ("1", 1, false),
    ];
    for scale in [1.0, 1.5] {
        for look in LOOKS {
            let mut clocks = Vec::new();
            for analog in [false, true] {
                let clock = if analog { "analog" } else { "digital" };
                let stage = notch_stage(look, scale, notch::PANEL_OVERVIEW);
                stage.ui.global::<Sys>().set_analog_clock(analog);
                for (label, level, charging) in batteries.into_iter().chain([("100-charging", 100, true)]) {
                    stage.ui.global::<Sys>().set_battery_percent(level);
                    stage.ui.global::<Sys>().set_charging(charging);
                    let name = format!("overview-{clock}-{label}-{}-{}", look.name, percent(scale));
                    let picture = shoot_notch(&stage, notch::PANEL_OVERVIEW, &name);
                    // The clock card alone, for the battery sheet.
                    let px = |v: f32| (v * scale).round() as u32;
                    clocks.push(picture.crop(px(30.0), px(44.0), px(164.0), px(212.0)));
                }
            }
            Picture::sheet(&clocks, 8, &format!("sheet-battery-{}-{}", look.name, percent(scale)));
        }
    }
}

fn control_center() {
    type State = (&'static str, fn(&AppWindow));
    let states: [State; 7] = [
        ("music", |_| {}),
        ("no-music", |app| music(app, false)),
        ("long-names", |app| {
            let media = app.global::<Media>();
            media.set_title("An Unreasonably Long Song Title That Keeps Going (Remastered)".into());
            media.set_artist("The Extraordinarily Verbose Orchestra of the Northern Valleys".into());
            let sys = app.global::<Sys>();
            sys.set_wifi_network("Grandmother's Guest Network 5 GHz Upstairs".into());
            sys.set_output_name("Headphones (Very Long Bluetooth Device Name Stereo)".into());
        }),
        ("no-brightness", |app| {
            app.global::<Sys>().set_brightness_available(false)
        }),
        ("muted", |app| app.global::<Sys>().set_muted(true)),
        ("wifi-off", |app| {
            let sys = app.global::<Sys>();
            sys.set_wifi_on(false);
            sys.set_bt_on(false);
            sys.set_airplane_on(true);
        }),
        ("no-radios", |app| {
            let sys = app.global::<Sys>();
            sys.set_wifi_available(false);
            sys.set_bt_available(false);
            sys.set_volume(0.0);
            sys.set_brightness(1.0);
        }),
    ];
    for scale in [1.0, 1.5] {
        for look in LOOKS {
            let mut all = Vec::new();
            for (label, set) in states {
                let stage = notch_stage(look, scale, notch::PANEL_CONTROL_CENTER);
                set(&stage.ui);
                let name = format!("control-center-{label}-{}-{}", look.name, percent(scale));
                all.push(shoot_notch(&stage, notch::PANEL_CONTROL_CENTER, &name));
            }
            Picture::sheet(
                &all,
                2,
                &format!("sheet-control-center-{}-{}", look.name, percent(scale)),
            );
        }
    }
    // The Mixer shares the Control Center's sliders.
    for look in [DARK, LIGHT] {
        let stage = notch_stage(look, 1.0, notch::PANEL_MIXER);
        shoot_notch(&stage, notch::PANEL_MIXER, &format!("mixer-{}-100", look.name));
    }
}

const PAGE_NAMES: [&str; 8] = [
    "general",
    "appearance",
    "panels",
    "weather",
    "ask",
    "clipboard",
    "notifications",
    "about",
];

fn settings_stage(dark: bool, scale: f32, width: f32, height: f32) -> Stage<SettingsWindow> {
    let stage = Stage::new(SettingsWindow::new, width, height, scale);
    let w = &stage.ui;
    w.set_dark(dark);
    w.set_version(env!("CARGO_PKG_VERSION").into());
    w.set_panels(model(
        PANELS
            .iter()
            .enumerate()
            .map(|(id, p)| PanelRow {
                id: id as i32,
                label: p.label.into(),
                accent: slint::Color::from_rgb_u8(p.accent.0, p.accent.1, p.accent.2),
                shown: true,
            })
            .collect(),
    ));
    w.set_show_tray_icon(true);
    w.set_start_with_windows(true);
    w.set_accent(-1);
    w.set_city_name("Springfield, Examplia".into());
    w.set_ask_model("openrouter/auto".into());
    w.set_clip_count(7);
    w.set_clip_kept(model(vec![
        ClipItem {
            id: 1,
            preview: "Shopping list: oats, lemons, coffee".into(),
            ..Default::default()
        },
        ClipItem {
            id: 2,
            preview: "Image".into(),
            detail: "1280 × 720".into(),
            ..Default::default()
        },
    ]));
    stage
}

fn settings() {
    for dark in [true, false] {
        let theme = if dark { "dark" } else { "light" };
        for scale in [1.0, 1.5] {
            let mut pages = Vec::new();
            let stage = settings_stage(dark, scale, 780.0, 560.0);
            for (section, page) in PAGE_NAMES.iter().enumerate() {
                stage.ui.set_section(section as i32);
                let picture = stage.render();
                picture.save(&format!("settings-{page}-{theme}-{}", percent(scale)));
                pages.push(picture);
            }
            Picture::sheet(&pages, 2, &format!("sheet-settings-{theme}-{}", percent(scale)));

            let mut extra = Vec::new();
            let mut shoot = |stage: &Stage<SettingsWindow>, name: &str| {
                let picture = stage.render();
                picture.save(&format!("settings-{name}-{theme}-{}", percent(scale)));
                extra.push(picture);
            };

            // Search, with matches and without.
            for (name, query) in [("search", "no"), ("search-none", "zebra")] {
                let stage = settings_stage(dark, scale, 780.0, 560.0);
                stage.ui.set_search(query.into());
                stage.ui.set_search_hits(model(
                    crate::search::search(query)
                        .into_iter()
                        .map(|h| crate::SearchHit {
                            page: h.page as i32,
                            label: h.setting.into(),
                        })
                        .collect(),
                ));
                shoot(&stage, name);
            }

            // Pointer over the window buttons; inactive window; Always visible.
            let stage = settings_stage(dark, scale, 780.0, 560.0);
            stage.render();
            stage.point(780.0 - 26.0, 28.0);
            shoot(&stage, "buttons-hover");
            let stage = settings_stage(dark, scale, 780.0, 560.0);
            stage.ui.set_window_active(false);
            stage.ui.set_visibility_mode(1);
            stage.ui.set_hide_during_music(true);
            shoot(&stage, "inactive");

            // Black & White and an accent on the Appearance page.
            let stage = settings_stage(dark, scale, 780.0, 560.0);
            stage.ui.set_section(1);
            stage.ui.set_monochrome(true);
            stage.ui.set_light_notch(!dark);
            shoot(&stage, "appearance-bw");
            stage.ui.set_monochrome(false);
            stage.ui.set_accent(8);
            shoot(&stage, "appearance-purple");

            // An open pop-up menu.
            let stage = settings_stage(dark, scale, 780.0, 560.0);
            stage.ui.set_section(4);
            stage.ui.set_ask_provider(1);
            stage.render();
            stage.click(720.0, 76.0);
            shoot(&stage, "menu");

            // Custom provider with a saved key; a city search; notifications refused.
            let stage = settings_stage(dark, scale, 780.0, 560.0);
            stage.ui.set_section(4);
            stage.ui.set_ask_provider(3);
            stage.ui.set_ask_has_key(true);
            shoot(&stage, "ask-custom");
            stage.ui.set_section(3);
            stage.ui.set_city_results(model(vec![
                CityItem {
                    name: "Springfield".into(),
                    detail: "Examplia".into(),
                },
                CityItem {
                    name: "Springfield Heights".into(),
                    detail: "North District, Examplia".into(),
                },
            ]));
            shoot(&stage, "weather-results");
            stage.ui.set_section(6);
            stage.ui.set_notify_access(2);
            shoot(&stage, "notifications-off");

            // Maximised and at the minimum size.
            let stage = settings_stage(dark, scale, 700.0, 500.0);
            shoot(&stage, "minimum");
            let stage = settings_stage(dark, scale, 1280.0, 680.0);
            stage.ui.set_is_maximized(true);
            shoot(&stage, "maximized");
            Picture::sheet(&extra, 2, &format!("sheet-settings-extra-{theme}-{}", percent(scale)));

            // First-run setup.
            let mut steps = Vec::new();
            for step in 0..6 {
                let stage = settings_stage(dark, scale, 780.0, 560.0);
                stage.ui.set_setup_step(step);
                if step == 3 {
                    stage.ui.set_city_results(model(vec![CityItem {
                        name: "Springfield".into(),
                        detail: "Examplia".into(),
                    }]));
                }
                stage.ui.set_notify_access(if step == 4 { 0 } else { 1 });
                let picture = stage.render();
                picture.save(&format!("settings-setup-{step}-{theme}-{}", percent(scale)));
                steps.push(picture);
            }
            Picture::sheet(&steps, 2, &format!("sheet-setup-{theme}-{}", percent(scale)));
        }
    }
}

#[test]
#[ignore = "writes PNGs to target\\ui-shots; run with --ignored"]
fn ui_shots() {
    unsafe {
        let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
    }
    slint::platform::set_platform(Box::new(Shots)).unwrap();
    overview();
    control_center();
    settings();
}
