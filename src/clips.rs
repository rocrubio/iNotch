//! Clipboard history: copied text, images and files, newest first.
//!
//! * Event-driven: a message-only window gets `WM_CLIPBOARDUPDATE`
//!   (`AddClipboardFormatListener`), nothing polls.
//! * Content that apps mark as private (password managers) is skipped, using the
//!   documented clipboard formats Windows' own history honours.
//! * Stored encrypted for the current user with DPAPI (`CryptProtectData`):
//!   the list in `clipboard.dat`, each image (as PNG) and each copy of files
//!   in its own file under `clips\`.
//! * Images and files are kept up to 50 MB per copy. Larger file copies, and
//!   copies that include folders, are kept as links to the originals only.
//! * Image encoding and file backups run on a worker thread.
//! * Items are forgotten 48 hours after they were copied unless pinned.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};
use std::time::{Duration, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use slint::{ComponentHandle, Image, ModelRc, Rgba8Pixel, SharedPixelBuffer, Timer, TimerMode, VecModel};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HGLOBAL, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};
use windows::Win32::System::DataExchange::{
    AddClipboardFormatListener, CloseClipboard, GetClipboardData, GetClipboardSequenceNumber,
    IsClipboardFormatAvailable, OpenClipboard, RegisterClipboardFormatW,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
use windows::Win32::System::Ole::{CF_DIB, CF_HDROP, CF_UNICODETEXT};
use windows::Win32::UI::Shell::{DragQueryFileW, HDROP};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::config;
use crate::imaging;
use crate::shelf::format_size;
use crate::system;
use crate::{AppWindow, ClipItem, Clips, SettingsWindow};

pub const MAX_CLIPS: usize = 50;
const KEEP_FOR: i64 = 48 * 3600;
/// Larger text copies (whole documents, logs) are not kept.
const MAX_CHARS: usize = 50_000;
/// Images and files: the most kept per copy.
pub const MAX_BYTES: u64 = 50 * 1024 * 1024;
/// A clipboard bitmap is uncompressed: allow more before it becomes a PNG.
const MAX_DIB_BYTES: usize = 256 * 1024 * 1024;
/// All stored images and files together; past it the oldest unpinned go.
const MAX_STORED: u64 = 1024 * 1024 * 1024;
/// Thumbnails are made at twice the size they are shown.
const THUMB_W: u32 = 192;
const THUMB_H: u32 = 96;
const FILE: &str = "clipboard.dat";
const DIR: &str = "clips";
const SAVE_DELAY: Duration = Duration::from_secs(2);
const PRUNE_EVERY: Duration = Duration::from_secs(15 * 60);
const WM_CLIPBOARDUPDATE: u32 = 0x031D;
const KIND_TEXT: i32 = 0;
const KIND_IMAGE: i32 = 1;
const KIND_FILES: i32 = 2;

#[derive(Serialize, Deserialize, Clone)]
struct Clip {
    id: i32,
    #[serde(default)]
    text: String,
    /// Unix seconds of the (last) copy.
    time: i64,
    keep: bool,
    #[serde(default)]
    kind: Kind,
}

#[derive(Serialize, Deserialize, Clone, Default)]
enum Kind {
    #[default]
    Text,
    /// Stored as `clips\<id>.img` (PNG) and `clips\<id>.thumb`.
    Image {
        width: u32,
        height: u32,
        hash: u64,
        bytes: u64,
    },
    /// Stored as `clips\<id>.files` when `stored`.
    Files { files: Vec<FileRef>, stored: bool },
}

#[derive(Serialize, Deserialize, Clone, PartialEq)]
struct FileRef {
    path: PathBuf,
    size: u64,
    /// Unix seconds of the last write when copied.
    modified: u64,
    #[serde(default)]
    dir: bool,
}

impl Clip {
    /// Bytes this item keeps on disk.
    fn stored_bytes(&self) -> u64 {
        match &self.kind {
            Kind::Text => 0,
            Kind::Image { bytes, .. } => *bytes,
            Kind::Files { files, stored: true } => files.iter().map(|f| f.size).sum(),
            Kind::Files { .. } => 0,
        }
    }
}

/// What a worker thread produced for a new image.
struct NewImage {
    width: u32,
    height: u32,
    hash: u64,
    bytes: u64,
    thumb: imaging::Pixels,
}

thread_local! {
    static INSTANCE: RefCell<Weak<Clipboard>> = const { RefCell::new(Weak::new()) };
}

/// Runs `f` on the clipboard history, on the UI thread.
fn with_instance(f: impl FnOnce(&Rc<Clipboard>) + Send + 'static) {
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(this) = INSTANCE.with(|i| i.borrow().upgrade()) {
            f(&this);
        }
    });
}

