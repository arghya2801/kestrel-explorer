//! Each folder view owns its control, navigation, workers, and drag target.
use super::{Event, child, drag, with_app};
use crate::{
    browser::Browser,
    events::Events,
    icons::{self, Icons},
    settings::Settings,
    sort::SortKey,
    watch::Watcher,
};
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::{Arc, mpsc};
use std::thread::JoinHandle;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::System::Ole::{IDropTarget, RegisterDragDrop, RevokeDragDrop};
use windows::Win32::System::SystemServices::{SS_NOPREFIX, SS_PATHELLIPSIS};
use windows::Win32::UI::Controls::*;
use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PWSTR, Result, w};

pub(super) struct FolderView {
    pub id: u64,
    pub list: HWND,
    pub label: HWND,
    pub browser: Browser,
    pub fallback_attempted: bool,
    pub restoring_selection: bool,
    pub lister: Option<JoinHandle<()>>,
    pub queued_list: Option<crate::browser::ListJob>,
    pub lister_cancel: Arc<std::sync::atomic::AtomicBool>,
    pub icons: Icons,
    pub grid: super::grid::Grid,
    pub watcher: Option<(u64, Watcher)>,
    pub device_note: Option<(isize, isize)>,
    pub edit_pending: Option<String>,
    pub renaming: Option<PathBuf>,
    pub resync_after_rename: bool,
    pub drop_row: Option<usize>,
    pub drop_target: Option<IDropTarget>,
    pub drop_registered: bool,
    /// Calculated folder sizes by name, for the folder in `browser`; cleared on navigation.
    pub sizes: std::collections::HashMap<Vec<u16>, u64>,
    /// Folders whose total is a lower bound, or unknown when missing from `sizes`.
    pub sizes_unsure: std::collections::HashSet<Vec<u16>>,
    pub sizes_cancel: Arc<std::sync::atomic::AtomicBool>,
    /// Which Calculate folder sizes run `sizes` comes from; results of earlier runs are dropped.
    pub sizes_run: u64,
    pub groups: windows::core::ComObject<super::groups::Groups>,
    /// The Name column's width before splitting narrowed it, restored when unsplit.
    pub name_before_split: Option<i32>,
}

impl Drop for FolderView {
    fn drop(&mut self) {
        self.lister_cancel.store(true, Ordering::SeqCst);
        self.sizes_cancel.store(true, Ordering::SeqCst);
        unsafe {
            if self.drop_registered {
                let _ = RevokeDragDrop(self.list);
            }
            if let Some((note, _)) = self.device_note.take() {
                let _ = UnregisterDeviceNotification(HDEVNOTIFY(note as _));
            }
            let _ = DestroyWindow(self.list);
            let _ = DestroyWindow(self.label);
        }
    }
}

pub(super) struct Workspace {
    pub view: FolderView,
    pub other: Option<FolderView>,
    pub split: bool,
    pub right_active: bool,
    pub ratio: i32,
}

