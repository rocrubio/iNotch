#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod ask;
mod audio;
mod clips;
mod clock;
mod config;
mod controls;
mod desk;
mod hardware;
mod hub;
mod imaging;
mod live;
mod media;
mod net;
mod notch;
mod notices;
mod platform;
mod search;
mod shelf;
mod system;
mod tray;
#[cfg(test)]
mod ui_shots;
mod weather;

use std::cell::RefCell;
use std::rc::Rc;

use slint::ComponentHandle;
use windows::core::w;
use windows::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS, HANDLE};
use windows::Win32::System::Ole::OleInitialize;
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::HiDpi::{SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};

use config::{Settings, Visibility};
use platform::{Kind, WindowChange};

slint::include_modules!();

/// Holds the single-instance mutex for the lifetime of the process.
fn single_instance() -> Option<HANDLE> {
    unsafe {
        let handle = CreateMutexW(None, true, w!("Local\\iNotch.SingleInstance")).ok()?;
        if GetLastError() == ERROR_ALREADY_EXISTS {
            return None;
        }
        Some(handle)
    }
}

/// Release builds have no console: record panics in %APPDATA%\iNotch\crash.log.
fn install_crash_log() {
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let dir = config::data_dir();
        let _ = std::fs::create_dir_all(&dir);
        let thread = std::thread::current().name().unwrap_or("?").to_string();
        let trace = std::backtrace::Backtrace::force_capture();
        let line = format!(
            "[{:?}] thread '{thread}': {info}
{trace}

",
            std::time::SystemTime::now()
        );
        use std::io::Write;
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(dir.join("crash.log"))
        {
            let _ = f.write_all(line.as_bytes());
        }
        default(info);
    }));
}

/// Settings follows Windows' light or dark mode.
fn follow_theme(window: &SettingsWindow) {
    let dark = system::apps_dark_mode();
    window.set_dark(dark);
    platform::set_dark_frame(window.window(), dark);
}

/// The Settings window's first size and place: 780 x 560, or as much of the
/// work area (left, top, width, height in pixels) as there is, centred in it.
fn first_placement(work: (i32, i32, i32, i32), scale: f32) -> (slint::LogicalSize, slint::PhysicalPosition) {
    let (left, top, width, height) = work;
    let size = slint::LogicalSize::new(780f32.min(width as f32 / scale), 560f32.min(height as f32 / scale));
    let x = left + (width - (size.width * scale).round() as i32) / 2;
    let y = top + (height - (size.height * scale).round() as i32) / 2;
    (size, slint::PhysicalPosition::new(x, y))
}

/// Whether (x, y), in logical pixels, drags the Settings window: its top area,
/// except the window buttons, the sidebar's search field and list, and all of
/// it while a pop-up menu is open.
fn in_caption(w: &SettingsWindow, x: f32, y: f32) -> bool {
    let width = w.window().size().to_logical(w.window().scale_factor()).width;
    // The sidebar, from the search field down. The setup steps have none.
    let in_sidebar = w.get_search_height() > 0.0 && x >= w.get_search_x() && x < w.get_sidebar_width() && {
        let search_end = w.get_search_y() + w.get_search_height();
        let in_search = y >= w.get_search_y() && x < w.get_search_x() + w.get_search_width();
        y >= search_end + 8.0 || (in_search && y < search_end)
    };
    !w.get_menu_open() && y < w.get_caption_height() && x < width - w.get_buttons_width() && !in_sidebar
}

/// The Settings window's own title bar, window buttons and search.
fn wire_frame(window: &SettingsWindow) {
    let weak = window.as_weak();
    platform::set_caption(window.window(), move |x, y| {
        weak.upgrade().is_some_and(|w| in_caption(&w, x, y))
    });
    let weak = window.as_weak();
    platform::on_window_change(window.window(), move |change| {
        let Some(w) = weak.upgrade() else { return };
        match change {
            WindowChange::Active(active) => w.set_window_active(active),
            WindowChange::Maximized(maximized) => w.set_is_maximized(maximized),
            WindowChange::Settings => follow_theme(&w),
            WindowChange::Scale => {}
        }
    });
    let weak = window.as_weak();
    window.on_minimize(move || {
        if let Some(w) = weak.upgrade() {
            platform::minimize(w.window());
        }
    });
    let weak = window.as_weak();
    window.on_toggle_maximize(move || {
        if let Some(w) = weak.upgrade() {
            platform::toggle_maximized(w.window());
        }
    });
    let weak = window.as_weak();
    window.on_close_window(move || {
        if let Some(w) = weak.upgrade() {
            platform::close(w.window());
        }
    });
    let weak = window.as_weak();
    window.on_search_edited(move |query| {
        if let Some(w) = weak.upgrade() {
            show_search(&w, &query);
        }
    });
}