/// Runs `f` on a new thread with COM (for WIC) initialised.
fn spawn_worker(f: impl FnOnce() + Send + 'static) {
    let _ = std::thread::Builder::new()
        .name("iNotch clipboard".into())
        .spawn(move || unsafe {
            let com = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
            f();
            if com {
                CoUninitialize();
            }
        });
}

pub struct Clipboard {
    ui: slint::Weak<AppWindow>,
    settings_ui: RefCell<slint::Weak<SettingsWindow>>,
    clips: RefCell<Vec<Clip>>,
    model: Rc<VecModel<ClipItem>>,
    /// Thumbnails (images) and icons (files), made when first shown.
    thumbs: RefCell<HashMap<i32, Option<Image>>>,
    /// Ids a worker is still writing files for.
    pending: RefCell<HashSet<i32>>,
    next_id: Cell<i32>,
    hwnd: Cell<HWND>,
    save_timer: Timer,
    prune_timer: Timer,
    retry_timer: Timer,
    copied_timer: Timer,
    /// Clipboard sequence number after the panel put an item back: not a new copy.
    own_seq: Cell<u32>,
}

impl Clipboard {
    pub fn start(app: &AppWindow) -> Rc<Clipboard> {
        let mut clips: Vec<Clip> = load();
        clips.retain(|c| c.keep || system::unix_now() - c.time < KEEP_FOR);
        let next_id = clips.iter().map(|c| c.id).max().unwrap_or(0) + 1;
        let this = Rc::new(Clipboard {
            ui: app.as_weak(),
            settings_ui: RefCell::new(slint::Weak::default()),
            clips: RefCell::new(clips),
            model: Rc::new(VecModel::default()),
            thumbs: RefCell::new(HashMap::new()),
            pending: RefCell::new(HashSet::new()),
            next_id: Cell::new(next_id),
            hwnd: Cell::new(HWND::default()),
            save_timer: Timer::default(),
            prune_timer: Timer::default(),
            retry_timer: Timer::default(),
            copied_timer: Timer::default(),
            own_seq: Cell::new(0),
        });
        app.global::<Clips>().set_items(ModelRc::from(this.model.clone()));
        this.sweep();
        // Files put back on the clipboard by an earlier run.
        let _ = std::fs::remove_dir_all(restore_dir());
        this.refresh();
        this.wire(app);

        INSTANCE.with(|i| *i.borrow_mut() = Rc::downgrade(&this));
        this.hwnd.set(create_listener());

        let weak = Rc::downgrade(&this);
        this.prune_timer.start(TimerMode::Repeated, PRUNE_EVERY, move || {
            if let Some(this) = weak.upgrade() {
                this.prune();
            }
        });
        this
    }

    fn wire(self: &Rc<Self>, app: &AppWindow) {
        let g = app.global::<Clips>();
        let weak = Rc::downgrade(self);
        let with = |f: fn(&Rc<Clipboard>, i32)| {
            let weak = weak.clone();
            move |id: i32| {
                if let Some(this) = weak.upgrade() {
                    f(&this, id);
                }
            }
        };
        g.on_copy(with(Clipboard::copy_back));
        g.on_toggle_keep(with(|this, id| {
            if let Some(c) = this.clips.borrow_mut().iter_mut().find(|c| c.id == id) {
                c.keep = !c.keep;
                c.time = system::unix_now();
            }
            this.changed();
        }));
        g.on_delete(with(|this, id| {
            this.clips.borrow_mut().retain(|c| c.id != id);
            this.changed();
        }));
        let weak = weak.clone();
        g.on_clear(move || {
            if let Some(this) = weak.upgrade() {
                this.clips.borrow_mut().retain(|c| c.keep);
                this.changed();
            }
        });
    }

    /// Settings › Clipboard: history size, pinned items, clearing.
    pub fn attach_settings(self: &Rc<Self>, window: &SettingsWindow) {
        *self.settings_ui.borrow_mut() = window.as_weak();
        let weak = Rc::downgrade(self);
        let with = |f: fn(&Clipboard, i32)| {
            let weak = weak.clone();
            move |id: i32| {
                if let Some(this) = weak.upgrade() {
                    f(&this, id);
                }
            }
        };
        window.on_clip_unpin(with(|this, id| {
            if let Some(c) = this.clips.borrow_mut().iter_mut().find(|c| c.id == id) {
                c.keep = false;
                // Back in the history for another 48 hours.
                c.time = system::unix_now();
            }
            this.changed();
        }));
        window.on_clip_delete(with(|this, id| {
            this.clips.borrow_mut().retain(|c| c.id != id);
            this.changed();
        }));
        let weak = weak.clone();
        window.on_clip_clear_history(move || {
            if let Some(this) = weak.upgrade() {
                this.clips.borrow_mut().retain(|c| c.keep);
                this.changed();
            }
        });
        self.refresh();
    }

