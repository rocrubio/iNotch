//! Control Center back end: radios (Wi-Fi, Bluetooth, airplane), brightness,
//! dark mode and shortcut actions. Only documented Windows APIs are used.
//!
//! Radios and brightness are slow (async WinRT, WMI, DDC/CI), so each has a small
//! worker thread that only wakes when the Control Center asks for something.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;

use windows::core::{w, BSTR, PCWSTR};
use windows::Devices::Radios::{Radio, RadioKind, RadioState};
use windows::Networking::Connectivity::{
    ConnectionProfile, NetworkConnectivityLevel, NetworkInformation, NetworkStatusChangedEventHandler,
};
use windows::Win32::Devices::Display::{
    DestroyPhysicalMonitors, GetMonitorBrightness, GetNumberOfPhysicalMonitorsFromHMONITOR,
    GetPhysicalMonitorsFromHMONITOR, SetMonitorBrightness, PHYSICAL_MONITOR,
};
use windows::Win32::Foundation::{HWND, LPARAM, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{EnumDisplayMonitors, HDC, HMONITOR};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoSetProxyBlanket, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, EOAC_NONE,
    RPC_C_AUTHN_LEVEL_CALL, RPC_C_IMP_LEVEL_IMPERSONATE,
};
use windows::Win32::System::Power::SetSuspendState;
use windows::Win32::System::Registry::{RegSetKeyValueW, HKEY_CURRENT_USER, REG_DWORD};
use windows::Win32::System::Rpc::{RPC_C_AUTHN_WINNT, RPC_C_AUTHZ_NONE};
use windows::Win32::System::Shutdown::LockWorkStation;
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::System::WinRT::{RoInitialize, RO_INIT_MULTITHREADED};
use windows::Win32::System::Wmi::{
    IWbemClassObject, IWbemLocator, IWbemServices, WbemLocator, WBEM_FLAG_FORWARD_ONLY, WBEM_FLAG_RETURN_IMMEDIATELY,
    WBEM_FLAG_RETURN_WBEM_COMPLETE, WBEM_INFINITE,
};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{
    SendMessageTimeoutW, HWND_BROADCAST, SMTO_ABORTIFHUNG, SW_SHOWNORMAL, WM_SETTINGCHANGE,
};

// ---------------------------------------------------------------------------
// Radios
// ---------------------------------------------------------------------------

/// `None` means the radio does not exist on this PC.
#[derive(Clone, Default, Debug)]
pub struct Radios {
    pub wifi: Option<bool>,
    pub bluetooth: Option<bool>,
    /// All existing radios are off.
    pub airplane: bool,
    /// Set while Wi-Fi is connected: the network's name, or empty.
    pub network: Option<String>,
}

pub enum RadioCommand {
    /// The Control Center is shown (`true`): read the state now and follow
    /// network changes until told otherwise.
    Watch(bool),
    /// The network changed while being watched.
    Refresh,
    SetWifi(bool),
    SetBluetooth(bool),
    /// Airplane mode on = every radio off.
    SetAirplane(bool),
}

pub fn start_radios(on_update: impl Fn(Radios) + Send + 'static) -> Sender<RadioCommand> {
    let (tx, rx) = channel();
    let changes = tx.clone();
    let _ = std::thread::Builder::new()
        .name("radios".into())
        .spawn(move || radio_worker(rx, changes, on_update));
    tx
}

/// The name of the connected Wi-Fi network: `None` without a Wi-Fi connection.
///
/// This is the connection profile's name from the network list. The APIs that
/// read the SSID itself need the location permission on Windows 11, so they are
/// not used.
fn wifi_network() -> Option<String> {
    let connected_wifi = |p: &ConnectionProfile| {
        p.IsWlanConnectionProfile().unwrap_or(false)
            && p.GetNetworkConnectivityLevel()
                .is_ok_and(|level| level != NetworkConnectivityLevel::None)
    };
    // The internet connection if that is Wi-Fi, else (say, on Ethernet) any.
    let profile = NetworkInformation::GetInternetConnectionProfile()
        .ok()
        .filter(connected_wifi)
        .or_else(|| {
            NetworkInformation::GetConnectionProfiles()
                .ok()?
                .into_iter()
                .find(connected_wifi)
        })?;
    Some(profile.ProfileName().map(|n| n.to_string()).unwrap_or_default())
}

