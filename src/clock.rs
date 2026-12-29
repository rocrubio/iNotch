//! Timers (countdowns) and alarms (clock times). Pure state: the hub schedules
//! a single wake-up for the next deadline instead of ticking every second.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::config::data_dir;
use crate::system;

pub const MAX_TIMERS: usize = 5;
pub const MAX_ALARMS: usize = 8;
const DAY: u32 = 24 * 3600;

pub struct Countdown {
    pub id: u32,
    pub total: Duration,
    /// Running: when it ends. Paused: `None`, and `left` holds the time left.
    pub deadline: Option<Instant>,
    pub left: Duration,
}

impl Countdown {
    pub fn remaining(&self, now: Instant) -> Duration {
        match self.deadline {
            Some(d) => d.saturating_duration_since(now),
            None => self.left,
        }
    }

    pub fn label(&self) -> String {
        let s = self.total.as_secs();
        match (s / 3600, s / 60 % 60, s % 60) {
            (0, m, 0) => format!("{m} min"),
            (0, m, s) => format!("{m} min {s} s"),
            (h, 0, _) => format!("{h} h"),
            (h, m, _) => format!("{h} h {m} min"),
        }
    }
}

#[derive(Serialize, Deserialize, Clone)]
pub struct Alarm {
    pub id: u32,
    pub hour: u8,
    pub minute: u8,
    pub enabled: bool,
    pub daily: bool,
    /// Date (yyyymmdd) it last rang, so it rings once per day.
    #[serde(default)]
    pub last_rang: u32,
}

impl Alarm {
    fn secs(&self) -> u32 {
        self.hour as u32 * 3600 + self.minute as u32 * 60
    }

    pub fn time_text(&self) -> String {
        format!("{:02}:{:02}", self.hour, self.minute)
    }

    /// Seconds from `now_secs` (since midnight) until it next rings.
    fn until(&self, now_secs: u32) -> u32 {
        (self.secs() + DAY - now_secs % DAY) % DAY
    }
}

pub enum Fired {
    Timer { label: String },
    Alarm { time: String },
}

#[derive(Default)]
pub struct Clock {
    pub timers: Vec<Countdown>,
    pub alarms: Vec<Alarm>,
    next_id: u32,
}

impl Clock {
    pub fn load() -> Clock {
        let alarms: Vec<Alarm> = std::fs::read(alarms_path())
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        let next_id = alarms.iter().map(|a| a.id).max().unwrap_or(0) + 1;
        Clock {
            timers: Vec::new(),
            alarms,
            next_id,
        }
    }

    fn save(&self) {
        let path = alarms_path();
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Ok(json) = serde_json::to_vec_pretty(&self.alarms) {
            let tmp = path.with_extension("tmp");
            if std::fs::write(&tmp, json).is_ok() {
                let _ = std::fs::rename(tmp, path);
            }
        }
    }

    fn id(&mut self) -> u32 {
        self.next_id += 1;
        self.next_id
    }

    // --- Timers ----------------------------------------------------------

    pub fn start_timer(&mut self, secs: u32) {
        if secs == 0 || self.timers.len() >= MAX_TIMERS {
            return;
        }
        let total = Duration::from_secs(secs as u64);
        let id = self.id();
        self.timers.push(Countdown {
            id,
            total,
            deadline: Some(Instant::now() + total),
            left: total,
        });
    }

    pub fn toggle_timer(&mut self, id: u32) {
        let now = Instant::now();
        if let Some(t) = self.timers.iter_mut().find(|t| t.id == id) {
            match t.deadline.take() {
                Some(d) => t.left = d.saturating_duration_since(now),
                None => t.deadline = Some(now + t.left),
            }
        }
    }

    pub fn cancel_timer(&mut self, id: u32) {
        self.timers.retain(|t| t.id != id);
    }

    pub fn any_running(&self) -> bool {
        self.timers.iter().any(|t| t.deadline.is_some())
    }

    /// The running timer that ends first: (remaining, total).
    pub fn soonest(&self) -> Option<(Duration, Duration)> {
        let now = Instant::now();
        self.timers
            .iter()
            .filter(|t| t.deadline.is_some())
            .map(|t| (t.remaining(now), t.total))
            .min_by_key(|(r, _)| *r)
    }