    /// Ages are relative: refresh them whenever the panel is shown.
    pub fn refresh(&self) {
        let now = system::unix_now();
        let items: Vec<ClipItem> = self.clips.borrow().iter().map(|c| self.item(c, now)).collect();
        if let Some(w) = self.settings_ui.borrow().upgrade() {
            w.set_clip_count(items.iter().filter(|c| !c.keep).count() as i32);
            let kept: Vec<ClipItem> = items.iter().filter(|c| c.keep).cloned().collect();
            w.set_clip_kept(ModelRc::new(VecModel::from(kept)));
        }
        self.model.set_vec(items);
    }

    fn item(&self, c: &Clip, now: i64) -> ClipItem {
        let (kind, preview, detail) = match &c.kind {
            Kind::Text => (KIND_TEXT, preview(&c.text), String::new()),
            Kind::Image {
                width, height, bytes, ..
            } => (
                KIND_IMAGE,
                "Image".to_string(),
                format!("{width} × {height} · {}", format_size(*bytes)),
            ),
            Kind::Files { files, stored } => {
                let (preview, detail) = describe_files(files, *stored);
                (KIND_FILES, preview, detail)
            }
        };
        let thumb = if kind == KIND_TEXT { None } else { self.thumb(c) };
        ClipItem {
            id: c.id,
            kind,
            preview: preview.into(),
            detail: detail.into(),
            has_thumb: thumb.is_some(),
            thumb: thumb.unwrap_or_default(),
            age: age(c.time, now).into(),
            keep: c.keep,
        }
    }

    fn thumb(&self, c: &Clip) -> Option<Image> {
        if let Some(t) = self.thumbs.borrow().get(&c.id) {
            return t.clone();
        }
        let image = match &c.kind {
            Kind::Image { .. } => read_secret(&stored_path(c.id, "thumb")).and_then(|b| thumb_from_bytes(&b)),
            Kind::Files { files, .. } => files
                .first()
                .filter(|f| f.path.exists())
                .and_then(|f| crate::audio::program_icon(&f.path.to_string_lossy()))
                .map(|icon| {
                    Image::from_rgba8(SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(
                        &icon.rgba, icon.size, icon.size,
                    ))
                }),
            Kind::Text => None,
        };
        self.thumbs.borrow_mut().insert(c.id, image.clone());
        image
    }

    fn changed(&self) {
        self.sweep();
        self.refresh();
        self.save_later();
    }