pub(super) unsafe fn create(
    parent: HWND,
    settings: &Settings,
    id: u64,
    events: Arc<Events<Event>>,
    font: HFONT,
) -> Result<FolderView> {
    unsafe {
        let list = child(
            parent,
            WC_LISTVIEWW,
            w!(""),
            // Clipped to its siblings: the collapsed tab column widens over it on hover.
            WS_TABSTOP
                | WS_CLIPSIBLINGS
                | WINDOW_STYLE(
                    LVS_REPORT | LVS_OWNERDATA | LVS_SHOWSELALWAYS | LVS_SHAREIMAGELISTS | LVS_EDITLABELS,
                ),
            WINDOW_EX_STYLE(0),
            0,
        )?;
        super::startup_mark("list native");
        let ex = LVS_EX_FULLROWSELECT | LVS_EX_DOUBLEBUFFER;
        SendMessageW(
            list,
            LVM_SETEXTENDEDLISTVIEWSTYLE,
            Some(WPARAM(ex as usize)),
            Some(LPARAM(ex as isize)),
        );
        for (i, (title, width, key)) in super::COLUMNS.iter().enumerate() {
            let col = LVCOLUMNW {
                mask: LVCF_TEXT | LVCF_WIDTH | LVCF_FMT,
                fmt: if *key == SortKey::Size { LVCFMT_RIGHT } else { LVCFMT_LEFT },
                cx: settings.columns.get(i).copied().unwrap_or_else(|| {
                    if i < super::SHOWN_COLUMNS { super::scale(parent, *width) } else { 0 }
                }),
                pszText: PWSTR(title.0 as *mut _),
                ..Default::default()
            };
            SendMessageW(list, LVM_INSERTCOLUMNW, Some(WPARAM(i)), Some(LPARAM(&col as *const _ as isize)));
        }
        let label = match child(
            parent,
            w!("STATIC"),
            w!(""),
            WINDOW_STYLE(SS_PATHELLIPSIS.0 | SS_NOPREFIX.0),
            WINDOW_EX_STYLE(0),
            0,
        ) {
            Ok(label) => label,
            Err(e) => {
                let _ = DestroyWindow(list);
                return Err(e);
            }
        };
        super::set_font(&[list, label], font);
        super::dark::style_new_list(list);
        apply_prefs(list);
        super::startup_mark("list columns");
        // The first window's lists get their names in late_init, after first paint.
        if with_app(|_| ()).is_some() {
            super::set_accessible_name(list, w!("Files"));
        }
        let mut grid = super::grid::Grid::new(settings.grid, settings.thumb_size, id, events.clone());
        if grid.enabled {
            grid.ensure(windows::Win32::UI::HiDpi::GetDpiForWindow(list));
            SendMessageW(
                list,
                LVM_SETIMAGELIST,
                Some(WPARAM(LVSIL_NORMAL as usize)),
                Some(LPARAM(grid.images.0)),
            );
            let style = GetWindowLongPtrW(list, GWL_STYLE) as u32;
            SetWindowLongPtrW(list, GWL_STYLE, ((style & !LVS_TYPEMASK) | LVS_ICON) as isize);
        }
        let (tx, rx) = mpsc::channel();
        let mut icons = Icons::new(tx, 0);
        if let Err(e) = icons::spawn_worker(rx, icons.latest.clone(), icons.needed.clone(), move |done| {
            events.send(Event::Icon { view: id, done })
        }) {
            crate::crash::log(&format!("icons disabled: {e}"));
        }
        if with_app(|a| !a.nodes.is_empty()) == Some(true) {
            let (image, folder) = icons::system_image_list().unwrap_or_default();
            icons.folder = folder;
            SendMessageW(list, LVM_SETIMAGELIST, Some(WPARAM(LVSIL_SMALL as usize)), Some(LPARAM(image.0)));
        }
        super::startup_mark("before drop target");
        let target =
            (with_app(|a| !a.nodes.is_empty()) == Some(true)).then(|| drag::DropTarget::create(list));
        let drop_registered = if let Some(target) = &target {
            match RegisterDragDrop(list, target) {
                Ok(()) => true,
                Err(e) => {
                    crate::crash::log(&format!("drag and drop disabled: {e}"));
                    false
                }
            }
        } else {
            false
        };
        super::startup_mark("after drop target");
        SendMessageW(list, LVM_SETCALLBACKMASK, Some(WPARAM(LVIS_DROPHILITED.0 as usize)), None);
        let mut browser = Browser::with_generation_base(crate::tabs::generation_base(id));
        (browser.sort, browser.show_hidden) = (settings.sort, settings.show_hidden);
        if let Some(sorts) = with_app(|a| a.sorts.clone()) {
            browser.sorts = sorts;
        }
        Ok(FolderView {
            id,
            list,
            label,
            browser,
            fallback_attempted: false,
            restoring_selection: false,
            lister: None,
            queued_list: None,
            lister_cancel: Arc::default(),
            icons,
            grid,
            watcher: None,
            device_note: None,
            edit_pending: None,
            renaming: None,
            resync_after_rename: false,
            drop_row: None,
            drop_target: target,
            drop_registered,
            sizes: Default::default(),
            sizes_unsure: Default::default(),
            sizes_cancel: Default::default(),
            sizes_run: 0,
            groups: super::groups::attach(list),
            name_before_split: None,
        })
    }
}

