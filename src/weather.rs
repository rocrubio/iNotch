//! Weather from Open-Meteo (no API key): current conditions, the next 12 hours
//! and 7 days for one city the user picks in Settings.
//!
//! Fetched on a short-lived worker thread only when Overview or Weather is shown
//! and the last result is older than 15 minutes. The last result is cached in
//! `weather.json`, so the notch shows it at once after a restart.

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use slint::{ComponentHandle, ModelRc, Timer, VecModel};

use crate::config;
use crate::net;
use crate::notch::{self, Event};
use crate::system;
use crate::{AppWindow, CityItem, DayItem, HourItem, SettingsWindow, Weather as WeatherGlobal};

const CACHE: &str = "weather.json";
const STALE_AFTER: i64 = 15 * 60;
/// After a failure, wait a bit before trying again on the next show.
const RETRY_AFTER: i64 = 60;

#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
pub struct City {
    pub name: String,
    pub detail: String,
    pub lat: f64,
    pub lon: f64,
}

#[derive(Serialize, Deserialize, Clone, Default)]
struct Hour {
    label: String,
    code: u8,
    day: bool,
    temp: f32,
}

#[derive(Serialize, Deserialize, Clone, Default)]
struct Day {
    label: String,
    code: u8,
    min: f32,
    max: f32,
    rain: u8,
}

#[derive(Serialize, Deserialize, Clone, Default)]
struct Forecast {
    city: String,
    fahrenheit: bool,
    fetched: i64,
    temp: f32,
    feels: f32,
    code: u8,
    day: bool,
    humidity: u8,
    wind: f32,
    hours: Vec<Hour>,
    days: Vec<Day>,
}

thread_local! {
    static WEATHER: RefCell<Weak<Weather>> = const { RefCell::new(Weak::new()) };
}

pub struct Weather {
    ui: slint::Weak<AppWindow>,
    settings: slint::Weak<SettingsWindow>,
    city: RefCell<Option<City>>,
    fahrenheit: Cell<bool>,
    forecast: RefCell<Option<Forecast>>,
    loading: Cell<bool>,
    last_try: Cell<i64>,
    results: RefCell<Vec<City>>,
    search_seq: Cell<u32>,
    search_timer: Timer,
    hours_model: Rc<VecModel<HourItem>>,
    days_model: Rc<VecModel<DayItem>>,
    results_model: Rc<VecModel<CityItem>>,
}