    // --- Alarms ----------------------------------------------------------

    pub fn add_alarm(&mut self, hour: u8, minute: u8) {
        if self.alarms.len() >= MAX_ALARMS {
            return;
        }
        let id = self.id();
        let (today, now) = system::local_now();
        let mut alarm = Alarm {
            id,
            hour: hour % 24,
            minute: minute % 60,
            enabled: true,
            daily: false,
            last_rang: 0,
        };
        // Set for the current minute: ring tomorrow, not right away.
        if alarm.until(now) > DAY - 60 {
            alarm.last_rang = today;
        }
        self.alarms.push(alarm);
        self.alarms.sort_by_key(|a| a.secs());
        self.save();
    }

    pub fn toggle_alarm(&mut self, id: u32) {
        if let Some(a) = self.alarms.iter_mut().find(|a| a.id == id) {
            a.enabled = !a.enabled;
            if a.enabled {
                a.last_rang = 0;
            }
        }
        self.save();
    }

    pub fn toggle_daily(&mut self, id: u32) {
        if let Some(a) = self.alarms.iter_mut().find(|a| a.id == id) {
            a.daily = !a.daily;
        }
        self.save();
    }

    pub fn delete_alarm(&mut self, id: u32) {
        self.alarms.retain(|a| a.id != id);
        self.save();
    }

    /// The next alarm to ring: (alarm, seconds until it rings).
    pub fn next_alarm(&self) -> Option<(&Alarm, u32)> {
        let (_, now) = system::local_now();
        self.alarms
            .iter()
            .filter(|a| a.enabled)
            .map(|a| (a, a.until(now)))
            .min_by_key(|(_, s)| *s)
    }

    // --- Scheduling ------------------------------------------------------

    /// Collects what is due now: finished timers are removed, one-shot alarms
    /// are switched off.
    pub fn take_due(&mut self) -> Vec<Fired> {
        let now = Instant::now();
        let mut fired = Vec::new();
        self.timers.retain(|t| {
            let done = t.deadline.is_some_and(|d| d <= now + Duration::from_millis(150));
            if done {
                fired.push(Fired::Timer { label: t.label() });
            }
            !done
        });

        let (today, secs) = system::local_now();
        let mut changed = false;
        for a in self.alarms.iter_mut().filter(|a| a.enabled && a.last_rang != today) {
            // Ring during its minute (or up to 2 minutes late, e.g. after a busy moment).
            let late = (secs + DAY - a.secs()) % DAY;
            if late < 120 {
                a.last_rang = today;
                if !a.daily {
                    a.enabled = false;
                }
                changed = true;
                fired.push(Fired::Alarm { time: a.time_text() });
            }
        }
        if changed {
            self.save();
        }
        fired
    }

    /// How long until something may be due (capped, so clock changes and
    /// sleep are picked up). `None` when nothing is scheduled.
    pub fn next_wake(&self) -> Option<Duration> {
        let now = Instant::now();
        let timer = self
            .timers
            .iter()
            .filter_map(|t| t.deadline)
            .map(|d| d.saturating_duration_since(now))
            .min();
        let alarm = self.next_alarm().map(|(_, s)| Duration::from_secs(s.max(1) as u64));
        let next = match (timer, alarm) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }?;
        Some(next.clamp(Duration::from_millis(50), Duration::from_secs(300)))
    }
}

fn alarms_path() -> PathBuf {
    data_dir().join("alarms.json")
}

/// "4:05" or "1:02:03".
pub fn format_remaining(d: Duration) -> String {
    let s = (d.as_millis() as u64).div_ceil(1000);
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

/// "in 25 min", "in 7 h 10 min".
pub fn format_until(secs: u32) -> String {
    let m = secs.div_ceil(60);
    match (m / 60, m % 60) {
        (0, m) => format!("in {m} min"),
        (h, 0) => format!("in {h} h"),
        (h, m) => format!("in {h} h {m} min"),
    }
}