pub(super) fn toggle() {
    let Some((hwnd, exists, settings, id, events, font, dir)) = with_app(|a| {
        let id = a.next_tab_id;
        if a.other.is_none() {
            a.next_tab_id += 1;
        }
        (
            a.hwnd,
            a.other.is_some(),
            Settings {
                grid: a.view.grid.enabled,
                thumb_size: a.view.grid.size,
                sort: a.view.browser.sort,
                show_hidden: a.view.browser.show_hidden,
                ..Default::default()
            },
            id,
            a.events.clone(),
            a.font,
            a.view.browser.requested_location().map(|l| l.dir),
        )
    }) else {
        return;
    };
    let mut job = None;
    if !exists {
        let mut other = match unsafe { create(hwnd, &settings, id, events, font) } {
            Ok(other) => other,
            Err(e) => return super::set_status(&format!("Couldn't split the folder view: {e}")),
        };
        if let Some(dir) = dir {
            job = Some(other.browser.go(dir));
        }
        with_app(|a| a.other = Some(other));
    }
    with_app(|a| a.split_view = !a.split_view);
    let hidden = with_app(|a| (!a.split_view).then(|| a.other.as_ref().map(|v| v.id)).flatten()).flatten();
    if let Some(id) = hidden {
        super::stop_watching_view(id);
    }
    super::layout(hwnd);
    fit_split_columns();
    if let Some(job) = job {
        super::spawn_list(job);
    }
    if let Some(id) = with_app(|a| a.split_view.then(|| a.other.as_ref().map(|v| v.id)).flatten()).flatten() {
        super::watch_view(id);
    }
    super::update_chrome();
}

/// Single-click opening and row spacing from Settings, for file list `list`.
pub(super) fn apply_prefs(list: HWND) {
    let prefs = crate::prefs::get();
    let click = LVS_EX_ONECLICKACTIVATE | LVS_EX_UNDERLINEHOT | LVS_EX_TRACKSELECT;
    unsafe {
        let on = if prefs.single_click { click } else { 0 };
        SendMessageW(
            list,
            LVM_SETEXTENDEDLISTVIEWSTYLE,
            Some(WPARAM(click as usize)),
            Some(LPARAM(on as isize)),
        );
        // Rows are as tall as the tallest image list: a 1-pixel-wide state list sets the spacing.
        let height = crate::prefs::ROW_SPACING[prefs.row_spacing.min(crate::prefs::ROW_SPACING.len() - 1)].1;
        let spacer = if height > 0 { row_spacer(super::scale(list, height)) } else { HIMAGELIST::default() };
        SendMessageW(list, LVM_SETIMAGELIST, Some(WPARAM(LVSIL_STATE as usize)), Some(LPARAM(spacer.0)));
    }
}

thread_local! {
    /// Blank image lists by height, shared by the lists that use them.
    /// ponytail: kept for the thread's life; a few tiny lists at most.
    static SPACERS: std::cell::RefCell<Vec<(i32, isize)>> = const { std::cell::RefCell::new(Vec::new()) };
}

fn row_spacer(height: i32) -> HIMAGELIST {
    SPACERS.with(|s| {
        let mut s = s.borrow_mut();
        if let Some(&(_, list)) = s.iter().find(|(h, _)| *h == height) {
            return HIMAGELIST(list);
        }
        let list = unsafe { ImageList_Create(1, height, ILC_COLOR32, 1, 1) };
        s.push((height, list.0));
        list
    })
}

/// Splitting narrows the panes, so their Name columns shrink until Type and Size fit again;
/// unsplitting gives the active pane its Name width back. Widths set while split are kept.
fn fit_split_columns() {
    let Some((split, views)) = with_app(|a| {
        let views =
            std::iter::once(&a.view).chain(a.other.iter()).map(|v| (v.id, v.list)).collect::<Vec<_>>();
        (a.split_view, views)
    }) else {
        return;
    };
    let width =
        |list: HWND| unsafe { SendMessageW(list, LVM_GETCOLUMNWIDTH, Some(WPARAM(0)), None) }.0 as i32;
    let set = |list: HWND, cx: i32| unsafe {
        SendMessageW(list, LVM_SETCOLUMNWIDTH, Some(WPARAM(0)), Some(LPARAM(cx as isize)));
    };
    for (id, list) in views {
        let details = unsafe { SendMessageW(list, LVM_GETVIEW, None, None) }.0 as u32 == LV_VIEW_DETAILS;
        if !split {
            if let Some(cx) = with_app(|a| a.view_mut(id).and_then(|v| v.name_before_split.take())).flatten()
            {
                set(list, cx);
            }
            continue;
        }
        if !details {
            continue;
        }
        let mut client = windows::Win32::Foundation::RECT::default();
        unsafe {
            let _ = GetClientRect(list, &mut client);
        }
        let header = HWND(unsafe { SendMessageW(list, LVM_GETHEADER, None, None) }.0 as _);
        let count = unsafe { SendMessageW(header, HDM_GETITEMCOUNT, None, None) }.0.max(0) as usize;
        let total: i32 = (0..count)
            .map(|i| unsafe { SendMessageW(list, LVM_GETCOLUMNWIDTH, Some(WPARAM(i)), None) }.0 as i32)
            .sum();
        let name = width(list);
        let fitted = (client.right - (total - name) - super::scale(list, 4)).max(super::scale(list, 140));
        if total > client.right && fitted < name {
            set(list, fitted);
            with_app(|a| {
                if let Some(v) = a.view_mut(id)
                    && v.name_before_split.is_none()
                {
                    v.name_before_split = Some(name);
                }
            });
        }
    }
}