impl Weather {
    pub fn start(app: &AppWindow, settings: &SettingsWindow, city: Option<City>, fahrenheit: bool) -> Rc<Weather> {
        let cached: Option<Forecast> = std::fs::read(config::data_dir().join(CACHE))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok());
        // The cache only counts for the current city and units.
        let cached = cached.filter(|f| Some(&f.city) == city.as_ref().map(|c| &c.name) && f.fahrenheit == fahrenheit);
        let this = Rc::new(Weather {
            ui: app.as_weak(),
            settings: settings.as_weak(),
            city: RefCell::new(city),
            fahrenheit: Cell::new(fahrenheit),
            forecast: RefCell::new(cached),
            loading: Cell::new(false),
            last_try: Cell::new(0),
            results: RefCell::new(Vec::new()),
            search_seq: Cell::new(0),
            search_timer: Timer::default(),
            hours_model: Rc::new(VecModel::default()),
            days_model: Rc::new(VecModel::default()),
            results_model: Rc::new(VecModel::default()),
        });
        WEATHER.with(|w| *w.borrow_mut() = Rc::downgrade(&this));
        let g = app.global::<WeatherGlobal>();
        g.set_hours(ModelRc::from(this.hours_model.clone()));
        g.set_days(ModelRc::from(this.days_model.clone()));
        {
            let weak = Rc::downgrade(&this);
            g.on_refresh(move || {
                if let Some(w) = weak.upgrade() {
                    w.fetch();
                }
            });
        }
        settings.set_city_results(ModelRc::from(this.results_model.clone()));
        settings.set_fahrenheit(fahrenheit);
        this.show();
        this
    }

    pub fn on_event(&self, event: Event) {
        if let Event::Shown(notch::PANEL_OVERVIEW | notch::PANEL_WEATHER) = event {
            self.refresh_if_stale();
        }
    }

    fn refresh_if_stale(&self) {
        let now = system::unix_now();
        let fresh = self
            .forecast
            .borrow()
            .as_ref()
            .is_some_and(|f| now - f.fetched < STALE_AFTER);
        if !fresh && now - self.last_try.get() >= RETRY_AFTER {
            self.fetch();
        } else {
            // Relative labels ("Updated 5 min ago") move on.
            self.show();
        }
    }

    // --- Settings: city search and units ---------------------------------

    /// Searches as the user types, once they pause.
    pub fn search(self: &Rc<Self>, query: &str) {
        let query = query.trim().to_string();
        let seq = self.search_seq.get() + 1;
        self.search_seq.set(seq);
        if query.chars().count() < 2 {
            self.search_timer.stop();
            self.set_results(Vec::new(), false, "");
            return;
        }
        let weak = Rc::downgrade(self);
        self.search_timer.start(
            slint::TimerMode::SingleShot,
            std::time::Duration::from_millis(350),
            move || {
                if let Some(w) = weak.upgrade() {
                    w.run_search(query.clone(), seq);
                }
            },
        );
    }

    fn run_search(&self, query: String, seq: u32) {
        if let Some(s) = self.settings.upgrade() {
            s.set_city_searching(true);
        }
        std::thread::spawn(move || {
            let url = format!(
                "https://geocoding-api.open-meteo.com/v1/search?name={}&count=6&language=en&format=json",
                net::encode(&query)
            );
            let result = net::get_json(&url).map(|v| parse_cities(&v));
            let _ = slint::invoke_from_event_loop(move || {
                let Some(w) = WEATHER.with(|w| w.borrow().upgrade()) else {
                    return;
                };
                if w.search_seq.get() != seq {
                    return; // An older search: a newer one is on its way.
                }
                match result {
                    Ok(cities) if cities.is_empty() => w.set_results(cities, false, "No places found"),
                    Ok(cities) => w.set_results(cities, false, ""),
                    Err(_) => w.set_results(Vec::new(), false, "Can't search right now. Check your connection."),
                }
            });
        });
    }

    fn set_results(&self, cities: Vec<City>, searching: bool, message: &str) {
        self.results_model.set_vec(
            cities
                .iter()
                .map(|c| CityItem {
                    name: c.name.as_str().into(),
                    detail: c.detail.as_str().into(),
                })
                .collect::<Vec<_>>(),
        );
        *self.results.borrow_mut() = cities;
        if let Some(s) = self.settings.upgrade() {
            s.set_city_searching(searching);
            s.set_city_message(message.into());
        }
    }

    /// Picks a search result. Returns the city, to be saved in the settings.
    pub fn pick(&self, index: usize) -> Option<City> {
        let city = self.results.borrow().get(index).cloned()?;
        *self.city.borrow_mut() = Some(city.clone());
        *self.forecast.borrow_mut() = None;
        self.set_results(Vec::new(), false, "");
        self.show();
        self.fetch();
        Some(city)
    }

    pub fn set_fahrenheit(&self, fahrenheit: bool) {
        if self.fahrenheit.replace(fahrenheit) != fahrenheit {
            self.fetch();
        }
    }

    // --- Fetching --------------------------------------------------------

    fn fetch(&self) {
        let Some(city) = self.city.borrow().clone() else { return };
        if self.loading.replace(true) {
            return;
        }
        self.last_try.set(system::unix_now());
        self.show();
        let fahrenheit = self.fahrenheit.get();
        std::thread::spawn(move || {
            let unit = if fahrenheit {
                "&temperature_unit=fahrenheit&wind_speed_unit=mph"
            } else {
                ""
            };
            let url = format!(
                "https://api.open-meteo.com/v1/forecast?latitude={:.4}&longitude={:.4}\
                 &current=temperature_2m,apparent_temperature,relative_humidity_2m,weather_code,is_day,wind_speed_10m\
                 &hourly=temperature_2m,weather_code,is_day\
                 &daily=weather_code,temperature_2m_max,temperature_2m_min,precipitation_probability_max\
                 &timezone=auto&forecast_days=7&forecast_hours=26{unit}",
                city.lat, city.lon
            );
            let result = net::get_json(&url).and_then(|v| parse_forecast(&v, &city.name, fahrenheit));
            let _ = slint::invoke_from_event_loop(move || {
                let Some(w) = WEATHER.with(|w| w.borrow().upgrade()) else {
                    return;
                };
                w.loading.set(false);
                match result {
                    // Ignore a result for a city or unit that is no longer selected.
                    Ok(f)
                        if Some(&f.city) == w.city.borrow().as_ref().map(|c| &c.name)
                            && f.fahrenheit == w.fahrenheit.get() =>
                    {
                        if let Ok(json) = serde_json::to_vec(&f) {
                            config::write_file(CACHE, &json);
                        }
                        *w.forecast.borrow_mut() = Some(f);
                    }
                    Ok(_) => {}
                    Err(e) => eprintln!("iNotch: weather: {e}"),
                }
                w.show();
            });
        });
    }

    // --- UI --------------------------------------------------------------

    fn show(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        let g = ui.global::<WeatherGlobal>();
        let city = self.city.borrow();
        g.set_has_city(city.is_some());
        g.set_loading(self.loading.get());
        if let Some(s) = self.settings.upgrade() {
            s.set_city_name(
                city.as_ref()
                    .map(|c| format!("{}, {}", c.name, c.detail))
                    .unwrap_or_default()
                    .into(),
            );
        }
        let forecast = self.forecast.borrow();
        let Some(f) = forecast.as_ref() else {
            g.set_has_data(false);
            g.set_city(city.as_ref().map(|c| c.name.as_str()).unwrap_or("").into());
            self.hours_model.set_vec(Vec::new());
            self.days_model.set_vec(Vec::new());
            return;
        };
        let sky = sky_of(f.code);
        g.set_has_data(true);
        g.set_city(f.city.as_str().into());
        g.set_temp(format!("{}°", f.temp.round()).into());
        g.set_condition(condition(f.code, f.day).into());
        g.set_glyph(glyph(f.code, f.day).into());
        g.set_sky(sky);
        g.set_is_day(f.day);
        if let Some(today) = f.days.first() {
            g.set_high_low(format!("H:{}°  L:{}°", today.max.round(), today.min.round()).into());
        }
        let wind_unit = if f.fahrenheit { "mph" } else { "km/h" };
        g.set_details(
            format!(
                "Feels like {}°  ·  Humidity {}%  ·  Wind {} {wind_unit}",
                f.feels.round(),
                f.humidity,
                f.wind.round()
            )
            .into(),
        );
        let age = system::unix_now() - f.fetched;
        g.set_updated(
            if age < 90 {
                "Updated just now".to_string()
            } else {
                format!("Updated {} ago", ago(age))
            }
            .into(),
        );

        self.hours_model.set_vec(
            f.hours
                .iter()
                .map(|h| HourItem {
                    label: h.label.as_str().into(),
                    glyph: glyph(h.code, h.day).into(),
                    tint: tint_kind(h.code, h.day),
                    temp: format!("{}°", h.temp.round()).into(),
                })
                .collect::<Vec<_>>(),
        );
        // Apple-style range bars: each day's low–high on the week's scale.
        let lo = f.days.iter().map(|d| d.min).fold(f32::MAX, f32::min);
        let hi = f.days.iter().map(|d| d.max).fold(f32::MIN, f32::max);
        let span = (hi - lo).max(1.0);
        self.days_model.set_vec(
            f.days
                .iter()
                .map(|d| DayItem {
                    label: d.label.as_str().into(),
                    glyph: glyph(d.code, true).into(),
                    tint: tint_kind(d.code, true),
                    low: format!("{}°", d.min.round()).into(),
                    high: format!("{}°", d.max.round()).into(),
                    from: (d.min - lo) / span,
                    to: (d.max - lo) / span,
                    rain: if d.rain >= 20 {
                        format!("{}%", d.rain).into()
                    } else {
                        "".into()
                    },
                })
                .collect::<Vec<_>>(),
        );
    }
}

