//! Windows notifications, read through `UserNotificationListener`.
//!
//! Without package identity the listener's change event is unavailable
//! (0x80070490). Instead a second thread watches for toast banners: Windows
//! shows each one in ShellExperienceHost's `Windows.UI.Core.CoreWindow`, which
//! that process moves into view as the toast pops up. A WinEvent hook
//! (`SetWinEventHook`, out of context, limited to that process) sees the window
//! move and wakes the worker, which reads the new toast at once.
//!
//! Toasts without a banner (Do Not Disturb, full-screen apps) are still caught
//! by polling. Each poll costs Windows' notification service ~30 ms of CPU (and
//! about as much inside iNotch), so the interval adapts: slower normally, faster
//! while the Notifications panel is open, and very slow while the user is away.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

use windows::core::Interface;
use windows::Foundation::Size;
use windows::Storage::Streams::IRandomAccessStreamReference;
use windows::Win32::Foundation::HWND;
use windows::Win32::System::ProcessStatus::K32EnumProcesses;
use windows::Win32::System::SystemInformation::GetTickCount;
use windows::Win32::System::WinRT::{RoInitialize, RO_INIT_MULTITHREADED};
use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetClassNameW, GetMessageW, KillTimer, SetTimer, EVENT_OBJECT_LOCATIONCHANGE, EVENT_OBJECT_SHOW,
    MSG, OBJID_WINDOW, WINEVENT_OUTOFCONTEXT, WM_TIMER,
};
use windows::UI::Notifications::Management::{UserNotificationListener, UserNotificationListenerAccessStatus};
use windows::UI::Notifications::{KnownNotificationBindings, NotificationKinds, UserNotification};

const NORMAL: Duration = Duration::from_secs(5);
const FAST: Duration = Duration::from_millis(1500);
const AWAY: Duration = Duration::from_secs(30);
/// No keyboard/mouse input for this long (or a locked screen) counts as away.
const AWAY_AFTER: Duration = Duration::from_secs(180);
pub const ICON_SIZE: u32 = 48;
/// After a banner, re-check this often (a few times) in case the toast is
/// listed a moment after it shows. Each check is cheap (count and last id).
const BANNER_RETRY: Duration = Duration::from_millis(400);
const BANNER_RETRIES: u32 = 3;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Access {
    Unknown,
    Allowed,
    Denied,
}

pub struct Icon {
    pub rgba: Vec<u8>,
    pub size: u32,
}

pub struct Notice {
    pub id: u32,
    pub app: String,
    pub title: String,
    pub body: String,
    /// Unix seconds.
    pub time: i64,
    pub icon: Option<Arc<Icon>>,
}

pub enum Update {
    Access(Access),
    /// Notifications that arrived since the last poll, oldest first.
    New(Vec<Notice>),
}

pub enum Command {
    /// Poll faster (Notifications panel open) or at the normal pace.
    Fast(bool),
    Refresh,
    /// A toast banner just appeared.
    Banner,
}

pub fn start(on_update: impl Fn(Update) + Send + 'static) -> Sender<Command> {
    let (tx, rx) = channel();
    let _ = std::thread::Builder::new()
        .name("notices".into())
        .spawn(move || worker(rx, on_update));
    let banners = tx.clone();
    let _ = std::thread::Builder::new()
        .name("toast-banners".into())
        .spawn(move || watch_banners(banners));
    tx
}

