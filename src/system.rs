//! Small Windows helpers: time, battery, autostart, theme, monitor geometry.

use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::{FILETIME, LPARAM, POINT, SYSTEMTIME};
use windows::Win32::Graphics::Gdi::{
    EnumFontFamiliesExW, GetDC, GetMonitorInfoW, MonitorFromPoint, ReleaseDC, DEFAULT_CHARSET, LOGFONTW, MONITORINFO,
    MONITOR_DEFAULTTOPRIMARY, TEXTMETRICW,
};
use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
use windows::Win32::System::Registry::{
    RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW, HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_DWORD, RRF_RT_REG_SZ,
};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};

const RUN_KEY: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const RUN_VALUE: PCWSTR = w!("iNotch");

/// Local time: (date as yyyymmdd, seconds since local midnight).
pub fn local_now() -> (u32, u32) {
    let t = unsafe { GetLocalTime() };
    let date = t.wYear as u32 * 10_000 + t.wMonth as u32 * 100 + t.wDay as u32;
    (date, t.wHour as u32 * 3600 + t.wMinute as u32 * 60 + t.wSecond as u32)
}

/// Seconds since the Unix epoch.
pub fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

/// Local calendar time of a Unix timestamp.
fn local_time(unix: i64) -> Option<SYSTEMTIME> {
    let ticks = (unix.max(0) as u64) * 10_000_000 + 116_444_736_000_000_000;
    let filetime = FILETIME {
        dwLowDateTime: ticks as u32,
        dwHighDateTime: (ticks >> 32) as u32,
    };
    let (mut utc, mut local) = (SYSTEMTIME::default(), SYSTEMTIME::default());
    unsafe {
        FileTimeToSystemTime(&filetime, &mut utc).ok()?;
        SystemTimeToTzSpecificLocalTime(None, &utc, &mut local).ok()?;
    }
    Some(local)
}

/// "14:05" today, "Yesterday", otherwise "7 Dec".
pub fn short_date(unix: i64) -> String {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let day = |t: &SYSTEMTIME| (t.wYear, t.wMonth, t.wDay);
    let (Some(t), Some(today)) = (local_time(unix), local_time(unix_now())) else {
        return String::new();
    };
    if day(&t) == day(&today) {
        format!("{:02}:{:02}", t.wHour, t.wMinute)
    } else if local_time(unix_now() - 86_400).is_some_and(|y| day(&y) == day(&t)) {
        "Yesterday".into()
    } else {
        format!("{} {}", t.wDay, MONTHS[(t.wMonth as usize).saturating_sub(1) % 12])
    }
}

/// ("14:05", "Monday", "7 December")
pub fn clock() -> (String, String, String) {
    const DAYS: [&str; 7] = [
        "Sunday",
        "Monday",
        "Tuesday",
        "Wednesday",
        "Thursday",
        "Friday",
        "Saturday",
    ];
    const MONTHS: [&str; 12] = [
        "January",
        "February",
        "March",
        "April",
        "May",
        "June",
        "July",
        "August",
        "September",
        "October",
        "November",
        "December",
    ];
    let t = unsafe { GetLocalTime() };
    let time = format!("{:02}:{:02}", t.wHour, t.wMinute);
    let weekday = DAYS[t.wDayOfWeek as usize % 7].to_string();
    let day_month = format!("{} {}", t.wDay, MONTHS[(t.wMonth as usize).saturating_sub(1) % 12]);
    (time, weekday, day_month)
}

pub struct Battery {
    pub percent: u8,
    pub charging: bool,
}

/// `None` on PCs without a battery.
pub fn battery() -> Option<Battery> {
    let mut status = SYSTEM_POWER_STATUS::default();
    unsafe { GetSystemPowerStatus(&mut status) }.ok()?;
    // 128 = no system battery, 255 = unknown status.
    if status.BatteryFlag & 128 != 0 || status.BatteryFlag == 255 || status.BatteryLifePercent > 100 {
        return None;
    }
    Some(Battery {
        percent: status.BatteryLifePercent,
        charging: status.ACLineStatus == 1,
    })
}

pub fn autostart_enabled() -> bool {
    let mut size = 0u32;
    unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            RUN_KEY,
            RUN_VALUE,
            RRF_RT_REG_SZ,
            None,
            None,
            Some(&mut size),
        )
        .is_ok()
    }
}

pub fn set_autostart(enabled: bool) {
    unsafe {
        if enabled {
            let Ok(exe) = std::env::current_exe() else { return };
            let value: Vec<u16> = format!("\"{}\"", exe.display()).encode_utf16().chain(Some(0)).collect();
            let _ = RegSetKeyValueW(
                HKEY_CURRENT_USER,
                RUN_KEY,
                RUN_VALUE,
                REG_SZ.0,
                Some(value.as_ptr().cast()),
                (value.len() * 2) as u32,
            );
        } else {
            let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN_KEY, RUN_VALUE);
        }
    }
}

/// True when Windows apps use the dark theme.
pub fn apps_dark_mode() -> bool {
    let mut value = 1u32;
    let mut size = std::mem::size_of::<u32>() as u32;
    let key = HSTRING::from("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize");
    let ok = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            &key,
            w!("AppsUseLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some((&mut value as *mut u32).cast()),
            Some(&mut size),
        )
        .is_ok()
    };
    ok && value == 0
}

/// The symbol font of the UI: Windows 11 has Segoe Fluent Icons, Windows 10
/// its predecessor, with the same code points for the symbols used here.
pub fn icon_font() -> &'static str {
    if font_installed("Segoe Fluent Icons") {
        "Segoe Fluent Icons"
    } else {
        "Segoe MDL2 Assets"
    }
}

fn font_installed(family: &str) -> bool {
    unsafe extern "system" fn found(_: *const LOGFONTW, _: *const TEXTMETRICW, _: u32, result: LPARAM) -> i32 {
        unsafe { *(result.0 as *mut bool) = true };
        0 // One is enough.
    }
    let mut font = LOGFONTW {
        lfCharSet: DEFAULT_CHARSET,
        ..Default::default()
    };
    for (to, from) in font.lfFaceName.iter_mut().zip(family.encode_utf16().take(31)) {
        *to = from;
    }
    let mut result = false;
    unsafe {
        let dc = GetDC(None);
        EnumFontFamiliesExW(dc, &font, Some(found), LPARAM(&mut result as *mut bool as isize), 0);
        ReleaseDC(None, dc);
    }
    result
}

/// Primary monitor: (left, top, width, height) in physical pixels, and its scale factor.
pub fn primary_monitor() -> ((i32, i32, i32, i32), f32) {
    monitor_area(false)
}

/// Like `primary_monitor`, without the taskbar.
pub fn primary_work_area() -> ((i32, i32, i32, i32), f32) {
    monitor_area(true)
}

fn monitor_area(work: bool) -> ((i32, i32, i32, i32), f32) {
    unsafe {
        let monitor = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let _ = GetMonitorInfoW(monitor, &mut info);
        let r = if work { info.rcWork } else { info.rcMonitor };
        let (mut dx, mut dy) = (96u32, 96u32);
        let _ = GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
        ((r.left, r.top, r.right - r.left, r.bottom - r.top), dx as f32 / 96.0)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn finds_installed_fonts_only() {
        assert!(super::font_installed("Segoe UI"));
        assert!(!super::font_installed("No Such Font 123"));
    }
}