// --- Parsing ------------------------------------------------------------------

fn parse_cities(v: &Value) -> Vec<City> {
    let Some(list) = v["results"].as_array() else {
        return Vec::new();
    };
    list.iter()
        .filter_map(|r| {
            let name = r["name"].as_str()?.to_string();
            let parts: Vec<&str> = [r["admin1"].as_str(), r["country"].as_str()]
                .into_iter()
                .flatten()
                .filter(|p| !p.is_empty() && *p != name)
                .collect();
            Some(City {
                name,
                detail: parts.join(", "),
                lat: r["latitude"].as_f64()?,
                lon: r["longitude"].as_f64()?,
            })
        })
        .collect()
}

fn num(v: &Value) -> f32 {
    v.as_f64().unwrap_or(0.0) as f32
}

fn parse_forecast(v: &Value, city: &str, fahrenheit: bool) -> Result<Forecast, String> {
    let current = &v["current"];
    if !current.is_object() {
        return Err(v["reason"].as_str().unwrap_or("unexpected response").to_string());
    }
    // Times are local to the city ("2026-12-07T14:45"): compare by the hour prefix.
    let now_hour: String = current["time"].as_str().unwrap_or("").chars().take(13).collect();
    let times = v["hourly"]["time"].as_array().cloned().unwrap_or_default();
    let start = times
        .iter()
        .position(|t| t.as_str().is_some_and(|t| t[..13.min(t.len())] >= *now_hour))
        .unwrap_or(0);
    let hours = (start..(start + 12).min(times.len()))
        .map(|i| Hour {
            label: if i == start {
                "Now".into()
            } else {
                times[i]
                    .as_str()
                    .map(|t| t.get(11..13).unwrap_or("").to_string())
                    .unwrap_or_default()
            },
            code: v["hourly"]["weather_code"][i].as_u64().unwrap_or(0) as u8,
            day: v["hourly"]["is_day"][i].as_u64() == Some(1),
            temp: num(&v["hourly"]["temperature_2m"][i]),
        })
        .collect();

    let dates = v["daily"]["time"].as_array().cloned().unwrap_or_default();
    let days = dates
        .iter()
        .enumerate()
        .map(|(i, d)| Day {
            label: if i == 0 {
                "Today".into()
            } else {
                weekday(d.as_str().unwrap_or(""))
            },
            code: v["daily"]["weather_code"][i].as_u64().unwrap_or(0) as u8,
            min: num(&v["daily"]["temperature_2m_min"][i]),
            max: num(&v["daily"]["temperature_2m_max"][i]),
            rain: v["daily"]["precipitation_probability_max"][i].as_u64().unwrap_or(0) as u8,
        })
        .collect();

    Ok(Forecast {
        city: city.to_string(),
        fahrenheit,
        fetched: system::unix_now(),
        temp: num(&current["temperature_2m"]),
        feels: num(&current["apparent_temperature"]),
        code: current["weather_code"].as_u64().unwrap_or(0) as u8,
        day: current["is_day"].as_u64() == Some(1),
        humidity: current["relative_humidity_2m"].as_u64().unwrap_or(0) as u8,
        wind: num(&current["wind_speed_10m"]),
        hours,
        days,
    })
}

