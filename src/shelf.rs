//! Shelf: files dropped on the notch, held as paths only (nothing is copied).
//!
//! The overlay window is an OLE drop target; dragging files onto the notch opens
//! the Shelf. Dragging a file out of the Shelf is a normal shell drag (the target
//! decides copy or move) and the Shelf forgets it once it was dropped somewhere.
//! The Shelf is empty at every start.

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};

use slint::{ComponentHandle, Image, ModelRc, Rgba8Pixel, SharedPixelBuffer, VecModel};
use windows::core::{implement, Ref, BOOL, HRESULT, HSTRING};
use windows::Win32::Foundation::{HWND, POINT, POINTL};
use windows::Win32::System::Com::{
    CoCreateInstance, IDataObject, CLSCTX_INPROC_SERVER, DVASPECT_CONTENT, FORMATETC, TYMED_HGLOBAL,
};
use windows::Win32::System::Ole::{
    IDropSource, IDropSource_Impl, IDropTarget, IDropTarget_Impl, RegisterDragDrop, ReleaseStgMedium, CF_HDROP,
    DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_LINK, DROPEFFECT_MOVE, DROPEFFECT_NONE,
};
use windows::Win32::System::SystemServices::{MK_LBUTTON, MODIFIERKEYS_FLAGS};
use windows::Win32::UI::Shell::{
    BHID_DataObject, CLSID_DragDropHelper, DragQueryFileW, IDropTargetHelper, IShellItem, SHCreateItemFromParsingName,
    SHDoDragDrop, ShellExecuteW, HDROP,
};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

use crate::audio;
use crate::notch::Notch;
use crate::platform;
use crate::{AppWindow, Shelf as ShelfGlobal, ShelfItem};

pub const MAX_ITEMS: usize = 30;

const DRAGDROP_S_DROP: HRESULT = HRESULT(0x0004_0100);
const DRAGDROP_S_CANCEL: HRESULT = HRESULT(0x0004_0101);
const DRAGDROP_S_USEDEFAULTCURSORS: HRESULT = HRESULT(0x0004_0102);

pub struct Shelf {
    ui: slint::Weak<AppWindow>,
    notch: Rc<Notch>,
    paths: RefCell<Vec<PathBuf>>,
    model: Rc<VecModel<ShelfItem>>,
    /// A drag out of the Shelf is running: ignore it if it comes back over the notch.
    dragging_out: Cell<bool>,
}

impl Shelf {
    pub fn start(app: &AppWindow, notch: Rc<Notch>) -> Rc<Shelf> {
        let shelf = Rc::new(Shelf {
            ui: app.as_weak(),
            notch,
            paths: RefCell::new(Vec::new()),
            model: Rc::new(VecModel::default()),
            dragging_out: Cell::new(false),
        });
        let g = app.global::<ShelfGlobal>();
        g.set_items(ModelRc::from(shelf.model.clone()));

        let weak = Rc::downgrade(&shelf);
        let with = |f: fn(&Rc<Shelf>, usize)| {
            let weak = weak.clone();
            move |index: i32| {
                if let Some(shelf) = weak.upgrade() {
                    f(&shelf, index.max(0) as usize);
                }
            }
        };
        g.on_remove(with(|s, i| s.remove(i)));
        g.on_open(with(|s, i| s.open(i)));
        g.on_drag_out(with(|s, i| {
            // Start the drag outside Slint's event dispatch: the OLE drag loop
            // pumps messages, which would re-enter it.
            let weak = Rc::downgrade(s);
            slint::Timer::single_shot(std::time::Duration::ZERO, move || {
                if let Some(s) = weak.upgrade() {
                    s.drag_out(i);
                }
            });
        }));
        let w = weak.clone();
        g.on_clear(move || {
            if let Some(s) = w.upgrade() {
                s.paths.borrow_mut().clear();
                s.model.set_vec(Vec::new());
            }
        });

        if let Some(hwnd) = platform::hwnd_of(app.window()) {
            let target: IDropTarget = DropTarget {
                shelf: weak,
                hwnd,
                helper: RefCell::new(None),
                accepted: Cell::new(false),
            }
            .into();
            unsafe {
                if let Err(e) = RegisterDragDrop(hwnd, &target) {
                    eprintln!("iNotch: drop target unavailable: {e}");
                }
            }
        }
        shelf
    }

