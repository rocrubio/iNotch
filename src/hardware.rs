//! Hardware panel: CPU, memory, GPU and VRAM, network throughput and ping.
//!
//! Sampling runs once a second in a small child process (`inotch.exe
//! --hardware-sampler`) that lives only while the panel is shown and sends one text
//! line per sample over a pipe. A child process, not a thread, because the
//! performance-counter library keeps several MB of tables cached for the life of
//! the process that used it; this way the notch gives all of it back when the panel
//! closes. All sources are documented Windows APIs:
//! - CPU: `GetSystemTimes`; memory: `GlobalMemoryStatusEx`
//! - GPU and VRAM: the "GPU Engine" and "GPU Adapter Memory" performance counters
//!   (PDH, the same data Task Manager shows), total VRAM from DXGI
//! - Network: `GetIfTable2` byte counters of physical adapters
//! - Ping: `IcmpSendEcho` to Open-Meteo, the weather host the app already talks to

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::ToSocketAddrs;
use std::os::windows::process::CommandExt;
use std::process::{Command, Stdio};
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use slint::{ComponentHandle, ModelRc, VecModel};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{FILETIME, HANDLE};
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory1};
use windows::Win32::NetworkManagement::IpHelper::*;
use windows::Win32::NetworkManagement::Ndis::IfOperStatusUp;
use windows::Win32::System::Performance::*;
use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows::Win32::System::Threading::GetSystemTimes;

use crate::notch::{self, Event};
use crate::{AppWindow, Hardware as HardwareGlobal};

/// Bars per graph (one per second).
const HISTORY: usize = 36;
const PING_HOST: &str = "api.open-meteo.com:443";
const PING_EVERY: u64 = 2;
const PING_TIMEOUT_MS: u32 = 900;
/// Network graphs never scale below this (bytes/s), so idle noise stays flat.
const NET_FLOOR: f64 = 64.0 * 1024.0;
/// Don't cap formatted values at 100 (pdh.h; summed engine loads can pass it).
const PDH_FMT_NOCAP100: u32 = 0x8000;
/// Command-line switch that runs the sampler instead of the app.
pub const SAMPLER_SWITCH: &str = "--hardware-sampler";
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Clone, Copy)]
enum Ping {
    Pending,
    Ms(u32),
    Lost,
}

#[derive(Clone, Copy)]
struct Sample {
    cpu: f32,
    ram_used: u64,
    ram_total: u64,
    gpu: Option<f32>,
    vram_used: Option<u64>,
    vram_total: Option<u64>,
    down: f64,
    up: f64,
    ping: Ping,
}

thread_local! {
    static HARDWARE: RefCell<Weak<Hardware>> = const { RefCell::new(Weak::new()) };
}

#[derive(Default)]
struct History {
    cpu: VecDeque<f32>,
    gpu: VecDeque<f32>,
    ram: VecDeque<f32>,
    down: VecDeque<f64>,
    up: VecDeque<f64>,
}

fn push<T>(q: &mut VecDeque<T>, v: T) {
    if q.len() == HISTORY {
        q.pop_front();
    }
    q.push_back(v);
}

pub struct Hardware {
    ui: slint::Weak<AppWindow>,
    stop: RefCell<Option<Arc<AtomicBool>>>,
    history: RefCell<History>,
}

impl Hardware {
    pub fn start(app: &AppWindow) -> Rc<Hardware> {
        let hw = Rc::new(Hardware {
            ui: app.as_weak(),
            stop: RefCell::new(None),
            history: RefCell::default(),
        });
        HARDWARE.with(|h| *h.borrow_mut() = Rc::downgrade(&hw));
        hw
    }

    pub fn on_event(&self, event: Event) {
        match event {
            Event::Shown(notch::PANEL_HARDWARE) => self.run(),
            _ => self.halt(),
        }
    }

    fn run(&self) {
        if self.stop.borrow().is_some() {
            return;
        }
        *self.history.borrow_mut() = History::default();
        self.clear();
        let stop = Arc::new(AtomicBool::new(false));
        *self.stop.borrow_mut() = Some(stop.clone());
        let _ = std::thread::Builder::new()
            .name("hardware".into())
            .spawn(move || watch(stop));
    }

    fn halt(&self) {
        if let Some(stop) = self.stop.borrow_mut().take() {
            stop.store(true, Ordering::Relaxed);
        }
    }