fn radio_worker(rx: Receiver<RadioCommand>, changes: Sender<RadioCommand>, on_update: impl Fn(Radios)) {
    unsafe {
        let _ = RoInitialize(RO_INIT_MULTITHREADED);
    }
    let mut access_requested = false;
    let watching = Arc::new(AtomicBool::new(false));
    let mut subscribed = false;
    while let Ok(command) = rx.recv() {
        if let RadioCommand::Watch(on) = command {
            watching.store(on, Ordering::Relaxed);
            if !on {
                continue;
            }
            if !subscribed {
                let (watching, changes) = (watching.clone(), changes.clone());
                let handler = NetworkStatusChangedEventHandler::new(move |_| {
                    if watching.load(Ordering::Relaxed) {
                        let _ = changes.send(RadioCommand::Refresh);
                    }
                    Ok(())
                });
                subscribed = NetworkInformation::NetworkStatusChanged(&handler).is_ok();
            }
        }
        if !access_requested {
            let _ = Radio::RequestAccessAsync().and_then(|op| op.join());
            access_requested = true;
        }
        let Ok(radios) = Radio::GetRadiosAsync().and_then(|op| op.join()) else {
            on_update(Radios::default());
            continue;
        };
        let set = |radio: &Radio, on: bool| {
            let state = if on { RadioState::On } else { RadioState::Off };
            let _ = radio.SetStateAsync(state).and_then(|op| op.join());
        };
        for radio in &radios {
            let kind = radio.Kind().unwrap_or(RadioKind::Other);
            match command {
                RadioCommand::SetWifi(on) if kind == RadioKind::WiFi => set(&radio, on),
                RadioCommand::SetBluetooth(on) if kind == RadioKind::Bluetooth => set(&radio, on),
                RadioCommand::SetAirplane(on)
                    if matches!(
                        kind,
                        RadioKind::WiFi | RadioKind::Bluetooth | RadioKind::MobileBroadband
                    ) =>
                {
                    set(&radio, !on)
                }
                _ => {}
            }
        }
        let mut state = Radios::default();
        let mut any_on = false;
        let mut any = false;
        for radio in &radios {
            let on = radio.State().map(|s| s == RadioState::On).unwrap_or(false);
            match radio.Kind().unwrap_or(RadioKind::Other) {
                RadioKind::WiFi => state.wifi = Some(state.wifi.unwrap_or(false) | on),
                RadioKind::Bluetooth => state.bluetooth = Some(state.bluetooth.unwrap_or(false) | on),
                RadioKind::MobileBroadband => {}
                _ => continue,
            }
            any = true;
            any_on |= on;
        }
        state.airplane = any && !any_on;
        if state.wifi == Some(true) {
            state.network = wifi_network();
        }
        on_update(state);
    }
}

// ---------------------------------------------------------------------------
// Brightness
// ---------------------------------------------------------------------------

pub enum BrightnessCommand {
    Refresh,
    Set(f32),
}

/// `on_update(None)` means no controllable display was found.
pub fn start_brightness(on_update: impl Fn(Option<f32>) + Send + 'static) -> Sender<BrightnessCommand> {
    let (tx, rx) = channel();
    let _ = std::thread::Builder::new()
        .name("brightness".into())
        .spawn(move || brightness_worker(rx, on_update));
    tx
}