    /// Deletes stored files (and drops thumbnails) of items no longer in the list.
    fn sweep(&self) {
        let live: HashSet<i32> = self
            .clips
            .borrow()
            .iter()
            .filter(|c| !matches!(c.kind, Kind::Text))
            .map(|c| c.id)
            .collect();
        self.thumbs.borrow_mut().retain(|id, _| live.contains(id));
        let Ok(entries) = std::fs::read_dir(clips_dir()) else {
            return;
        };
        let pending = self.pending.borrow();
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let id = name.split('.').next().and_then(|s| s.parse::<i32>().ok());
            if id.is_none_or(|id| !live.contains(&id) && !pending.contains(&id)) {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }

    fn prune(&self) {
        let now = system::unix_now();
        let before = self.clips.borrow().len();
        self.clips.borrow_mut().retain(|c| c.keep || now - c.time < KEEP_FOR);
        if self.clips.borrow().len() != before {
            self.changed();
        }
    }

    /// Reads the new clipboard content. Another program may still hold the
    /// clipboard open: retry a few times, shortly after.
    fn capture(self: &Rc<Self>, attempt: u32) {
        if unsafe { GetClipboardSequenceNumber() } == self.own_seq.get() {
            return;
        }
        match read_clipboard(self.hwnd.get()) {
            Read::Text(text) => self.add_text(text),
            Read::Image(source) => self.add_image(source),
            Read::Files(paths) => self.add_files(paths),
            Read::Skip => {}
            Read::Busy if attempt < 4 => {
                let weak = Rc::downgrade(self);
                self.retry_timer
                    .start(TimerMode::SingleShot, Duration::from_millis(40 << attempt), move || {
                        if let Some(this) = weak.upgrade() {
                            this.capture(attempt + 1);
                        }
                    });
            }
            Read::Busy => {}
        }
    }

    fn new_id(&self) -> i32 {
        let id = self.next_id.get();
        self.next_id.set(id + 1);
        id
    }

    /// Puts `clip` on top, replacing the item `same` finds (whose pin it keeps).
    fn insert(&self, mut clip: Clip, same: impl Fn(&Clip) -> bool) {
        let now = system::unix_now();
        {
            let mut clips = self.clips.borrow_mut();
            if let Some(i) = clips.iter().position(same) {
                clip.keep |= clips.remove(i).keep;
            }
            clips.insert(0, clip);
            // Over the limits: drop the oldest unpinned items (never the new one).
            while clips.len() > MAX_CLIPS {
                match clips.iter().rposition(|c| !c.keep).filter(|&i| i > 0) {
                    Some(i) => drop(clips.remove(i)),
                    None => break,
                }
            }
            while clips.iter().map(Clip::stored_bytes).sum::<u64>() > MAX_STORED {
                match clips
                    .iter()
                    .rposition(|c| !c.keep && c.stored_bytes() > 0)
                    .filter(|&i| i > 0)
                {
                    Some(i) => drop(clips.remove(i)),
                    None => break,
                }
            }
            clips.retain(|c| c.keep || now - c.time < KEEP_FOR);
        }
        self.changed();
    }

    fn add_text(&self, text: String) {
        if text.trim().is_empty() || text.chars().count() > MAX_CHARS {
            return;
        }
        let clip = Clip {
            id: self.new_id(),
            text: text.clone(),
            time: system::unix_now(),
            keep: false,
            kind: Kind::Text,
        };
        // Copying the same text again moves it to the top.
        self.insert(clip, |c| matches!(c.kind, Kind::Text) && c.text == text);
    }

    fn add_image(&self, source: ImageSource) {
        let id = self.new_id();
        let time = system::unix_now();
        self.pending.borrow_mut().insert(id);
        spawn_worker(move || {
            let image = store_image(id, source);
            with_instance(move |this| this.image_stored(id, time, image));
        });
    }

    fn image_stored(&self, id: i32, time: i64, image: Option<NewImage>) {
        self.pending.borrow_mut().remove(&id);
        let Some(image) = image else {
            self.sweep();
            return;
        };
        let thumb = thumb_image(&image.thumb);
        self.thumbs.borrow_mut().insert(id, Some(thumb));
        let hash = image.hash;
        let kind = Kind::Image {
            width: image.width,
            height: image.height,
            hash,
            bytes: image.bytes,
        };
        let clip = Clip {
            id,
            text: String::new(),
            time,
            keep: false,
            kind,
        };
        // Copying the same image again moves it to the top.
        self.insert(clip, |c| matches!(c.kind, Kind::Image { hash: h, .. } if h == hash));
    }

    fn add_files(&self, paths: Vec<PathBuf>) {
        let files: Vec<FileRef> = paths.iter().filter_map(|p| file_ref(p)).collect();
        if files.is_empty() {
            return;
        }
        let id = self.new_id();
        let storable = can_store(&files);
        let kind = Kind::Files {
            files: files.clone(),
            stored: false,
        };
        let clip = Clip {
            id,
            text: String::new(),
            time: system::unix_now(),
            keep: false,
            kind,
        };
        let same_paths = |c: &Clip| match &c.kind {
            Kind::Files { files: other, .. } => {
                other.len() == files.len() && other.iter().zip(&files).all(|(a, b)| a.path == b.path)
            }
            _ => false,
        };
        self.insert(clip, same_paths);
        if !storable {
            return;
        }
        self.pending.borrow_mut().insert(id);
        spawn_worker(move || {
            let ok = store_files(id, &files);
            with_instance(move |this| this.files_stored(id, ok));
        });
    }

    fn files_stored(&self, id: i32, ok: bool) {
        self.pending.borrow_mut().remove(&id);
        if let Some(Kind::Files { stored, .. }) = self
            .clips
            .borrow_mut()
            .iter_mut()
            .find(|c| c.id == id)
            .map(|c| &mut c.kind)
        {
            *stored = ok;
        }
        // Removed meanwhile, or failed: sweep deletes what was written.
        self.changed();
    }

    fn copy_back(self: &Rc<Self>, id: i32) {
        let Some(clip) = self.clips.borrow().iter().find(|c| c.id == id).cloned() else {
            return;
        };
        match clip.kind {
            Kind::Text => {
                crate::platform::write_clipboard_text(&clip.text);
                self.copied(id);
            }
            Kind::Image { .. } => {
                let pixels = read_secret(&stored_path(id, "img")).and_then(|png| {
                    let pixels = imaging::decode(&png).ok()?;
                    Some((png, pixels))
                });
                if let Some((png, pixels)) = pixels {
                    let dib = imaging::pixels_to_dib(&pixels);
                    let png_format = unsafe { RegisterClipboardFormatW(w!("PNG")) };
                    if crate::platform::write_clipboard(&[(CF_DIB.0 as u32, &dib), (png_format, &png)]) {
                        self.copied(id);
                    }
                }
            }
            Kind::Files { files, stored } => {
                let unchanged = files.iter().all(|f| file_ref(&f.path).is_some_and(|now| now == *f));
                if unchanged || !stored {
                    let paths: Vec<PathBuf> = files.into_iter().map(|f| f.path).filter(|p| p.exists()).collect();
                    if !paths.is_empty() {
                        self.put_files(id, &paths);
                    }
                    return;
                }
                // The originals changed or are gone: put back the copies kept here.
                spawn_worker(move || {
                    let paths = restore_files(id);
                    with_instance(move |this| {
                        if let Some(paths) = paths {
                            this.put_files(id, &paths);
                        }
                    });
                });
            }
        }
    }

    fn put_files(&self, id: i32, paths: &[PathBuf]) {
        let drop = hdrop(paths);
        let effect_format = unsafe { RegisterClipboardFormatW(w!("Preferred DropEffect")) };
        // DROPEFFECT_COPY: pasting copies, it never moves the originals.
        let copy = 1u32.to_le_bytes();
        if crate::platform::write_clipboard(&[(CF_HDROP.0 as u32, &drop), (effect_format, &copy)]) {
            self.copied(id);
        }
    }

    /// Marks the item "Copied" for a moment.
    fn copied(&self, id: i32) {
        self.own_seq.set(unsafe { GetClipboardSequenceNumber() });
        if let Some(ui) = self.ui.upgrade() {
            ui.global::<Clips>().set_copied(id);
        }
        let ui = self.ui.clone();
        self.copied_timer
            .start(TimerMode::SingleShot, Duration::from_millis(1400), move || {
                if let Some(ui) = ui.upgrade() {
                    ui.global::<Clips>().set_copied(-1);
                }
            });
    }

    fn save_later(&self) {
        let clips = self.clips.borrow().clone();
        self.save_timer
            .start(TimerMode::SingleShot, SAVE_DELAY, move || save(&clips));
    }

    /// Writes pending changes (at exit).
    pub fn flush(&self) {
        if self.save_timer.running() {
            self.save_timer.stop();
            save(&self.clips.borrow());
        }
    }
}

// --- Reading the clipboard --------------------------------------------------

enum ImageSource {
    Png(Vec<u8>),
    Dib(Vec<u8>),
}

enum Read {
    Text(String),
    Image(ImageSource),
    Files(Vec<PathBuf>),
    Skip,
    Busy,
}

fn available(format: u32) -> bool {
    unsafe { IsClipboardFormatAvailable(format).is_ok() }
}

fn read_clipboard(hwnd: HWND) -> Read {
    let png = unsafe { RegisterClipboardFormatW(w!("PNG")) };
    let wanted = [CF_HDROP.0 as u32, CF_UNICODETEXT.0 as u32, png, CF_DIB.0 as u32];
    if !wanted.iter().any(|f| available(*f)) {
        return Read::Skip;
    }
    unsafe {
        // Formats apps set to keep content out of clipboard history and monitors.
        let exclude = RegisterClipboardFormatW(w!("ExcludeClipboardContentFromMonitorProcessing"));
        let ignore = RegisterClipboardFormatW(w!("Clipboard Viewer Ignore"));
        let history = RegisterClipboardFormatW(w!("CanIncludeInClipboardHistory"));
        if available(exclude) || available(ignore) {
            return Read::Skip;
        }
        if OpenClipboard(Some(hwnd)).is_err() {
            return Read::Busy;
        }
        let result = (|| {
            if available(history) {
                // A DWORD: 0 means "do not keep in history".
                let flag = global_bytes(history, 4)?;
                if flag.len() >= 4 && u32::from_le_bytes([flag[0], flag[1], flag[2], flag[3]]) == 0 {
                    return None;
                }
            }
            // Explorer's file copies first; text before pictures, since apps
            // like Excel and Word put a picture of the text there too.
            if available(CF_HDROP.0 as u32) {
                return Some(Read::Files(read_hdrop()));
            }
            if available(CF_UNICODETEXT.0 as u32) {
                return read_text().map(Read::Text);
            }
            if available(png) {
                if let Some(bytes) = global_bytes(png, MAX_BYTES as usize) {
                    return Some(Read::Image(ImageSource::Png(bytes)));
                }
            }
            if available(CF_DIB.0 as u32) {
                return global_bytes(CF_DIB.0 as u32, MAX_DIB_BYTES).map(|b| Read::Image(ImageSource::Dib(b)));
            }
            None
        })();
        let _ = CloseClipboard();
        result.unwrap_or(Read::Skip)
    }
}

/// A copy of a clipboard format's memory, if it is at most `max` bytes.
/// The clipboard must be open.
unsafe fn global_bytes(format: u32, max: usize) -> Option<Vec<u8>> {
    unsafe {
        let handle = GetClipboardData(format).ok()?;
        let mem = HGLOBAL(handle.0);
        let size = GlobalSize(mem);
        if size == 0 || size > max {
            return None;
        }
        let ptr = GlobalLock(mem) as *const u8;
        if ptr.is_null() {
            return None;
        }
        let bytes = std::slice::from_raw_parts(ptr, size).to_vec();
        let _ = GlobalUnlock(mem);
        Some(bytes)
    }
}

unsafe fn read_text() -> Option<String> {
    unsafe {
        let handle = GetClipboardData(CF_UNICODETEXT.0 as u32).ok()?;
        let mem = HGLOBAL(handle.0);
        let ptr = GlobalLock(mem) as *const u16;
        if ptr.is_null() {
            return None;
        }
        // Bounded by the allocation size, in case the text is not terminated.
        let max = GlobalSize(mem) / 2;
        let mut len = 0;
        while len < max && *ptr.add(len) != 0 {
            len += 1;
        }
        let text = String::from_utf16_lossy(std::slice::from_raw_parts(ptr, len));
        let _ = GlobalUnlock(mem);
        Some(text)
    }
}

unsafe fn read_hdrop() -> Vec<PathBuf> {
    unsafe {
        let Ok(handle) = GetClipboardData(CF_HDROP.0 as u32) else {
            return Vec::new();
        };
        let drop = HDROP(handle.0);
        let count = DragQueryFileW(drop, u32::MAX, None);
        (0..count)
            .map(|i| {
                let len = DragQueryFileW(drop, i, None) as usize;
                let mut buf = vec![0u16; len + 1];
                let got = DragQueryFileW(drop, i, Some(&mut buf)) as usize;
                PathBuf::from(String::from_utf16_lossy(&buf[..got]))
            })
            .collect()
    }
}

/// CF_HDROP data: a DROPFILES header, then the paths (UTF-16, each
/// terminated, the list ended by an extra terminator).
fn hdrop(paths: &[PathBuf]) -> Vec<u8> {
    let mut data = Vec::new();
    data.extend_from_slice(&20u32.to_le_bytes()); // offset of the paths
    data.extend_from_slice(&[0; 8]); // drop point
    data.extend_from_slice(&0u32.to_le_bytes()); // fNC
    data.extend_from_slice(&1u32.to_le_bytes()); // fWide
    for path in paths {
        for unit in path.to_string_lossy().encode_utf16().chain(Some(0)) {
            data.extend_from_slice(&unit.to_le_bytes());
        }
    }
    data.extend_from_slice(&[0, 0]);
    data
}

fn create_listener() -> HWND {
    unsafe {
        let instance = GetModuleHandleW(None).unwrap_or_default();
        let class = WNDCLASSW {
            lpfnWndProc: Some(listener_proc),
            hInstance: instance.into(),
            lpszClassName: w!("iNotchClipboard"),
            ..Default::default()
        };
        RegisterClassW(&class);
        let Ok(hwnd) = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("iNotchClipboard"),
            PCWSTR::null(),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            Some(instance.into()),
            None,
        ) else {
            return HWND::default();
        };
        let _ = AddClipboardFormatListener(hwnd);
        hwnd
    }
}