    fn clear(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        let g = ui.global::<HardwareGlobal>();
        for set in [
            HardwareGlobal::set_cpu,
            HardwareGlobal::set_gpu,
            HardwareGlobal::set_memory,
        ] {
            set(&g, "–".into());
        }
        g.set_cpu_detail("".into());
        g.set_gpu_detail("".into());
        g.set_memory_detail("".into());
        g.set_down("–".into());
        g.set_up("–".into());
        g.set_ping("Ping …".into());
        let empty = || ModelRc::new(VecModel::<f32>::default());
        g.set_cpu_history(empty());
        g.set_gpu_history(empty());
        g.set_memory_history(empty());
        g.set_down_history(empty());
        g.set_up_history(empty());
    }

    fn apply(&self, s: Sample) {
        if self.stop.borrow().is_none() {
            return;
        }
        let Some(ui) = self.ui.upgrade() else { return };
        let g = ui.global::<HardwareGlobal>();
        let mut h = self.history.borrow_mut();

        push(&mut h.cpu, s.cpu);
        g.set_cpu(format!("{:.0}%", s.cpu * 100.0).into());
        let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1);
        g.set_cpu_detail(format!("{threads} threads").into());

        let ram = if s.ram_total > 0 {
            s.ram_used as f32 / s.ram_total as f32
        } else {
            0.0
        };
        push(&mut h.ram, ram);
        g.set_memory(format!("{:.1} GB", gb(s.ram_used)).into());
        g.set_memory_detail(format!("of {:.0} GB · {:.0}%", gb(s.ram_total), ram * 100.0).into());

        g.set_has_gpu(s.gpu.is_some());
        push(&mut h.gpu, s.gpu.unwrap_or(0.0));
        g.set_gpu(s.gpu.map_or("–".into(), |v| format!("{:.0}%", v * 100.0)).into());
        g.set_gpu_detail(
            match (s.vram_used, s.vram_total) {
                (Some(u), Some(t)) => format!("VRAM {:.1} of {:.0} GB", gb(u), gb(t)),
                (Some(u), None) => format!("VRAM {:.1} GB", gb(u)),
                _ if s.gpu.is_none() => "Not available".to_string(),
                _ => String::new(),
            }
            .into(),
        );

        push(&mut h.down, s.down);
        push(&mut h.up, s.up);
        g.set_down(rate(s.down).into());
        g.set_up(rate(s.up).into());
        g.set_ping(
            match s.ping {
                Ping::Pending => "Ping …".to_string(),
                Ping::Ms(ms) => format!("Ping {ms} ms"),
                Ping::Lost => "Ping timed out".to_string(),
            }
            .into(),
        );

        let scale = h.down.iter().chain(h.up.iter()).fold(NET_FLOOR, |m, &v| m.max(v));
        let model = |v: Vec<f32>| ModelRc::new(VecModel::from(v));
        g.set_cpu_history(model(h.cpu.iter().copied().collect()));
        g.set_gpu_history(model(h.gpu.iter().copied().collect()));
        g.set_memory_history(model(h.ram.iter().copied().collect()));
        g.set_down_history(model(h.down.iter().map(|&v| (v / scale) as f32).collect()));
        g.set_up_history(model(h.up.iter().map(|&v| (v / scale) as f32).collect()));
    }
}

fn gb(bytes: u64) -> f64 {
    bytes as f64 / (1024.0 * 1024.0 * 1024.0)
}

fn rate(bytes_per_sec: f64) -> String {
    let kb = bytes_per_sec / 1024.0;
    if kb >= 1024.0 {
        format!("{:.1} MB/s", kb / 1024.0)
    } else {
        format!("{kb:.0} KB/s")
    }
}

// --- Child process -----------------------------------------------------------

/// Runs the sampler process and forwards its samples to the UI until `stop` is set.
fn watch(stop: Arc<AtomicBool>) {
    let Ok(exe) = std::env::current_exe() else { return };
    let Ok(mut child) = Command::new(exe)
        .arg(SAMPLER_SWITCH)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
    else {
        return;
    };
    if let Some(out) = child.stdout.take() {
        for line in BufReader::new(out).lines() {
            if stop.load(Ordering::Relaxed) {
                break;
            }
            let Some(sample) = line.ok().as_deref().and_then(decode) else {
                break;
            };
            let _ = slint::invoke_from_event_loop(move || {
                HARDWARE.with(|h| {
                    if let Some(h) = h.borrow().upgrade() {
                        h.apply(sample);
                    }
                })
            });
        }
    }
    let _ = child.kill();
    let _ = child.wait();
}