    fn set_hover(&self, hover: bool) {
        if let Some(ui) = self.ui.upgrade() {
            ui.global::<ShelfGlobal>().set_drop_hover(hover);
        }
    }

    fn add(&self, paths: Vec<PathBuf>) {
        for path in paths {
            if self.paths.borrow().len() >= MAX_ITEMS || self.paths.borrow().contains(&path) {
                continue;
            }
            self.model.push(item(&path));
            self.paths.borrow_mut().push(path);
        }
    }

    fn remove(&self, index: usize) {
        if index < self.paths.borrow().len() {
            self.paths.borrow_mut().remove(index);
            self.model.remove(index);
        }
    }

    fn open(&self, index: usize) {
        let Some(path) = self.paths.borrow().get(index).cloned() else {
            return;
        };
        unsafe {
            ShellExecuteW(
                None,
                &HSTRING::from("open"),
                &HSTRING::from(path.as_os_str()),
                None,
                None,
                SW_SHOWNORMAL,
            );
        }
    }

    fn drag_out(&self, index: usize) {
        let Some(path) = self.paths.borrow().get(index).cloned() else {
            return;
        };
        let Some(ui) = self.ui.upgrade() else { return };
        let hwnd = platform::hwnd_of(ui.window());
        let result = (|| unsafe {
            let item: IShellItem = SHCreateItemFromParsingName(&HSTRING::from(path.as_os_str()), None).ok()?;
            let data: IDataObject = item.BindToHandler(None, &BHID_DataObject).ok()?;
            let source: IDropSource = DropSource.into();
            self.dragging_out.set(true);
            let effect = SHDoDragDrop(
                hwnd,
                &data,
                &source,
                DROPEFFECT_COPY | DROPEFFECT_MOVE | DROPEFFECT_LINK,
            );
            self.dragging_out.set(false);
            effect.ok()
        })();
        // The press that started the drag never sees its release.
        platform::cancel_pointer(ui.window());

        // Dropped somewhere (or moved away): the Shelf lets go of it.
        let dropped = result.is_some_and(|effect| effect != DROPEFFECT_NONE);
        if dropped || !path.exists() {
            let index = self.paths.borrow().iter().position(|p| *p == path);
            if let Some(i) = index {
                self.paths.borrow_mut().remove(i);
                self.model.remove(i);
            }
        }
    }
}

fn item(path: &Path) -> ShelfItem {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string());
    let meta = std::fs::metadata(path).ok();
    let detail = match &meta {
        Some(m) if m.is_dir() => "Folder".to_string(),
        Some(m) => {
            let ext = path
                .extension()
                .map(|e| e.to_string_lossy().to_uppercase())
                .unwrap_or_default();
            let size = format_size(m.len());
            if ext.is_empty() {
                size
            } else {
                format!("{ext} · {size}")
            }
        }
        None => String::new(),
    };
    let icon = audio::program_icon(&path.to_string_lossy()).map(|icon| {
        Image::from_rgba8(SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(
            &icon.rgba, icon.size, icon.size,
        ))
    });
    ShelfItem {
        name: name.into(),
        detail: detail.into(),
        has_icon: icon.is_some(),
        icon: icon.unwrap_or_default(),
    }
}

pub fn format_size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["KB", "MB", "GB", "TB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64 / 1024.0;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if value < 10.0 {
        format!("{value:.1} {}", UNITS[unit])
    } else {
        format!("{value:.0} {}", UNITS[unit])
    }
}

/// File paths in a drag (CF_HDROP), if any.
fn paths_of(data: &IDataObject) -> Vec<PathBuf> {
    let format = FORMATETC {
        cfFormat: CF_HDROP.0,
        ptd: std::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0 as u32,
    };
    unsafe {
        let Ok(mut medium) = data.GetData(&format) else {
            return Vec::new();
        };
        let drop = HDROP(medium.u.hGlobal.0);
        let count = DragQueryFileW(drop, u32::MAX, None);
        let mut paths = Vec::with_capacity(count as usize);
        for i in 0..count {
            let len = DragQueryFileW(drop, i, None) as usize;
            let mut buf = vec![0u16; len + 1];
            let got = DragQueryFileW(drop, i, Some(&mut buf)) as usize;
            paths.push(PathBuf::from(String::from_utf16_lossy(&buf[..got])));
        }
        ReleaseStgMedium(&mut medium);
        paths
    }
}

