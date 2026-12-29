//! Windows Core Audio: master volume of the default output device and per-app
//! volume (audio sessions). All calls are fast and run on the UI thread (COM STA).

use std::cell::RefCell;
use std::collections::HashMap;

use windows::core::{Interface, PCWSTR, PWSTR};
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Foundation::{CloseHandle, MAX_PATH};
use windows::Win32::Graphics::Gdi::{
    DeleteObject, GetDC, GetDIBits, GetObjectW, ReleaseDC, BITMAP, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS,
};
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::Media::Audio::{
    eConsole, eRender, AudioSessionStateExpired, IAudioSessionControl2, IAudioSessionManager2, IMMDevice,
    IMMDeviceEnumerator, ISimpleAudioVolume, MMDeviceEnumerator,
};
use windows::Win32::Storage::FileSystem::{GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW};
use windows::Win32::System::Com::StructuredStorage::PropVariantToStringAlloc;
use windows::Win32::System::Com::{CoCreateInstance, CoTaskMemFree, CLSCTX_ALL, STGM_READ};
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::Shell::{SHGetFileInfoW, SHFILEINFOW, SHGFI_ICON, SHGFI_LARGEICON};
use windows::Win32::UI::WindowsAndMessaging::{DestroyIcon, GetIconInfo, ICONINFO};

pub struct Master {
    pub volume: f32,
    pub muted: bool,
    pub device: String,
}

#[derive(Clone)]
pub struct Icon {
    pub rgba: Vec<u8>,
    pub size: u32,
}

/// One mixer row: all sessions of one program, grouped.
pub struct App {
    pub key: String,
    pub name: String,
    pub icon: Option<Icon>,
    pub volume: f32,
    pub muted: bool,
}

thread_local! {
    static ENUMERATOR: RefCell<Option<IMMDeviceEnumerator>> = const { RefCell::new(None) };
    /// Program path → (display name, icon). Icons are extracted once.
    static PROGRAMS: RefCell<HashMap<String, (String, Option<Icon>)>> = RefCell::new(HashMap::new());
}

fn default_device() -> Option<IMMDevice> {
    ENUMERATOR.with(|slot| {
        let mut slot = slot.borrow_mut();
        if slot.is_none() {
            *slot = unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }.ok();
        }
        let enumerator = slot.as_ref()?;
        unsafe { enumerator.GetDefaultAudioEndpoint(eRender, eConsole) }.ok()
    })
}

fn endpoint_volume() -> Option<IAudioEndpointVolume> {
    let device = default_device()?;
    unsafe { device.Activate::<IAudioEndpointVolume>(CLSCTX_ALL, None) }.ok()
}

pub fn master() -> Option<Master> {
    let device = default_device()?;
    let endpoint: IAudioEndpointVolume = unsafe { device.Activate(CLSCTX_ALL, None) }.ok()?;
    let volume = unsafe { endpoint.GetMasterVolumeLevelScalar() }.ok()?;
    let muted = unsafe { endpoint.GetMute() }.map(|b| b.as_bool()).unwrap_or(false);
    let device_name = unsafe {
        device.OpenPropertyStore(STGM_READ).ok().and_then(|store| {
            let value = store.GetValue(&PKEY_Device_FriendlyName).ok()?;
            let text = PropVariantToStringAlloc(&value).ok()?;
            let name = text.to_string().ok();
            CoTaskMemFree(Some(text.0 as *const _));
            name
        })
    };
    Some(Master {
        volume,
        muted,
        device: device_name.unwrap_or_else(|| "Speakers".into()),
    })
}

pub fn set_master_volume(volume: f32) {
    if let Some(endpoint) = endpoint_volume() {
        unsafe {
            let _ = endpoint.SetMasterVolumeLevelScalar(volume.clamp(0.0, 1.0), std::ptr::null());
            if volume > 0.0 {
                let _ = endpoint.SetMute(false, std::ptr::null());
            }
        }
    }
}

pub fn toggle_master_mute() {
    if let Some(endpoint) = endpoint_volume() {
        unsafe {
            let muted = endpoint.GetMute().map(|b| b.as_bool()).unwrap_or(false);
            let _ = endpoint.SetMute(!muted, std::ptr::null());
        }
    }
}

struct SessionEntry {
    volume: ISimpleAudioVolume,
}