/// Entry point of `inotch.exe --hardware-sampler`: one line per second on stdout.
/// Ends when the app closes the pipe, kills it, or goes away.
pub fn sampler_process() {
    // stdin is a pipe from the app: it ends when the app does.
    std::thread::spawn(|| {
        let mut sink = [0u8; 64];
        while matches!(std::io::stdin().read(&mut sink), Ok(n) if n > 0) {}
        std::process::exit(0);
    });
    let mut out = std::io::stdout().lock();
    sampler(|s| out.write_all(encode(&s).as_bytes()).and_then(|_| out.flush()).is_ok());
}

fn opt<T: std::fmt::Display>(v: Option<T>) -> String {
    v.map_or("-".to_string(), |v| v.to_string())
}

fn encode(s: &Sample) -> String {
    let ping = match s.ping {
        Ping::Pending => "p".to_string(),
        Ping::Ms(ms) => ms.to_string(),
        Ping::Lost => "x".to_string(),
    };
    format!(
        "{} {} {} {} {} {} {:.0} {:.0} {}\n",
        s.cpu,
        s.ram_used,
        s.ram_total,
        opt(s.gpu),
        opt(s.vram_used),
        opt(s.vram_total),
        s.down,
        s.up,
        ping
    )
}

fn decode(line: &str) -> Option<Sample> {
    let f: Vec<&str> = line.split_whitespace().collect();
    if f.len() != 9 {
        return None;
    }
    fn maybe<T: std::str::FromStr>(v: &str) -> Option<T> {
        v.parse().ok()
    }
    Some(Sample {
        cpu: f[0].parse().ok()?,
        ram_used: f[1].parse().ok()?,
        ram_total: f[2].parse().ok()?,
        gpu: maybe(f[3]),
        vram_used: maybe(f[4]),
        vram_total: maybe(f[5]),
        down: f[6].parse().ok()?,
        up: f[7].parse().ok()?,
        ping: match f[8] {
            "p" => Ping::Pending,
            "x" => Ping::Lost,
            ms => Ping::Ms(ms.parse().ok()?),
        },
    })
}

// --- Sampler (runs in the child process) ------------------------------------

fn sampler(mut emit: impl FnMut(Sample) -> bool) {
    let mut cpu = CpuMeter::new();
    let mut net = NetMeter::new();
    let gpu = Gpu::open();
    let mut pinger = Pinger::new();
    let mut ping = Ping::Pending;

    // First values after a short moment, then once a second.
    std::thread::sleep(Duration::from_millis(300));
    let start = Instant::now();
    let mut tick: u64 = 0;
    loop {
        let (ram_used, ram_total) = memory();
        let (gpu_load, vram_used) = gpu.as_ref().map_or((None, None), |g| g.read());
        let (down, up) = net.rates();
        let sample = Sample {
            cpu: cpu.usage(),
            ram_used,
            ram_total,
            gpu: gpu_load,
            vram_used,
            vram_total: gpu.as_ref().and_then(|g| g.vram_total),
            down,
            up,
            ping,
        };
        if !emit(sample) {
            return;
        }

        if tick.is_multiple_of(PING_EVERY) {
            if let Some(p) = pinger.as_mut() {
                ping = p.ping();
            }
        }
        tick += 1;
        if let Some(wait) = (start + Duration::from_secs(tick)).checked_duration_since(Instant::now()) {
            std::thread::sleep(wait);
        }
    }
}

fn ticks(f: FILETIME) -> u64 {
    ((f.dwHighDateTime as u64) << 32) | f.dwLowDateTime as u64
}

/// Whole-system CPU load from idle vs. busy time between two readings.
struct CpuMeter {
    idle: u64,
    total: u64,
}

impl CpuMeter {
    fn read() -> (u64, u64) {
        let (mut idle, mut kernel, mut user) = (FILETIME::default(), FILETIME::default(), FILETIME::default());
        unsafe {
            let _ = GetSystemTimes(Some(&mut idle), Some(&mut kernel), Some(&mut user));
        }
        // Kernel time includes idle time.
        (ticks(idle), ticks(kernel) + ticks(user))
    }

    fn new() -> CpuMeter {
        let (idle, total) = Self::read();
        CpuMeter { idle, total }
    }

    fn usage(&mut self) -> f32 {
        let (idle, total) = Self::read();
        let (di, dt) = (idle.saturating_sub(self.idle), total.saturating_sub(self.total));
        self.idle = idle;
        self.total = total;
        if dt == 0 {
            0.0
        } else {
            (1.0 - di as f32 / dt as f32).clamp(0.0, 1.0)
        }
    }
}