pub(super) fn activate(list: HWND) {
    let Some((hwnd, changed)) = with_app(|a| {
        if !a.split_view || a.other.as_ref().is_none_or(|v| v.list != list) {
            return (a.hwnd, false);
        }
        std::mem::swap(&mut a.view, a.other.as_mut().unwrap());
        a.right_active = !a.right_active;
        (a.hwnd, true)
    }) else {
        return;
    };
    if changed {
        super::preview::invalidate();
        super::layout(hwnd);
        super::update_chrome();
        super::update_sort_arrows();
    }
}

/// Sync pane navigation: the active pane went `from` → `to`; into a subfolder or up one
/// level, the other pane does the same. Other jumps leave it alone.
pub(super) fn follow(from: Option<PathBuf>, to: &std::path::Path) {
    let Some(job) = with_app(|a| {
        let other = a.other.as_mut().filter(|_| a.split_view && a.sync_panes)?;
        let (from, here) = (from?, other.browser.dir()?.to_path_buf());
        let target = if to.parent() == Some(from.as_path()) {
            here.join(to.file_name()?)
        } else if from.parent() == Some(to) {
            here.parent()?.to_path_buf()
        } else {
            return None;
        };
        Some(other.browser.go(target))
    })
    .flatten() else {
        return;
    };
    super::spawn_list(job);
}

/// View > Compare panes: selects, in each pane, the files the other pane lacks or has
/// with a different size or modified time.
pub(super) fn compare() {
    let Some(picks) = with_app(|a| {
        let other = a.other.as_ref().filter(|_| a.split_view)?;
        let rows = |v: &FolderView, w: &FolderView| -> Option<(HWND, Vec<usize>)> {
            let (mine, theirs) = (v.browser.snapshot()?, w.browser.snapshot()?);
            let diff: std::collections::HashSet<u32> =
                crate::listing::differing(mine, theirs).into_iter().collect();
            Some((
                v.list,
                v.browser
                    .order
                    .iter()
                    .enumerate()
                    .filter(|(_, e)| diff.contains(e))
                    .map(|(r, _)| r)
                    .collect(),
            ))
        };
        Some([rows(&a.view, other)?, rows(other, &a.view)?])
    })
    .flatten() else {
        return;
    };
    let select = |list: HWND, row: usize, on: bool| {
        let state = if on { LVIS_SELECTED } else { LIST_VIEW_ITEM_STATE_FLAGS(0) };
        let item = LVITEMW { state, stateMask: LVIS_SELECTED, ..Default::default() };
        unsafe {
            SendMessageW(list, LVM_SETITEMSTATE, Some(WPARAM(row)), Some(LPARAM(&item as *const _ as isize)))
        };
    };
    // One refresh of the toolbar and status at the end, not one per selected row.
    let guard = |on: bool| {
        with_app(|a| {
            a.view.restoring_selection = on;
            if let Some(o) = a.other.as_mut() {
                o.restoring_selection = on;
            }
        })
    };
    guard(true);
    for (list, rows) in &picks {
        let count = unsafe { SendMessageW(*list, LVM_GETITEMCOUNT, None, None) }.0 as usize;
        select(*list, usize::MAX, false);
        if !rows.is_empty() && rows.len() == count {
            select(*list, usize::MAX, true);
        } else {
            for &row in rows {
                select(*list, row, true);
            }
        }
    }
    guard(false);
    super::update_chrome();
    super::set_status(&format!(
        "Compare: {} files differ here, {} in the other pane",
        picks[0].1.len(),
        picks[1].1.len()
    ));
}