fn worker(rx: Receiver<Command>, on_update: impl Fn(Update)) {
    unsafe {
        let _ = RoInitialize(RO_INIT_MULTITHREADED);
    }
    let Ok(listener) = UserNotificationListener::Current() else {
        on_update(Update::Access(Access::Denied));
        return;
    };

    let mut access = access_of(&listener);
    if access == Access::Unknown {
        // Shows Windows' consent prompt the first time.
        if let Ok(status) = listener.RequestAccessAsync().and_then(|op| op.join()) {
            access = map_status(status);
        }
    }
    on_update(Update::Access(access));

    let mut seen: Option<HashSet<u32>> = None;
    let mut last: Option<Fingerprint> = None;
    let mut icons: HashMap<String, Option<Arc<Icon>>> = HashMap::new();
    let mut fast = false;
    // Re-checks left after a banner, and whether the next poll must walk the list.
    let mut retries = 0;
    let mut force = false;

    loop {
        if access != Access::Allowed {
            // Re-check now and then: the user may allow access in Settings.
            match rx.recv_timeout(Duration::from_secs(10)) {
                Err(RecvTimeoutError::Disconnected) => return,
                Ok(Command::Fast(f)) => fast = f,
                _ => {}
            }
            while let Ok(Command::Fast(f)) = rx.try_recv() {
                fast = f;
            }
            let now = access_of(&listener);
            if now != access {
                access = now;
                on_update(Update::Access(access));
            }
            continue;
        }

        if let Some(new) = poll(&listener, &mut seen, &mut last, &mut icons, force) {
            if !new.is_empty() {
                on_update(Update::New(new));
                retries = 0;
            }
        } else if access_of(&listener) != Access::Allowed {
            access = access_of(&listener);
            on_update(Update::Access(access));
            continue;
        }

        force = false;
        let interval = if retries > 0 {
            retries -= 1;
            BANNER_RETRY
        } else if user_away() {
            AWAY
        } else if fast {
            FAST
        } else {
            NORMAL
        };
        let handle = |cmd: Command, fast: &mut bool, retries: &mut u32, force: &mut bool| match cmd {
            Command::Fast(f) => *fast = f,
            Command::Refresh => *force = true,
            Command::Banner => *retries = BANNER_RETRIES,
        };
        match rx.recv_timeout(interval) {
            Err(RecvTimeoutError::Disconnected) => return,
            Err(RecvTimeoutError::Timeout) => {}
            Ok(cmd) => handle(cmd, &mut fast, &mut retries, &mut force),
        }
        // Drain queued commands so a burst triggers only one poll.
        while let Ok(cmd) = rx.try_recv() {
            handle(cmd, &mut fast, &mut retries, &mut force);
        }
    }
}

fn access_of(listener: &UserNotificationListener) -> Access {
    listener.GetAccessStatus().map(map_status).unwrap_or(Access::Unknown)
}

fn map_status(status: UserNotificationListenerAccessStatus) -> Access {
    match status {
        UserNotificationListenerAccessStatus::Allowed => Access::Allowed,
        UserNotificationListenerAccessStatus::Denied => Access::Denied,
        _ => Access::Unknown,
    }
}

/// What the list looked like at the last full scan: (count, id of the last item).
type Fingerprint = (u32, u32);

/// Returns the notifications not seen before. The first poll only records
/// what is already there: the history starts empty at every launch.
///
/// New toasts are appended at the end of the list, so a poll first compares
/// the count and the last id (2 cross-process calls) and only walks the whole
/// list (2 calls per item) when they changed, or when `force`d (Refresh).
fn poll(
    listener: &UserNotificationListener,
    seen: &mut Option<HashSet<u32>>,
    last: &mut Option<Fingerprint>,
    icons: &mut HashMap<String, Option<Arc<Icon>>>,
    force: bool,
) -> Option<Vec<Notice>> {
    let list = listener
        .GetNotificationsAsync(NotificationKinds::Toast)
        .ok()?
        .join()
        .ok()?;
    let size = list.Size().ok()?;
    let tail = if size > 0 {
        list.GetAt(size - 1).ok().and_then(|n| n.Id().ok()).unwrap_or(0)
    } else {
        0
    };
    let fingerprint = (size, tail);
    if !force && *last == Some(fingerprint) && seen.is_some() {
        return Some(Vec::new());
    }
    *last = Some(fingerprint);

    let mut current = HashSet::new();
    let mut fresh = Vec::new();
    for n in list {
        let Ok(id) = n.Id() else { continue };
        current.insert(id);
        if seen.as_ref().is_some_and(|s| !s.contains(&id)) {
            fresh.push(n);
        }
    }
    *seen = Some(current);

    let mut out: Vec<Notice> = fresh.iter().filter_map(|n| read(n, icons)).collect();
    out.sort_by_key(|n| n.time);
    Some(out)
}