fn memory() -> (u64, u64) {
    let mut m = MEMORYSTATUSEX {
        dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    unsafe {
        if GlobalMemoryStatusEx(&mut m).is_err() {
            return (0, 0);
        }
    }
    (m.ullTotalPhys - m.ullAvailPhys, m.ullTotalPhys)
}

/// Received and sent bytes per second over physical network adapters.
struct NetMeter {
    last: Option<(Instant, u64, u64)>,
}

impl NetMeter {
    fn new() -> NetMeter {
        NetMeter {
            last: Self::totals().map(|(i, o)| (Instant::now(), i, o)),
        }
    }

    fn totals() -> Option<(u64, u64)> {
        unsafe {
            let mut table: *mut MIB_IF_TABLE2 = std::ptr::null_mut();
            if GetIfTable2(&mut table).0 != 0 || table.is_null() {
                return None;
            }
            let rows = std::slice::from_raw_parts((*table).Table.as_ptr(), (*table).NumEntries as usize);
            let (mut rx, mut tx) = (0u64, 0u64);
            for row in rows {
                let flags = row.InterfaceAndOperStatusFlags._bitfield;
                let hardware = flags & 0x1 != 0;
                let filter = flags & 0x2 != 0;
                if hardware && !filter && row.OperStatus == IfOperStatusUp && row.Type != IF_TYPE_SOFTWARE_LOOPBACK {
                    rx += row.InOctets;
                    tx += row.OutOctets;
                }
            }
            FreeMibTable(table as *const _);
            Some((rx, tx))
        }
    }

    fn rates(&mut self) -> (f64, f64) {
        let Some((rx, tx)) = Self::totals() else {
            return (0.0, 0.0);
        };
        let now = Instant::now();
        let result = match self.last {
            Some((t, prx, ptx)) => {
                let secs = now.duration_since(t).as_secs_f64().max(0.001);
                (
                    rx.saturating_sub(prx) as f64 / secs,
                    tx.saturating_sub(ptx) as f64 / secs,
                )
            }
            None => (0.0, 0.0),
        };
        self.last = Some((now, rx, tx));
        result
    }
}

/// GPU load and dedicated memory in use, from the performance counters.
struct Gpu {
    query: PDH_HQUERY,
    engines: PDH_HCOUNTER,
    memory: PDH_HCOUNTER,
    /// "luid_0x…_0x…" of the main adapter (most dedicated memory).
    luid: Option<String>,
    vram_total: Option<u64>,
}

/// The main graphics adapter: its LUID (as the counters name it) and dedicated memory.
fn main_adapter() -> Option<(String, u64)> {
    static ADAPTER: OnceLock<Option<(String, u64)>> = OnceLock::new();
    ADAPTER
        .get_or_init(|| unsafe {
            let factory: IDXGIFactory1 = CreateDXGIFactory1().ok()?;
            let mut best: Option<(String, u64)> = None;
            let mut i = 0;
            while let Ok(adapter) = factory.EnumAdapters1(i) {
                i += 1;
                let Ok(desc) = adapter.GetDesc1() else { continue };
                // Skip the software (WARP) adapter.
                if desc.Flags & 0x2 != 0 {
                    continue;
                }
                let memory = desc.DedicatedVideoMemory as u64;
                if best.as_ref().is_none_or(|(_, m)| memory > *m) {
                    let luid = format!(
                        "luid_0x{:08x}_0x{:08x}",
                        desc.AdapterLuid.HighPart as u32, desc.AdapterLuid.LowPart
                    );
                    best = Some((luid, memory));
                }
            }
            best
        })
        .clone()
}

impl Gpu {
    fn open() -> Option<Gpu> {
        unsafe {
            let mut query = PDH_HQUERY::default();
            if PdhOpenQueryW(PCWSTR::null(), 0, &mut query) != 0 {
                return None;
            }
            let (mut engines, mut memory) = (PDH_HCOUNTER::default(), PDH_HCOUNTER::default());
            if PdhAddEnglishCounterW(query, w!("\\GPU Engine(*)\\Utilization Percentage"), 0, &mut engines) != 0
                || PdhAddEnglishCounterW(query, w!("\\GPU Adapter Memory(*)\\Dedicated Usage"), 0, &mut memory) != 0
            {
                let _ = PdhCloseQuery(query);
                return None;
            }
            // Rates need two collections; this is the first.
            let _ = PdhCollectQueryData(query);
            let adapter = main_adapter();
            Some(Gpu {
                query,
                engines,
                memory,
                vram_total: adapter.as_ref().map(|(_, m)| *m).filter(|m| *m > 0),
                luid: adapter.map(|(l, _)| l),
            })
        }
    }

    fn read(&self) -> (Option<f32>, Option<u64>) {
        unsafe {
            if PdhCollectQueryData(self.query) != 0 {
                return (None, None);
            }
            let mine = |name: &str| {
                self.luid
                    .as_ref()
                    .is_none_or(|l| name.to_ascii_lowercase().contains(l.as_str()))
            };

            // Like Task Manager: add up each engine's use across processes, then
            // take the busiest engine.
            let mut per_engine: HashMap<String, f64> = HashMap::new();
            for (name, value) in values(self.engines, PDH_FMT(PDH_FMT_DOUBLE.0 | PDH_FMT_NOCAP100)) {
                if let (Some(at), true) = (name.find("luid"), mine(&name)) {
                    *per_engine.entry(name[at..].to_string()).or_default() += value.doubleValue;
                }
            }
            let load = per_engine
                .values()
                .fold(None::<f64>, |m, &v| Some(m.map_or(v, |m| m.max(v))));

            let vram = values(self.memory, PDH_FMT_LARGE)
                .into_iter()
                .filter(|(name, _)| mine(name))
                .map(|(_, v)| v.largeValue.max(0) as u64)
                .max();
            (load.map(|v| (v / 100.0).clamp(0.0, 1.0) as f32), vram)
        }
    }
}

impl Drop for Gpu {
    fn drop(&mut self) {
        unsafe {
            let _ = PdhCloseQuery(self.query);
        }
    }
}

/// Every instance of a wildcard counter, with its formatted value.
unsafe fn values(counter: PDH_HCOUNTER, format: PDH_FMT) -> Vec<(String, PDH_FMT_COUNTERVALUE_0)> {
    let (mut size, mut count) = (0u32, 0u32);
    if PdhGetFormattedCounterArrayW(counter, format, &mut size, &mut count, None) != PDH_MORE_DATA {
        return Vec::new();
    }
    // u64s keep the item array aligned.
    let mut buffer = vec![0u64; (size as usize).div_ceil(8)];
    let items = buffer.as_mut_ptr() as *mut PDH_FMT_COUNTERVALUE_ITEM_W;
    if PdhGetFormattedCounterArrayW(counter, format, &mut size, &mut count, Some(items)) != 0 {
        return Vec::new();
    }
    std::slice::from_raw_parts(items, count as usize)
        .iter()
        // 0 = valid data, 1 = new data.
        .filter(|item| item.FmtValue.CStatus <= 1)
        .map(|item| (item.szName.to_string().unwrap_or_default(), item.FmtValue.Anonymous))
        .collect()
}

/// ICMP echo to the weather host (resolved once).
struct Pinger {
    handle: HANDLE,
    address: Option<u32>,
    /// Echoes lost in a row; one lost echo isn't worth a warning.
    misses: u32,
    last: Ping,
}

impl Pinger {
    fn new() -> Option<Pinger> {
        let handle = unsafe { IcmpCreateFile().ok()? };
        Some(Pinger {
            handle,
            address: None,
            misses: 0,
            last: Ping::Pending,
        })
    }

    fn resolve() -> Option<u32> {
        PING_HOST.to_socket_addrs().ok()?.find_map(|a| match a.ip() {
            std::net::IpAddr::V4(ip) => Some(u32::from_ne_bytes(ip.octets())),
            _ => None,
        })
    }

    fn ping(&mut self) -> Ping {
        match self.echo() {
            Some(ms) => {
                self.misses = 0;
                self.last = Ping::Ms(ms);
            }
            None => {
                self.misses += 1;
                if self.misses >= 2 {
                    self.last = Ping::Lost;
                    // Look the host up again in case its address changed.
                    self.address = None;
                }
            }
        }
        self.last
    }

    fn echo(&mut self) -> Option<u32> {
        if self.address.is_none() {
            self.address = Self::resolve();
        }
        let address = self.address?;
        let data = [0u8; 8];
        let mut reply = vec![0u64; (std::mem::size_of::<ICMP_ECHO_REPLY>() + data.len() + 8).div_ceil(8) + 1];
        unsafe {
            let n = IcmpSendEcho(
                self.handle,
                address,
                data.as_ptr() as *const _,
                data.len() as u16,
                None,
                reply.as_mut_ptr() as *mut _,
                (reply.len() * 8) as u32,
                PING_TIMEOUT_MS,
            );
            let echo = &*(reply.as_ptr() as *const ICMP_ECHO_REPLY);
            (n > 0 && echo.Status == 0).then_some(echo.RoundTripTime)
        }
    }
}

impl Drop for Pinger {
    fn drop(&mut self) {
        unsafe {
            let _ = IcmpCloseHandle(self.handle);
        }
    }
}