fn brightness_worker(rx: Receiver<BrightnessCommand>, on_update: impl Fn(Option<f32>)) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    let wmi = unsafe { wmi_connect() };
    while let Ok(first) = rx.recv() {
        // Slider drags send many values: only the latest matters.
        let mut latest_set = None;
        let mut command = Some(first);
        while let Some(c) = command {
            if let BrightnessCommand::Set(v) = c {
                latest_set = Some(v);
            }
            command = rx.try_recv().ok();
        }
        match latest_set {
            Some(value) => unsafe {
                if let Some(services) = &wmi {
                    wmi_set(services, value);
                }
                ddc_set(value);
            },
            None => {
                let value = unsafe { wmi.as_ref().and_then(|s| wmi_get(s)).or_else(|| ddc_get()) };
                on_update(value);
            }
        }
    }
}

unsafe fn wmi_connect() -> Option<IWbemServices> {
    unsafe {
        let locator: IWbemLocator = CoCreateInstance(&WbemLocator, None, CLSCTX_INPROC_SERVER).ok()?;
        let services = locator
            .ConnectServer(
                &BSTR::from("ROOT\\WMI"),
                &BSTR::new(),
                &BSTR::new(),
                &BSTR::new(),
                0,
                &BSTR::new(),
                None,
            )
            .ok()?;
        CoSetProxyBlanket(
            &services,
            RPC_C_AUTHN_WINNT,
            RPC_C_AUTHZ_NONE,
            None,
            RPC_C_AUTHN_LEVEL_CALL,
            RPC_C_IMP_LEVEL_IMPERSONATE,
            None,
            EOAC_NONE,
        )
        .ok()?;
        Some(services)
    }
}

unsafe fn wmi_first(services: &IWbemServices, query: &str) -> Option<IWbemClassObject> {
    unsafe {
        let results = services
            .ExecQuery(
                &BSTR::from("WQL"),
                &BSTR::from(query),
                WBEM_FLAG_FORWARD_ONLY | WBEM_FLAG_RETURN_IMMEDIATELY,
                None,
            )
            .ok()?;
        let mut objects = [None];
        let mut returned = 0u32;
        let _ = results.Next(WBEM_INFINITE, &mut objects, &mut returned);
        if returned == 0 {
            return None;
        }
        objects[0].take()
    }
}

unsafe fn wmi_get(services: &IWbemServices) -> Option<f32> {
    unsafe {
        let object = wmi_first(services, "SELECT CurrentBrightness FROM WmiMonitorBrightness")?;
        let mut value = VARIANT::default();
        object.Get(w!("CurrentBrightness"), 0, &mut value, None, None).ok()?;
        let percent = u32::try_from(&value)
            .ok()
            .or_else(|| i32::try_from(&value).ok().map(|v| v as u32))?;
        Some(percent.min(100) as f32 / 100.0)
    }
}

unsafe fn wmi_set(services: &IWbemServices, value: f32) {
    unsafe {
        let Some(instance) = wmi_first(services, "SELECT * FROM WmiMonitorBrightnessMethods") else {
            return;
        };
        let mut path = VARIANT::default();
        if instance.Get(w!("__PATH"), 0, &mut path, None, None).is_err() {
            return;
        }
        let Ok(path) = BSTR::try_from(&path) else { return };
        let mut class = None;
        if services
            .GetObject(
                &BSTR::from("WmiMonitorBrightnessMethods"),
                WBEM_FLAG_RETURN_WBEM_COMPLETE,
                None,
                Some(&mut class),
                None,
            )
            .is_err()
        {
            return;
        }
        let Some(class) = class else { return };
        let mut signature = None;
        if class
            .GetMethod(w!("WmiSetBrightness"), 0, &mut signature, std::ptr::null_mut())
            .is_err()
        {
            return;
        }
        let Some(signature) = signature else { return };
        let Ok(input) = signature.SpawnInstance(0) else { return };
        let percent = (value.clamp(0.0, 1.0) * 100.0).round() as u8;
        let _ = input.Put(w!("Timeout"), 0, &VARIANT::from(0u32), 0);
        let _ = input.Put(w!("Brightness"), 0, &VARIANT::from(percent), 0);
        let _ = services.ExecMethod(
            &path,
            &BSTR::from("WmiSetBrightness"),
            Default::default(),
            None,
            &input,
            None,
            None,
        );
    }
}