// --- COM objects ------------------------------------------------------------

#[implement(IDropTarget)]
struct DropTarget {
    shelf: Weak<Shelf>,
    hwnd: HWND,
    /// Draws the shell's drag image over the notch. Created per drag: the
    /// helper keeps a shell worker thread busy while it exists.
    helper: RefCell<Option<IDropTargetHelper>>,
    accepted: Cell<bool>,
}

impl DropTarget {
    fn effect(&self) -> DROPEFFECT {
        if self.accepted.get() {
            DROPEFFECT_COPY
        } else {
            DROPEFFECT_NONE
        }
    }
}

impl IDropTarget_Impl for DropTarget_Impl {
    fn DragEnter(
        &self,
        data: Ref<IDataObject>,
        _keys: MODIFIERKEYS_FLAGS,
        pt: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> windows::core::Result<()> {
        let shelf = self.shelf.upgrade();
        let own = shelf.as_ref().is_some_and(|s| s.dragging_out.get());
        let has_files = data.as_ref().is_some_and(|d| !paths_of(d).is_empty());
        self.accepted.set(has_files && !own && shelf.is_some());
        unsafe {
            *effect = self.effect();
            let helper: Option<IDropTargetHelper> =
                CoCreateInstance(&CLSID_DragDropHelper, None, CLSCTX_INPROC_SERVER).ok();
            if let (Some(helper), Some(d)) = (&helper, data.as_ref()) {
                let _ = helper.DragEnter(self.hwnd, d, &POINT { x: pt.x, y: pt.y }, *effect);
            }
            *self.helper.borrow_mut() = helper;
        }
        if self.accepted.get() {
            if let Some(shelf) = shelf {
                shelf.notch.drag_entered();
                shelf.set_hover(true);
            }
        }
        Ok(())
    }

    fn DragOver(&self, _keys: MODIFIERKEYS_FLAGS, pt: &POINTL, effect: *mut DROPEFFECT) -> windows::core::Result<()> {
        unsafe {
            *effect = self.effect();
            if let Some(helper) = self.helper.borrow().as_ref() {
                let _ = helper.DragOver(&POINT { x: pt.x, y: pt.y }, *effect);
            }
        }
        Ok(())
    }

    fn DragLeave(&self) -> windows::core::Result<()> {
        if let Some(helper) = self.helper.borrow_mut().take() {
            unsafe {
                let _ = helper.DragLeave();
            }
        }
        if let Some(shelf) = self.shelf.upgrade() {
            shelf.set_hover(false);
            shelf.notch.drag_left();
        }
        Ok(())
    }

    fn Drop(
        &self,
        data: Ref<IDataObject>,
        _keys: MODIFIERKEYS_FLAGS,
        pt: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> windows::core::Result<()> {
        unsafe {
            *effect = self.effect();
            let helper = self.helper.borrow_mut().take();
            if let (Some(helper), Some(d)) = (helper, data.as_ref()) {
                let _ = helper.Drop(d, &POINT { x: pt.x, y: pt.y }, *effect);
            }
        }
        if let Some(shelf) = self.shelf.upgrade() {
            if self.accepted.get() {
                if let Some(d) = data.as_ref() {
                    shelf.add(paths_of(d));
                }
            }
            shelf.set_hover(false);
            shelf.notch.drag_left();
        }
        self.accepted.set(false);
        Ok(())
    }
}

#[implement(IDropSource)]
struct DropSource;

impl IDropSource_Impl for DropSource_Impl {
    fn QueryContinueDrag(&self, escape: BOOL, keys: MODIFIERKEYS_FLAGS) -> HRESULT {
        if escape.as_bool() {
            DRAGDROP_S_CANCEL
        } else if (keys & MK_LBUTTON).0 == 0 {
            DRAGDROP_S_DROP
        } else {
            HRESULT(0)
        }
    }

    fn GiveFeedback(&self, _effect: DROPEFFECT) -> HRESULT {
        DRAGDROP_S_USEDEFAULTCURSORS
    }
}