/// "Mon" for "2026-12-07" (Sakamoto's method).
fn weekday(date: &str) -> String {
    const NAMES: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    const T: [i32; 12] = [0, 3, 2, 5, 0, 3, 5, 1, 4, 6, 2, 4];
    let mut parts = date.split('-').map(|p| p.parse::<i32>().unwrap_or(1));
    let (mut y, m, d) = (
        parts.next().unwrap_or(2000),
        parts.next().unwrap_or(1),
        parts.next().unwrap_or(1),
    );
    if m < 3 {
        y -= 1;
    }
    let w = (y + y / 4 - y / 100 + y / 400 + T[((m - 1) as usize).min(11)] + d).rem_euclid(7);
    NAMES[w as usize].into()
}

fn ago(secs: i64) -> String {
    match secs {
        ..3600 => format!("{} min", secs / 60),
        3600..86_400 => format!("{} h", secs / 3600),
        _ => format!("{} d", secs / 86_400),
    }
}

// --- WMO weather codes ----------------------------------------------------------

/// Sky for the hero gradient: 0 clear, 1 partly cloudy, 2 cloudy, 3 rain, 4 snow,
/// 5 storm, 6 fog.
fn sky_of(code: u8) -> i32 {
    match code {
        0 | 1 => 0,
        2 => 1,
        3 => 2,
        45 | 48 => 6,
        51..=67 | 80..=82 => 3,
        71..=77 | 85 | 86 => 4,
        95..=99 => 5,
        _ => 2,
    }
}

fn condition(code: u8, day: bool) -> &'static str {
    match code {
        0 if day => "Sunny",
        0 => "Clear",
        1 if day => "Mostly Sunny",
        1 => "Mostly Clear",
        2 => "Partly Cloudy",
        3 => "Cloudy",
        45 | 48 => "Fog",
        51..=55 => "Drizzle",
        56 | 57 => "Freezing Drizzle",
        61 => "Light Rain",
        63 => "Rain",
        65 => "Heavy Rain",
        66 | 67 => "Freezing Rain",
        71 => "Light Snow",
        73 => "Snow",
        75 => "Heavy Snow",
        77 => "Snow Grains",
        80..=82 => "Showers",
        85 | 86 => "Snow Showers",
        95 => "Thunderstorm",
        96 | 99 => "Thunderstorm, Hail",
        _ => "—",
    }
}

/// Monochrome weather symbol (Segoe UI Symbol).
fn glyph(code: u8, day: bool) -> &'static str {
    match code {
        0 if day => "\u{2600}",
        0 | 1 if !day => "\u{1F319}",
        1 => "\u{1F324}",
        2 if day => "\u{26C5}",
        2 | 3 => "\u{2601}",
        45 | 48 => "\u{1F32B}",
        51..=67 => "\u{1F327}",
        80..=82 if day => "\u{1F326}",
        80..=82 => "\u{1F327}",
        71..=77 | 85 | 86 => "\u{1F328}",
        95..=99 => "\u{26C8}",
        _ => "\u{2601}",
    }
}

/// Symbol colour: 0 white, 1 sun yellow, 2 rain blue, 3 night (moon) white-blue.
fn tint_kind(code: u8, day: bool) -> i32 {
    match code {
        0 | 1 if day => 1,
        0 | 1 => 3,
        51..=67 | 80..=82 => 2,
        _ => 0,
    }
}