unsafe extern "system" fn listener_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == WM_CLIPBOARDUPDATE {
        // Run after the message is handled: the owner may still be writing.
        let _ = slint::invoke_from_event_loop(|| {
            if let Some(this) = INSTANCE.with(|i| i.borrow().upgrade()) {
                this.capture(0);
            }
        });
        return LRESULT(0);
    }
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

// --- Images and files (worker threads) ---------------------------------------

/// Encodes, measures and stores a new image. None if it is not an image or too big.
fn store_image(id: i32, source: ImageSource) -> Option<NewImage> {
    let (png, hash) = match source {
        ImageSource::Png(bytes) => {
            let hash = fnv1a(&bytes);
            (bytes, hash)
        }
        ImageSource::Dib(dib) => {
            let hash = fnv1a(&dib);
            (imaging::dib_to_png(&dib).ok()?, hash)
        }
    };
    if png.len() as u64 > MAX_BYTES {
        return None;
    }
    let (width, height) = imaging::size(&png).ok()?;
    let thumb = imaging::thumbnail(&png, THUMB_W, THUMB_H).ok()?;
    let mut thumb_bytes = Vec::with_capacity(8 + thumb.bgra.len());
    thumb_bytes.extend_from_slice(&thumb.width.to_le_bytes());
    thumb_bytes.extend_from_slice(&thumb.height.to_le_bytes());
    thumb_bytes.extend_from_slice(&thumb.bgra);
    if !write_secret(&stored_path(id, "img"), &png) || !write_secret(&stored_path(id, "thumb"), &thumb_bytes) {
        return None;
    }
    Some(NewImage {
        width,
        height,
        hash,
        bytes: png.len() as u64,
        thumb,
    })
}