fn read(n: &UserNotification, icons: &mut HashMap<String, Option<Arc<Icon>>>) -> Option<Notice> {
    let id = n.Id().ok()?;
    let info = n.AppInfo().ok();
    let display = info.as_ref().and_then(|i| i.DisplayInfo().ok());
    let app = display
        .as_ref()
        .and_then(|d| d.DisplayName().ok())
        .map(|s| s.to_string())
        .unwrap_or_default();
    let key = info
        .as_ref()
        .and_then(|i| i.AppUserModelId().ok())
        .map(|s| s.to_string())
        .unwrap_or_else(|| app.clone());

    let binding = n
        .Notification()
        .and_then(|t| t.Visual())
        .and_then(|v| v.GetBinding(&KnownNotificationBindings::ToastGeneric()?))
        .ok()?;
    let texts: Vec<String> = binding
        .GetTextElements()
        .ok()?
        .into_iter()
        .filter_map(|t| t.Text().ok().map(|s| s.to_string()))
        .filter(|s| !s.trim().is_empty())
        .collect();
    let title = texts.first().cloned().unwrap_or_else(|| app.clone());
    let body = texts.iter().skip(1).cloned().collect::<Vec<_>>().join("\n");

    let filetime = n.CreationTime().map(|t| t.UniversalTime).unwrap_or(0);
    let time = (filetime - 116_444_736_000_000_000) / 10_000_000;

    let icon = icons
        .entry(key)
        .or_insert_with(|| {
            let logo = display?
                .GetLogo(Size {
                    Width: ICON_SIZE as f32,
                    Height: ICON_SIZE as f32,
                })
                .ok()?;
            let reference: IRandomAccessStreamReference = logo.cast().ok()?;
            let rgba = crate::media::decode_square(&reference, ICON_SIZE)?;
            Some(Arc::new(Icon { rgba, size: ICON_SIZE }))
        })
        .clone();

    Some(Notice {
        id,
        app: if app.is_empty() { "Notification".into() } else { app },
        title,
        body,
        time,
        icon,
    })
}

fn user_away() -> bool {
    let mut info = LASTINPUTINFO {
        cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32,
        dwTime: 0,
    };
    unsafe {
        if !GetLastInputInfo(&mut info).as_bool() {
            return false;
        }
        let idle_ms = GetTickCount().wrapping_sub(info.dwTime);
        Duration::from_millis(idle_ms as u64) >= AWAY_AFTER
    }
}

thread_local! {
    static BANNERS: RefCell<Option<Sender<Command>>> = const { RefCell::new(None) };
    /// The banner slides in over several location events: report the first only.
    static LAST_BANNER: Cell<Option<Instant>> = const { Cell::new(None) };
}

/// Hooks ShellExperienceHost's window events and reports toast banners. The
/// hook is per process, so iNotch only wakes for that process's windows; a
/// timer re-finds the process if Windows restarts it.
fn watch_banners(tx: Sender<Command>) {
    BANNERS.with(|b| *b.borrow_mut() = Some(tx));
    loop {
        let pids = shell_hosts();
        if pids.is_empty() {
            std::thread::sleep(Duration::from_secs(30));
            continue;
        }
        let mut hooks: Vec<HWINEVENTHOOK> = Vec::new();
        unsafe {
            for &pid in &pids {
                for event in [EVENT_OBJECT_SHOW, EVENT_OBJECT_LOCATIONCHANGE] {
                    let hook = SetWinEventHook(event, event, None, Some(on_event), pid, 0, WINEVENT_OUTOFCONTEXT);
                    if !hook.is_invalid() {
                        hooks.push(hook);
                    }
                }
            }
            let timer = SetTimer(None, 0, 60_000, None);
            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
                if msg.message == WM_TIMER && pids.iter().any(|&pid| !is_shell_host(pid)) {
                    break;
                }
                DispatchMessageW(&msg);
            }
            let _ = KillTimer(None, timer);
            for hook in hooks {
                let _ = UnhookWinEvent(hook);
            }
        }
    }
}

unsafe extern "system" fn on_event(_: HWINEVENTHOOK, _: u32, hwnd: HWND, object: i32, child: i32, _: u32, _: u32) {
    if object != OBJID_WINDOW.0 || child != 0 || hwnd.is_invalid() {
        return;
    }
    let mut class = [0u16; 64];
    let len = unsafe { GetClassNameW(hwnd, &mut class) } as usize;
    if String::from_utf16_lossy(&class[..len]) == "Windows.UI.Core.CoreWindow" {
        let now = Instant::now();
        if LAST_BANNER
            .get()
            .is_some_and(|t| now.duration_since(t) < Duration::from_secs(1))
        {
            return;
        }
        LAST_BANNER.set(Some(now));
        BANNERS.with(|b| {
            if let Some(tx) = b.borrow().as_ref() {
                let _ = tx.send(Command::Banner);
            }
        });
    }
}

/// The ShellExperienceHost processes (one per signed-in session).
fn shell_hosts() -> Vec<u32> {
    let mut pids = vec![0u32; 4096];
    let mut bytes = 0u32;
    unsafe {
        if !K32EnumProcesses(pids.as_mut_ptr(), (pids.len() * 4) as u32, &mut bytes).as_bool() {
            return Vec::new();
        }
    }
    pids.truncate(bytes as usize / 4);
    pids.into_iter().filter(|&pid| pid != 0 && is_shell_host(pid)).collect()
}

fn is_shell_host(pid: u32) -> bool {
    crate::audio::process_path(pid).is_some_and(|p| p.to_ascii_lowercase().ends_with("\\shellexperiencehost.exe"))
}