fn show_search(window: &SettingsWindow, query: &str) {
    let hits: Vec<SearchHit> = search::search(query)
        .into_iter()
        .map(|hit| SearchHit {
            page: hit.page as i32,
            label: hit.setting.into(),
        })
        .collect();
    window.set_search_hits(slint::ModelRc::new(slint::VecModel::from(hits)));
}

fn main() -> Result<(), slint::PlatformError> {
    // The Hardware panel's sampler runs as a child process of the app.
    if std::env::args().nth(1).as_deref() == Some(hardware::SAMPLER_SWITCH) {
        hardware::sampler_process();
        return Ok(());
    }
    install_crash_log();
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    let Some(_instance) = single_instance() else {
        return Ok(());
    };

    slint::platform::set_platform(Box::new(platform::Win32Platform::new()))
        .map_err(|e| slint::PlatformError::Other(e.to_string()))?;

    // The UI thread is an OLE apartment: Core Audio, drag and drop, shell items.
    unsafe {
        let _ = OleInitialize(None);
    }

    let settings = Rc::new(RefCell::new(Settings::load()));

    let app = platform::with_kind(Kind::Overlay, AppWindow::new)?;
    let settings_window = platform::with_kind(Kind::Normal, SettingsWindow::new)?;
    let notch = notch::Notch::new(&app, settings.borrow().visibility);
    {
        let s = settings.borrow();
        let theme = app.global::<Theme>();
        theme.set_mono(s.monochrome);
        theme.set_light(s.light);
        theme.set_accent(s.accent.clamp(-1, 9));
        app.global::<Sys>().set_analog_clock(s.analog_clock);
    }
    let hub = hub::Hub::start(&app, notch.clone());
    hub.set_hide_during_music(settings.borrow().hide_during_music);
    let live = live::Live::start(&app, notch.clone());
    let desk = desk::Desk::start(&app);
    let clipboard = clips::Clipboard::start(&app);
    let _shelf = shelf::Shelf::start(&app, notch.clone());
    let weather = {
        let s = settings.borrow();
        weather::Weather::start(&app, &settings_window, s.city.clone(), s.fahrenheit)
    };
    let hardware = hardware::Hardware::start(&app);
    let ask = ask::Ask::start(&app, &settings_window, settings.clone());
    {
        let (live, hub, desk, clipboard) = (live.clone(), hub.clone(), desk.clone(), clipboard.clone());
        let weather = weather.clone();
        notch.set_listener(move |event| {
            live.on_event(event);
            hub.on_event(event);
            desk.on_event(event);
            weather.on_event(event);
            hardware.on_event(event);
            ask.on_event(event);
            if let notch::Event::Shown(notch::PANEL_CLIPBOARD) = event {
                clipboard.refresh();
            }
        });
    }
    {
        let typing = app.global::<Typing>();
        let n = notch.clone();
        typing.on_focused(move || n.begin_typing());
        let n = notch.clone();
        typing.on_escape(move || n.close());
    }

    // --- Notch callbacks -------------------------------------------------
    {
        let (n, hub) = (notch.clone(), hub.clone());
        app.on_notch_clicked(move || {
            // A click on a live activity opens its panel.
            let target = hub.click_target();
            n.open();
            if let Some(panel) = target {
                n.show_panel(panel);
            }
        });
    }
    {
        let n = notch.clone();
        app.on_pin_clicked(move || n.toggle_pin());
    }
    {
        let n = notch.clone();
        app.on_panel_clicked(move |index| n.show_panel(index));
    }
    // A new display scale: the notch is put back at the top centre (WM_DISPLAYCHANGE
    // may not follow, or may have come first).
    {
        let n = notch.clone();
        platform::on_window_change(app.window(), move |change| {
            if change == WindowChange::Scale {
                let n = n.clone();
                slint::Timer::single_shot(std::time::Duration::ZERO, move || n.place());
            }
        });
    }
    let icons = system::icon_font();
    app.global::<Theme>().set_icons(icons.into());
    settings_window.set_icon_font(icons.into());
    wire_frame(&settings_window);
    let open_settings = {
        let window = settings_window.as_weak();
        let settings = settings.clone();
        let placed = Rc::new(std::cell::Cell::new(false));
        move || {
            let Some(window) = window.upgrade() else { return };
            let s = settings.borrow();
            follow_theme(&window);
            window.invoke_page_shown(window.get_section());
            if !placed.replace(true) {
                // First opening: a comfortable size, centred on the main screen.
                let (work, scale) = system::primary_work_area();
                let (size, position) = first_placement(work, scale);
                window.window().set_size(size);
                window.window().set_position(position);
            }
            window.set_visibility_mode(if s.visibility == Visibility::Always { 1 } else { 0 });
            window.set_start_with_windows(system::autostart_enabled());
            window.set_monochrome(s.monochrome);
            window.set_light_notch(s.light);
            window.set_accent(s.accent.clamp(-1, 9));
            window.set_analog_clock(s.analog_clock);
            window.set_show_tray_icon(s.show_tray_icon);
            window.set_hide_during_music(s.hide_during_music);
            let _ = window.show();
            platform::bring_to_front(window.window());
        }
    };
    {
        let open_settings = open_settings.clone();
        let n = notch.clone();
        app.on_settings_clicked(move || {
            n.close();
            open_settings();
        });
    }
    app.on_quit_clicked(platform::quit);
    {
        let open_settings = open_settings.clone();
        let n = notch.clone();
        let window = settings_window.as_weak();
        app.global::<Weather>().on_open_settings(move || {
            n.close();
            open_settings();
            if let Some(w) = window.upgrade() {
                w.set_section(3);
            }
        });
    }
    {
        let open_settings = open_settings.clone();
        let n = notch.clone();
        let window = settings_window.as_weak();
        app.global::<Ask>().on_open_settings(move || {
            n.close();
            open_settings();
            if let Some(w) = window.upgrade() {
                w.set_section(4);
            }
        });
    }

    // --- Settings callbacks ----------------------------------------------
    settings_window.set_version(env!("CARGO_PKG_VERSION").into());
    clipboard.attach_settings(&settings_window);
    settings_window.on_open_notification_settings(|| controls::open_uri("ms-settings:privacy-notifications"));
    {
        let (ui, sw, clipboard) = (app.as_weak(), settings_window.as_weak(), clipboard.clone());
        settings_window.on_page_shown(move |_| {
            if let (Some(ui), Some(sw)) = (ui.upgrade(), sw.upgrade()) {
                sw.set_notify_access(ui.global::<Notices>().get_access());
            }
            clipboard.refresh();
        });
    }

    // Panel order and visibility: the notch's panel row and Settings › Panels.
    let show_panels: Rc<dyn Fn()> = {
        let (settings, sw, ui) = (settings.clone(), settings_window.as_weak(), app.as_weak());
        Rc::new(move || {
            let s = settings.borrow();
            let order = notch::panel_order(&s.panel_order);
            let shown = |id: i32| id == notch::PANEL_OVERVIEW || !s.hidden_panels.contains(&id);
            if let Some(ui) = ui.upgrade() {
                let tabs: Vec<i32> = order.iter().copied().filter(|&id| shown(id)).collect();
                ui.set_tabs(slint::ModelRc::new(slint::VecModel::from(tabs)));
            }
            if let Some(w) = sw.upgrade() {
                let rows: Vec<PanelRow> = order
                    .iter()
                    .map(|&id| {
                        let p = &notch::PANELS[id as usize];
                        PanelRow {
                            id,
                            label: p.label.into(),
                            accent: slint::Color::from_rgb_u8(p.accent.0, p.accent.1, p.accent.2),
                            shown: shown(id),
                        }
                    })
                    .collect();
                w.set_panels(slint::ModelRc::new(slint::VecModel::from(rows)));
            }
        })
    };
    show_panels();
    {
        let (st, show) = (settings.clone(), show_panels.clone());
        settings_window.on_panel_moved(move |from, to| {
            {
                let mut s = st.borrow_mut();
                let mut order = notch::panel_order(&s.panel_order);
                // Overview (position 0) stays first.
                let valid = |p: i32| p >= 1 && (p as usize) < order.len();
                if from != to && valid(from) && valid(to) {
                    let id = order.remove(from as usize);
                    order.insert(to as usize, id);
                    s.panel_order = order;
                    s.save();
                }
            }
            show();
        });
        let (st, show) = (settings.clone(), show_panels.clone());
        settings_window.on_panel_shown(move |position, on| {
            {
                let mut s = st.borrow_mut();
                let order = notch::panel_order(&s.panel_order);
                if let Some(&id) = order.get(position as usize).filter(|&&id| id != notch::PANEL_OVERVIEW) {
                    s.hidden_panels.retain(|&h| h != id);
                    if !on {
                        s.hidden_panels.push(id);
                    }
                    s.save();
                }
            }
            show();
        });
    }
    {
        let settings = settings.clone();
        let n = notch.clone();
        settings_window.on_visibility_changed(move |index| {
            let visibility = if index == 1 {
                Visibility::Always
            } else {
                Visibility::AutoHide
            };
            settings.borrow_mut().visibility = visibility;
            settings.borrow().save();
            n.set_visibility(visibility);
        });
    }
    settings_window.on_start_with_windows_changed(system::set_autostart);
    {
        let (settings, hub) = (settings.clone(), hub.clone());
        settings_window.on_hide_during_music_changed(move |on| {
            settings.borrow_mut().hide_during_music = on;
            settings.borrow().save();
            hub.set_hide_during_music(on);
        });
    }
    {
        let w = weather.clone();
        settings_window.on_city_search(move |query| w.search(&query));
        let (w, s) = (weather.clone(), settings.clone());
        settings_window.on_city_picked(move |index| {
            if let Some(city) = w.pick(index.max(0) as usize) {
                s.borrow_mut().city = Some(city);
                s.borrow().save();
            }
        });
        let (w, s) = (weather.clone(), settings.clone());
        settings_window.on_units_changed(move |fahrenheit| {
            s.borrow_mut().fahrenheit = fahrenheit;
            s.borrow().save();
            w.set_fahrenheit(fahrenheit);
        });
    }
    {
        let settings = settings.clone();
        let ui = app.as_weak();
        settings_window.on_monochrome_changed(move |on| {
            settings.borrow_mut().monochrome = on;
            settings.borrow().save();
            if let Some(ui) = ui.upgrade() {
                ui.global::<Theme>().set_mono(on);
            }
        });
    }
    {
        let settings = settings.clone();
        let ui = app.as_weak();
        settings_window.on_light_notch_changed(move |on| {
            settings.borrow_mut().light = on;
            settings.borrow().save();
            if let Some(ui) = ui.upgrade() {
                ui.global::<Theme>().set_light(on);
            }
        });
    }
    {
        let settings = settings.clone();
        let ui = app.as_weak();
        settings_window.on_analog_clock_changed({
            let settings = settings.clone();
            let ui = app.as_weak();
            move |on| {
                settings.borrow_mut().analog_clock = on;
                settings.borrow().save();
                if let Some(ui) = ui.upgrade() {
                    ui.global::<Sys>().set_analog_clock(on);
                }
            }
        });
        settings_window.on_accent_changed(move |accent| {
            settings.borrow_mut().accent = accent;
            settings.borrow().save();
            if let Some(ui) = ui.upgrade() {
                ui.global::<Theme>().set_accent(accent);
            }
        });
    }
    {
        let settings = settings.clone();
        settings_window.on_show_tray_icon_changed(move |on| {
            settings.borrow_mut().show_tray_icon = on;
            settings.borrow().save();
            tray::set_icon_visible(on);
        });
    }

    // --- Tray icon + hotkey ----------------------------------------------
    {
        let n = notch.clone();
        let hub = hub.clone();
        let open_settings = open_settings.clone();
        let hotkey_ok = tray::init(
            settings.borrow().show_tray_icon,
            tray::TrayOptions {
                autostart_checked: Box::new(system::autostart_enabled),
            },
            move |event| match event {
                tray::TrayEvent::Open => n.open_sticky(),
                tray::TrayEvent::Hotkey => n.toggle(),
                tray::TrayEvent::Settings => open_settings(),
                tray::TrayEvent::ToggleAutostart => system::set_autostart(!system::autostart_enabled()),
                tray::TrayEvent::Quit => platform::quit(),
                tray::TrayEvent::DisplayChanged => n.place(),
                tray::TrayEvent::PowerChanged => hub.power_changed(),
            },
        );
        if !hotkey_ok {
            eprintln!("iNotch: Ctrl+Alt+Space is already used by another program");
        }
    }

    // --- First-run setup ---------------------------------------------------
    {
        let finish = {
            let (settings, sw) = (settings.clone(), settings_window.as_weak());
            move || {
                if let Some(w) = sw.upgrade() {
                    w.set_setup_step(-1);
                    w.set_section(0);
                }
                let mut s = settings.borrow_mut();
                if !s.setup_done {
                    s.setup_done = true;
                    s.save();
                }
            }
        };
        let (f, n, sw) = (finish.clone(), notch.clone(), settings_window.as_weak());
        settings_window.on_setup_finished(move || {
            f();
            if let Some(w) = sw.upgrade() {
                let _ = w.hide();
            }
            n.open_sticky();
        });
        // Closing the window ends the setup too: it isn't asked again.
        let sw = settings_window.as_weak();
        settings_window.window().on_close_requested(move || {
            if sw.upgrade().is_some_and(|w| w.get_setup_step() >= 0) {
                finish();
            }
            slint::CloseRequestResponse::HideWindow
        });
        if !settings.borrow().setup_done {
            settings_window.set_setup_step(0);
            open_settings();
        }
    }

    app.show()?;
    slint::run_event_loop()?;
    desk.on_event(notch::Event::Closed);
    clipboard.flush();
    tray::shutdown();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use slint::platform::{Key, PointerEventButton, WindowEvent};

    #[test]
    fn settings_opens_inside_the_work_area() {
        let place = |work, scale| {
            let (size, position) = first_placement(work, scale);
            (size.width, size.height, position.x, position.y)
        };
        assert_eq!(place((0, 0, 1920, 1040), 1.0), (780.0, 560.0, 570, 240));
        // 200 %: 560 would be 1120 pixels, taller than the screen.
        assert_eq!(place((0, 0, 1920, 1040), 2.0), (780.0, 520.0, 180, 0));
        assert_eq!(place((100, 40, 1366, 728), 2.0), (683.0, 364.0, 100, 40));
    }

    fn settle() {
        for _ in 0..6 {
            std::thread::sleep(std::time::Duration::from_millis(60));
            slint::platform::update_timers_and_animations();
        }
    }

    fn click(w: &SettingsWindow, x: f32, y: f32) {
        let position = slint::LogicalPosition::new(x, y);
        let button = PointerEventButton::Left;
        for event in [
            WindowEvent::PointerMoved { position },
            WindowEvent::PointerPressed { position, button },
            WindowEvent::PointerReleased { position, button },
        ] {
            w.window().dispatch_event(event);
        }
        settle();
    }

    /// An open menu reaches into the title bar: all of it must be clickable.
    #[test]
    fn an_open_menu_takes_the_title_bar() {
        platform::set_test_platform();
        let w = platform::with_kind(Kind::Normal, SettingsWindow::new).unwrap();
        w.window().set_size(slint::LogicalSize::new(780.0, 560.0));
        w.set_section(4);
        w.set_ask_provider(2);
        settle();
        assert!(in_caption(&w, 400.0, 20.0));
        assert!(in_caption(&w, 100.0, 8.0), "above the search field");
        assert!(!in_caption(&w, 60.0, 26.0), "the search field");
        assert!(!in_caption(&w, 100.0, 54.0), "the first sidebar item");

        // The provider menu opens upwards, its first item over the title bar.
        let open = |w: &SettingsWindow| {
            click(w, 720.0, 76.0);
            assert!(w.get_menu_open());
            assert!(!in_caption(w, 400.0, 20.0));
        };
        open(&w);
        click(&w, 665.0, 28.0);
        assert_eq!(w.get_ask_provider(), 0, "the first item was not clicked");
        assert!(!w.get_menu_open() && in_caption(&w, 400.0, 20.0));

        // A click outside and Escape close it without choosing.
        open(&w);
        click(&w, 400.0, 300.0);
        assert!(!w.get_menu_open());
        open(&w);
        let text: slint::SharedString = Key::Escape.into();
        w.window().dispatch_event(WindowEvent::KeyPressed { text });
        settle();
        assert!(!w.get_menu_open());
        assert_eq!(w.get_ask_provider(), 0);
    }

    /// The setup's menu has no fixed place: find it by clicking down its column.
    fn open_setup_menu(w: &SettingsWindow) {
        let step = w.get_setup_step();
        for y in (200..460).step_by(8) {
            click(w, 570.0, y as f32);
            assert_eq!(w.get_setup_step(), step);
            if w.get_menu_open() {
                return;
            }
        }
        panic!("no menu in setup step {step}");
    }

    /// A menu goes with its page: the title bar must work again afterwards.
    #[test]
    fn a_menu_does_not_outlive_its_page() {
        platform::set_test_platform();
        let w = platform::with_kind(Kind::Normal, SettingsWindow::new).unwrap();
        w.window().set_size(slint::LogicalSize::new(780.0, 560.0));
        w.set_section(4);
        w.set_ask_provider(2);
        settle();
        let open = |w: &SettingsWindow| {
            click(w, 720.0, 76.0);
            assert!(w.get_menu_open());
        };
        let closed = |w: &SettingsWindow| !w.get_menu_open() && in_caption(w, 400.0, 20.0);

        // The notch's Weather and Ask panels change the section.
        open(&w);
        w.set_section(0);
        settle();
        assert!(closed(&w), "section change");
        w.set_section(4);
        settle();
        assert!(closed(&w), "back on the menu's page");

        // Setup starting covers the page, which stays: its menu must close too.
        open(&w);
        w.set_setup_step(0);
        settle();
        assert!(closed(&w), "setup over the page");
        click(&w, 665.0, 28.0); // where the menu's first item was
        assert_eq!(w.get_ask_provider(), 2, "the menu is still there");

        // The setup's own menu, on a step change and when setup finishes.
        w.set_setup_step(2);
        settle();
        open_setup_menu(&w);
        w.set_setup_step(3);
        settle();
        assert!(closed(&w), "setup step change");
        w.set_setup_step(2);
        settle();
        open_setup_menu(&w);
        w.set_setup_step(-1);
        w.set_section(0);
        settle();
        assert!(closed(&w), "setup finished");
    }

    /// Hiding the window keeps the menu and the flag together.
    #[test]
    fn a_menu_and_its_flag_survive_hiding_together() {
        platform::set_test_platform();
        let w = platform::with_kind(Kind::Normal, SettingsWindow::new).unwrap();
        w.window().set_size(slint::LogicalSize::new(780.0, 560.0));
        w.set_section(4);
        w.set_ask_provider(2);
        settle();
        w.show().unwrap();
        click(&w, 720.0, 76.0);
        w.hide().unwrap();
        settle();
        w.show().unwrap();
        settle();
        assert!(w.get_menu_open() && !in_caption(&w, 400.0, 20.0));
        click(&w, 665.0, 28.0);
        assert_eq!(w.get_ask_provider(), 0, "the menu was gone");
        assert!(!w.get_menu_open() && in_caption(&w, 400.0, 20.0));
    }

    /// The theme reaches the very first frame: no flash of light in dark mode.
    #[test]
    fn the_first_frame_is_already_dark() {
        platform::set_test_platform();
        let w = platform::with_kind(Kind::Normal, SettingsWindow::new).unwrap();
        w.window().set_size(slint::LogicalSize::new(780.0, 560.0));
        w.set_dark(true);
        // No timers or `changed` handlers have run yet.
        let frame = w.window().take_snapshot().unwrap();
        let middle = frame.as_slice()[(frame.height() / 2 * frame.width() + frame.width() / 2) as usize];
        assert!(middle.r < 0x60 && middle.g < 0x60, "light: {middle:?}");
    }
}