/// Keeps an encrypted copy of the files: for each one its name, size and bytes.
fn store_files(id: i32, files: &[FileRef]) -> bool {
    let total: u64 = files.iter().map(|f| f.size).sum();
    let mut archive = Vec::with_capacity(total as usize + files.len() * 64);
    let mut data_total = 0;
    for f in files {
        let name = f
            .path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let Ok(file) = std::fs::File::open(&f.path) else {
            return false;
        };
        archive.extend_from_slice(&(name.len() as u32).to_le_bytes());
        archive.extend_from_slice(name.as_bytes());
        archive.extend_from_slice(&0u64.to_le_bytes());
        let data_start = archive.len();
        // Read at most the limit, even if the file grew since it was copied.
        if file.take(MAX_BYTES + 1 - data_total).read_to_end(&mut archive).is_err() {
            return false;
        }
        let len = (archive.len() - data_start) as u64;
        archive[data_start - 8..data_start].copy_from_slice(&len.to_le_bytes());
        data_total += len;
        if data_total > MAX_BYTES {
            return false;
        }
    }
    write_secret(&stored_path(id, "files"), &archive)
}

/// Writes the kept copies to a temporary folder; returns their paths.
fn restore_files(id: i32) -> Option<Vec<PathBuf>> {
    let archive = read_secret(&stored_path(id, "files"))?;
    let dir = restore_dir().join(id.to_string());
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).ok()?;
    let mut paths = Vec::new();
    for (name, data) in unpack(&archive)? {
        // Only a plain file name: never a path that leaves the folder.
        let name = Path::new(&name).file_name()?.to_string_lossy().into_owned();
        let mut path = dir.join(&name);
        let mut n = 2;
        while paths.contains(&path) {
            let p = Path::new(&name);
            let stem = p
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default();
            let ext = p
                .extension()
                .map(|e| format!(".{}", e.to_string_lossy()))
                .unwrap_or_default();
            path = dir.join(format!("{stem} ({n}){ext}"));
            n += 1;
        }
        std::fs::write(&path, data).ok()?;
        paths.push(path);
    }
    Some(paths)
}