unsafe extern "system" fn collect_monitor(
    monitor: HMONITOR,
    _: HDC,
    _: *mut RECT,
    data: LPARAM,
) -> windows::core::BOOL {
    let list = unsafe { &mut *(data.0 as *mut Vec<HMONITOR>) };
    list.push(monitor);
    true.into()
}

/// Runs `f` on every DDC/CI-capable external monitor.
unsafe fn with_physical_monitors(mut f: impl FnMut(&PHYSICAL_MONITOR)) {
    unsafe {
        let mut monitors: Vec<HMONITOR> = Vec::new();
        let _ = EnumDisplayMonitors(
            None,
            None,
            Some(collect_monitor),
            LPARAM(&mut monitors as *mut _ as isize),
        );
        for monitor in monitors {
            let mut count = 0u32;
            if GetNumberOfPhysicalMonitorsFromHMONITOR(monitor, &mut count).is_err() || count == 0 {
                continue;
            }
            let mut physical = vec![PHYSICAL_MONITOR::default(); count as usize];
            if GetPhysicalMonitorsFromHMONITOR(monitor, &mut physical).is_err() {
                continue;
            }
            for p in &physical {
                f(p);
            }
            let _ = DestroyPhysicalMonitors(&physical);
        }
    }
}

unsafe fn ddc_get() -> Option<f32> {
    let mut result = None;
    unsafe {
        with_physical_monitors(|p| {
            if result.is_some() {
                return;
            }
            let (mut min, mut cur, mut max) = (0u32, 0u32, 0u32);
            if GetMonitorBrightness(p.hPhysicalMonitor, &mut min, &mut cur, &mut max) != 0 && max > min {
                result = Some((cur - min) as f32 / (max - min) as f32);
            }
        });
    }
    result
}

unsafe fn ddc_set(value: f32) {
    unsafe {
        with_physical_monitors(|p| {
            let (mut min, mut cur, mut max) = (0u32, 0u32, 0u32);
            if GetMonitorBrightness(p.hPhysicalMonitor, &mut min, &mut cur, &mut max) != 0 && max > min {
                let target = min + ((max - min) as f32 * value.clamp(0.0, 1.0)).round() as u32;
                let _ = SetMonitorBrightness(p.hPhysicalMonitor, target);
            }
        });
    }
}

// ---------------------------------------------------------------------------
// Dark mode and actions
// ---------------------------------------------------------------------------

/// Switches Windows apps and the system between dark and light mode.
pub fn set_dark_mode(dark: bool) {
    let light: u32 = if dark { 0 } else { 1 };
    unsafe {
        for name in [w!("AppsUseLightTheme"), w!("SystemUsesLightTheme")] {
            let _ = RegSetKeyValueW(
                HKEY_CURRENT_USER,
                w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
                name,
                REG_DWORD.0,
                Some((&light as *const u32).cast()),
                4,
            );
        }
    }
    // Tell running apps; a broadcast can take a moment, so do it off the UI thread.
    std::thread::spawn(|| unsafe {
        let _ = SendMessageTimeoutW(
            HWND_BROADCAST,
            WM_SETTINGCHANGE,
            WPARAM(0),
            LPARAM(w!("ImmersiveColorSet").as_ptr() as isize),
            SMTO_ABORTIFHUNG,
            300,
            None,
        );
    });
}

/// Opens a URI such as `ms-settings:sound` or `ms-screenclip:`.
pub fn open_uri(uri: &str) {
    let wide: Vec<u16> = uri.encode_utf16().chain(Some(0)).collect();
    unsafe {
        ShellExecuteW(
            Some(HWND::default()),
            w!("open"),
            PCWSTR(wide.as_ptr()),
            None,
            None,
            SW_SHOWNORMAL,
        );
    }
}

pub fn lock() {
    unsafe {
        let _ = LockWorkStation();
    }
}

pub fn sleep() {
    unsafe {
        let _ = SetSuspendState(false, false, false);
    }
}