fn sessions() -> Vec<(SessionEntry, u32, bool)> {
    let mut out = Vec::new();
    let Some(device) = default_device() else { return out };
    unsafe {
        let Ok(manager) = device.Activate::<IAudioSessionManager2>(CLSCTX_ALL, None) else {
            return out;
        };
        let Ok(list) = manager.GetSessionEnumerator() else {
            return out;
        };
        let count = list.GetCount().unwrap_or(0);
        for i in 0..count {
            let Ok(control) = list.GetSession(i) else { continue };
            if control
                .GetState()
                .map(|s| s == AudioSessionStateExpired)
                .unwrap_or(true)
            {
                continue;
            }
            let Ok(control2) = control.cast::<IAudioSessionControl2>() else {
                continue;
            };
            let Ok(volume) = control.cast::<ISimpleAudioVolume>() else {
                continue;
            };
            let pid = control2.GetProcessId().unwrap_or(0);
            let system = control2.IsSystemSoundsSession().0 == 0; // S_OK
            out.push((SessionEntry { volume }, pid, system));
        }
    }
    out
}

pub(crate) fn process_path(pid: u32) -> Option<String> {
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buffer = [0u16; MAX_PATH as usize * 2];
        let mut len = buffer.len() as u32;
        let ok = QueryFullProcessImageNameW(handle, PROCESS_NAME_WIN32, PWSTR(buffer.as_mut_ptr()), &mut len).is_ok();
        let _ = CloseHandle(handle);
        ok.then(|| String::from_utf16_lossy(&buffer[..len as usize]))
    }
}

/// "FileDescription" from the program's version resource, e.g. "Google Chrome".
fn file_description(path: &str) -> Option<String> {
    unsafe {
        let wide: Vec<u16> = path.encode_utf16().chain(Some(0)).collect();
        let size = GetFileVersionInfoSizeW(PCWSTR(wide.as_ptr()), None);
        if size == 0 {
            return None;
        }
        let mut data = vec![0u8; size as usize];
        GetFileVersionInfoW(PCWSTR(wide.as_ptr()), None, size, data.as_mut_ptr().cast()).ok()?;

        let mut ptr = std::ptr::null_mut();
        let mut len = 0u32;
        let query: Vec<u16> = "\\VarFileInfo\\Translation".encode_utf16().chain(Some(0)).collect();
        if !VerQueryValueW(data.as_ptr().cast(), PCWSTR(query.as_ptr()), &mut ptr, &mut len).as_bool() || len < 4 {
            return None;
        }
        let lang = *(ptr as *const u16);
        let codepage = *(ptr as *const u16).add(1);
        let query = format!("\\StringFileInfo\\{lang:04x}{codepage:04x}\\FileDescription");
        let query: Vec<u16> = query.encode_utf16().chain(Some(0)).collect();
        if !VerQueryValueW(data.as_ptr().cast(), PCWSTR(query.as_ptr()), &mut ptr, &mut len).as_bool() || len == 0 {
            return None;
        }
        let text = std::slice::from_raw_parts(ptr as *const u16, len as usize);
        let text = String::from_utf16_lossy(text).trim_end_matches('\0').trim().to_string();
        (!text.is_empty()).then_some(text)
    }
}

fn exe_stem(path: &str) -> String {
    let file = path.rsplit(['\\', '/']).next().unwrap_or(path);
    let stem = file.rsplit_once('.').map_or(file, |(s, _)| s);
    let mut chars = stem.chars();
    chars
        .next()
        .map(|c| c.to_uppercase().chain(chars).collect())
        .unwrap_or_default()
}

/// The shell icon of any file, folder or program (32 px, the large system size).
pub fn program_icon(path: &str) -> Option<Icon> {
    unsafe {
        let wide: Vec<u16> = path.encode_utf16().chain(Some(0)).collect();
        let mut info = SHFILEINFOW::default();
        let ok = SHGetFileInfoW(
            PCWSTR(wide.as_ptr()),
            Default::default(),
            Some(&mut info),
            std::mem::size_of::<SHFILEINFOW>() as u32,
            SHGFI_ICON | SHGFI_LARGEICON,
        );
        if ok == 0 || info.hIcon.is_invalid() {
            return None;
        }
        let icon = info.hIcon;
        let mut icon_info = ICONINFO::default();
        let result = (|| {
            GetIconInfo(icon, &mut icon_info).ok()?;
            let mut bitmap = BITMAP::default();
            GetObjectW(
                icon_info.hbmColor.into(),
                std::mem::size_of::<BITMAP>() as i32,
                Some((&mut bitmap as *mut BITMAP).cast()),
            );
            let size = bitmap.bmWidth.max(1) as u32;
            let mut header = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: size as i32,
                    biHeight: -(size as i32),
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bgra = vec![0u8; (size * size * 4) as usize];
            let dc = GetDC(None);
            let lines = GetDIBits(
                dc,
                icon_info.hbmColor,
                0,
                size,
                Some(bgra.as_mut_ptr().cast()),
                &mut header,
                DIB_RGB_COLORS,
            );
            ReleaseDC(None, dc);
            if lines == 0 {
                return None;
            }
            let has_alpha = bgra.as_chunks::<4>().0.iter().any(|p| p[3] != 0);
            let mut rgba = Vec::with_capacity(bgra.len());
            for p in bgra.as_chunks::<4>().0 {
                rgba.extend_from_slice(&[p[2], p[1], p[0], if has_alpha { p[3] } else { 255 }]);
            }
            Some(Icon { rgba, size })
        })();
        if !icon_info.hbmColor.is_invalid() {
            let _ = DeleteObject(icon_info.hbmColor.into());
        }
        if !icon_info.hbmMask.is_invalid() {
            let _ = DeleteObject(icon_info.hbmMask.into());
        }
        let _ = DestroyIcon(icon);
        result
    }
}