fn unpack(mut archive: &[u8]) -> Option<Vec<(String, &[u8])>> {
    let mut files = Vec::new();
    while !archive.is_empty() {
        let name_len = u32::from_le_bytes(archive.get(..4)?.try_into().ok()?) as usize;
        let name = String::from_utf8(archive.get(4..4 + name_len)?.to_vec()).ok()?;
        archive = &archive[4 + name_len..];
        let len = u64::from_le_bytes(archive.get(..8)?.try_into().ok()?) as usize;
        let data = archive.get(8..8 + len)?;
        archive = &archive[8 + len..];
        files.push((name, data));
    }
    Some(files)
}

fn file_ref(path: &Path) -> Option<FileRef> {
    let meta = std::fs::metadata(path).ok()?;
    let modified = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs());
    Some(FileRef {
        path: path.to_path_buf(),
        size: if meta.is_dir() { 0 } else { meta.len() },
        modified,
        dir: meta.is_dir(),
    })
}

/// Plain files, at most `MAX_BYTES` together.
fn can_store(files: &[FileRef]) -> bool {
    files.iter().all(|f| !f.dir) && files.iter().map(|f| f.size).sum::<u64>() <= MAX_BYTES
}

/// A stable hash, to notice the same image copied again.
fn fnv1a(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, b| {
        (h ^ *b as u64).wrapping_mul(0x100_0000_01b3)
    })
}

fn thumb_from_bytes(bytes: &[u8]) -> Option<Image> {
    let width = u32::from_le_bytes(bytes.get(..4)?.try_into().ok()?);
    let height = u32::from_le_bytes(bytes.get(4..8)?.try_into().ok()?);
    let bgra = bytes.get(8..8 + (width * height * 4) as usize)?.to_vec();
    Some(thumb_image(&imaging::Pixels { width, height, bgra }))
}

fn thumb_image(pixels: &imaging::Pixels) -> Image {
    let mut buffer = SharedPixelBuffer::<Rgba8Pixel>::new(pixels.width, pixels.height);
    for (dst, src) in buffer.make_mut_slice().iter_mut().zip(pixels.bgra.as_chunks::<4>().0) {
        *dst = Rgba8Pixel {
            r: src[2],
            g: src[1],
            b: src[0],
            a: src[3],
        };
    }
    Image::from_rgba8(buffer)
}

// --- Display ----------------------------------------------------------------

/// One line: whitespace collapsed, at most ~140 characters.
fn preview(text: &str) -> String {
    let mut out = String::new();
    for word in text.split_whitespace() {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(word);
        if out.chars().count() > 140 {
            return out.chars().take(140).collect::<String>() + "…";
        }
    }
    out
}