/// Shows `dir` in the other pane, splitting the view first if needed.
pub(super) fn open_in_other(dir: PathBuf) {
    if crate::places::is_shell_device(&dir) {
        super::go(dir);
        return;
    }
    if with_app(|a| a.split_view) != Some(true) {
        toggle();
    }
    if let Some(job) = with_app(|a| a.other.as_mut().map(|v| v.browser.go(dir))).flatten() {
        super::spawn_list(job);
    }
}

/// View > Show this folder in the other pane.
pub(super) fn mirror() {
    if let Some(dir) = with_app(|a| a.view.browser.requested_location().map(|l| l.dir)).flatten() {
        open_in_other(dir);
    }
}

/// View > Swap panes: each pane takes the other's place, keeping its folder and history.
pub(super) fn swap() {
    let Some((hwnd, true)) = with_app(|a| (a.hwnd, a.split_view && a.other.is_some())) else { return };
    with_app(|a| a.right_active = !a.right_active);
    super::layout(hwnd);
    update_labels();
}

/// The folder shown in the other pane, when both panes are shown.
pub(super) fn other_dir() -> Option<PathBuf> {
    with_app(|a| {
        let other = a.other.as_ref().filter(|_| a.split_view)?;
        other.browser.dir().filter(|d| !crate::places::is_this_pc(d)).map(PathBuf::from)
    })
    .flatten()
}

/// Whether `label` is the active pane's path label; `None` if it isn't a pane label.
pub(super) fn label_is_active(label: HWND) -> Option<bool> {
    with_app(|a| {
        if a.view.label == label {
            Some(true)
        } else {
            a.other.as_ref().filter(|v| v.label == label).map(|_| false)
        }
    })
    .flatten()
}

pub(super) fn focus_other() {
    if let Some(list) =
        with_app(|a| a.split_view.then(|| a.other.as_ref().map(|v| v.list)).flatten()).flatten()
    {
        activate(list);
        unsafe {
            let _ = SetFocus(Some(list));
        }
    }
}

pub(super) fn update_labels() {
    let Some(labels) = with_app(|a| {
        std::iter::once(&a.view)
            .chain(a.other.iter())
            .map(|v| {
                let path =
                    v.browser.requested_location().map(|l| l.dir.display().to_string()).unwrap_or_default();
                // The accent tint marks the active pane; high contrast has no tint, so say it.
                let active = v.id == a.view.id && crate::theme::high_contrast();
                (v.label, format!("{}{}", if active { "Active: " } else { "" }, path))
            })
            .collect::<Vec<_>>()
    }) else {
        return;
    };
    for (label, text) in labels {
        unsafe {
            let _ = SetWindowTextW(label, &windows::core::HSTRING::from(text));
        }
    }
}
pub(super) fn layout_labels(hwnd: HWND) {
    let Some((split, views)) = with_app(|a| {
        (
            a.split_view,
            std::iter::once(&a.view).chain(a.other.iter()).map(|v| (v.list, v.label)).collect::<Vec<_>>(),
        )
    }) else {
        return;
    };
    for (list, label) in views {
        unsafe {
            let _ = ShowWindow(label, if split { SW_SHOWNA } else { SW_HIDE });
            if split {
                let mut rect = windows::Win32::Foundation::RECT::default();
                let _ = GetWindowRect(list, &mut rect);
                let mut point = windows::Win32::Foundation::POINT { x: rect.left, y: rect.top };
                let _ = windows::Win32::Graphics::Gdi::ScreenToClient(hwnd, &mut point);
                let height = super::scale(hwnd, 24);
                let _ = MoveWindow(label, point.x, point.y, rect.right - rect.left, height, true);
                let _ = MoveWindow(
                    list,
                    point.x,
                    point.y + height,
                    rect.right - rect.left,
                    (rect.bottom - rect.top - height).max(0),
                    true,
                );
            }
        }
    }
    update_labels();
}

pub(super) fn enable_drop() {
    let views = with_app(|a| {
        a.views()
            .filter(|v| !v.drop_registered)
            .map(|v| (v.id, v.list, v.drop_target.clone()))
            .collect::<Vec<_>>()
    })
    .unwrap_or_default();
    for (id, list, target) in views {
        let target = target.unwrap_or_else(|| drag::DropTarget::create(list));
        let registered = match unsafe { RegisterDragDrop(list, &target) } {
            Ok(()) => true,
            Err(e) => {
                crate::crash::log(&format!("drag and drop disabled: {e}"));
                false
            }
        };
        super::with_view(id, |v| {
            v.drop_registered = registered;
            v.drop_target = Some(target);
        });
    }
}