fn program_info(path: &str) -> (String, Option<Icon>) {
    PROGRAMS.with(|cache| {
        cache
            .borrow_mut()
            .entry(path.to_string())
            .or_insert_with(|| {
                let name = file_description(path).unwrap_or_else(|| exe_stem(path));
                (name, program_icon(path))
            })
            .clone()
    })
}

/// Programs with an audio session on the default output, grouped by program.
pub fn apps() -> Vec<App> {
    let mut apps: Vec<App> = Vec::new();
    for (entry, pid, system) in sessions() {
        let (key, name, icon) = if system {
            ("system".to_string(), "System sounds".to_string(), None)
        } else {
            let Some(path) = process_path(pid) else { continue };
            let (name, icon) = program_info(&path);
            (path.to_ascii_lowercase(), name, icon)
        };
        let volume = unsafe { entry.volume.GetMasterVolume() }.unwrap_or(1.0);
        let muted = unsafe { entry.volume.GetMute() }.map(|b| b.as_bool()).unwrap_or(false);
        match apps.iter_mut().find(|a| a.key == key) {
            Some(app) => {
                app.volume = app.volume.max(volume);
                app.muted &= muted;
            }
            None => apps.push(App {
                key,
                name,
                icon,
                volume,
                muted,
            }),
        }
    }
    // System sounds last, others alphabetically.
    apps.sort_by(|a, b| (a.key == "system").cmp(&(b.key == "system")).then(a.name.cmp(&b.name)));
    apps
}

fn for_app(key: &str, mut f: impl FnMut(&ISimpleAudioVolume)) {
    for (entry, pid, system) in sessions() {
        let matches = if key == "system" {
            system
        } else {
            !system && process_path(pid).is_some_and(|p| p.to_ascii_lowercase() == key)
        };
        if matches {
            f(&entry.volume);
        }
    }
}

pub fn set_app_volume(key: &str, volume: f32) {
    for_app(key, |v| unsafe {
        let _ = v.SetMasterVolume(volume.clamp(0.0, 1.0), std::ptr::null());
        if volume > 0.0 {
            let _ = v.SetMute(false, std::ptr::null());
        }
    });
}

pub fn toggle_app_mute(key: &str) {
    let mut target = None;
    for_app(key, |v| unsafe {
        let muted = v.GetMute().map(|b| b.as_bool()).unwrap_or(false);
        let mute = *target.get_or_insert(!muted);
        let _ = v.SetMute(mute, std::ptr::null());
    });
}

/// A volume change asked for by a slider.
pub enum VolumeSet {
    Master(f32),
    App(String, f32),
}

/// Applies volume changes on a worker thread, so a slider drag never waits on
/// Core Audio. A drag sends many values: only the latest per target is applied.
pub fn start_volume_worker() -> std::sync::mpsc::Sender<VolumeSet> {
    let (tx, rx) = std::sync::mpsc::channel::<VolumeSet>();
    let _ = std::thread::Builder::new().name("volume".into()).spawn(move || {
        unsafe {
            let _ =
                windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
        }
        while let Ok(first) = rx.recv() {
            let mut master = None;
            let mut apps: Vec<(String, f32)> = Vec::new();
            let mut next = Some(first);
            while let Some(set) = next {
                match set {
                    VolumeSet::Master(v) => master = Some(v),
                    VolumeSet::App(key, v) => match apps.iter_mut().find(|(k, _)| *k == key) {
                        Some(entry) => entry.1 = v,
                        None => apps.push((key, v)),
                    },
                }
                next = rx.try_recv().ok();
            }
            if let Some(v) = master {
                set_master_volume(v);
            }
            for (key, v) in apps {
                set_app_volume(&key, v);
            }
        }
    });
    tx
}