/// Name(s) and a detail line such as "PDF · 1.2 MB" or "3 files · 4.5 MB".
fn describe_files(files: &[FileRef], stored: bool) -> (String, String) {
    let name = |f: &FileRef| {
        f.path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default()
    };
    let total: u64 = files.iter().map(|f| f.size).sum();
    let preview = files.iter().map(name).collect::<Vec<_>>().join(", ");
    let mut detail = match files {
        [f] if f.dir => "Folder".to_string(),
        [f] => {
            let ext = f
                .path
                .extension()
                .map(|e| e.to_string_lossy().to_uppercase())
                .unwrap_or_default();
            if ext.is_empty() {
                format_size(total)
            } else {
                format!("{ext} · {}", format_size(total))
            }
        }
        _ if files.iter().all(|f| !f.dir) => format!("{} files · {}", files.len(), format_size(total)),
        _ => format!("{} items", files.len()),
    };
    if !stored && !can_store(files) {
        detail.push_str(" · link only");
    }
    (preview, detail)
}

fn age(t: i64, now: i64) -> String {
    let s = (now - t).max(0);
    match s {
        0..60 => "now".into(),
        60..3600 => format!("{} min", s / 60),
        _ => format!("{} h", s / 3600),
    }
}

// --- Storage (DPAPI) --------------------------------------------------------

fn clips_dir() -> PathBuf {
    config::data_dir().join(DIR)
}

fn stored_path(id: i32, ext: &str) -> PathBuf {
    clips_dir().join(format!("{id}.{ext}"))
}

/// Where kept files are written to be pasted when the originals are gone.
fn restore_dir() -> PathBuf {
    std::env::temp_dir().join("iNotch")
}

fn write_secret(path: &Path, bytes: &[u8]) -> bool {
    let Some(sealed) = config::protect(bytes, "iNotch clipboard") else {
        return false;
    };
    let _ = std::fs::create_dir_all(clips_dir());
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, sealed).is_ok() && std::fs::rename(&tmp, path).is_ok()
}

fn read_secret(path: &Path) -> Option<Vec<u8>> {
    config::unprotect(&std::fs::read(path).ok()?)
}

fn load() -> Vec<Clip> {
    let Ok(bytes) = std::fs::read(config::data_dir().join(FILE)) else {
        return Vec::new();
    };
    config::unprotect(&bytes)
        .and_then(|json| serde_json::from_slice(&json).ok())
        .unwrap_or_default()
}

fn save(clips: &[Clip]) {
    if clips.is_empty() {
        let _ = std::fs::remove_file(config::data_dir().join(FILE));
        return;
    }
    if let Some(bytes) = serde_json::to_vec(clips)
        .ok()
        .and_then(|json| config::protect(&json, "iNotch clipboard"))
    {
        config::write_file(FILE, &bytes);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_text_items_still_load() {
        let clips: Vec<Clip> = serde_json::from_str(r#"[{"id":3,"text":"hi","time":5,"keep":true}]"#).unwrap();
        assert!(matches!(clips[0].kind, Kind::Text));
        assert_eq!(clips[0].text, "hi");
    }

    #[test]
    fn archive_round_trip() {
        let mut archive = Vec::new();
        for (name, data) in [("a.txt", &b"hello"[..]), ("b.bin", &[0u8, 1, 2][..])] {
            archive.extend_from_slice(&(name.len() as u32).to_le_bytes());
            archive.extend_from_slice(name.as_bytes());
            archive.extend_from_slice(&(data.len() as u64).to_le_bytes());
            archive.extend_from_slice(data);
        }
        let files = unpack(&archive).unwrap();
        assert_eq!(
            files,
            vec![
                ("a.txt".to_string(), &b"hello"[..]),
                ("b.bin".to_string(), &[0u8, 1, 2][..])
            ]
        );
        assert!(unpack(&archive[..archive.len() - 1]).is_none());
    }

    #[test]
    fn hdrop_layout() {
        let data = hdrop(&[PathBuf::from("C:\\a"), PathBuf::from("D:\\b")]);
        assert_eq!(&data[..4], &20u32.to_le_bytes());
        let wide: Vec<u16> = data[20..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        assert_eq!(String::from_utf16_lossy(&wide), "C:\\a\0D:\\b\0\0");
    }

    #[test]
    fn file_descriptions() {
        let f = |p: &str, size, dir| FileRef {
            path: PathBuf::from(p),
            size,
            modified: 0,
            dir,
        };
        assert_eq!(
            describe_files(&[f("C:\\x\\Report.pdf", 2048, false)], true),
            ("Report.pdf".into(), "PDF · 2.0 KB".into())
        );
        assert_eq!(
            describe_files(&[f("a.txt", 10, false), f("b.txt", 20, false)], true).1,
            "2 files · 30 B"
        );
        assert_eq!(
            describe_files(&[f("C:\\Photos", 0, true)], false).1,
            "Folder · link only"
        );
        assert_eq!(
            describe_files(&[f("big.iso", MAX_BYTES + 1, false)], false).1,
            "ISO · 50 MB · link only"
        );
    }
}
