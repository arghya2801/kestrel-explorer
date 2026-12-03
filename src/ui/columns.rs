//! View > Columns: the open folder's parents as columns left of the file list, macOS-style. Each
//! column lists one folder's subfolders with the next folder on the path selected; picking
//! another opens it. The file list is the last column. Single pane only. The columns are list
//! views styled like the file list: same theme, folder icons, row height and a header.
use std::path::PathBuf;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::Controls::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{HSTRING, PWSTR, Result, w};

use super::{Event, child, scale, spawn, with_app};

/// Control ids of the columns, left to right.
pub(super) const FIRST_ID: usize = 280;
/// At most this many parent folders are shown.
pub(super) const COUNT: usize = 3;

pub(super) struct Columns {
    pub(super) on: bool,
    lists: [HWND; COUNT],
    /// The folder each column lists and the subfolder selected in it, left to right.
    dirs: Vec<(PathBuf, String)>,
    /// Each column's width, fitted to its names when they arrive (unscaled 0 = not yet).
    widths: [i32; COUNT],
    /// The open folder the columns were built for.
    shown_for: Option<PathBuf>,
    /// Listings for an older `shown_for` are ignored.
    generation: u64,
    /// Set while the columns fill themselves, so their changes don't navigate.
    filling: bool,
    /// Each column's row for the next folder on the path, drawn tinted.
    path_rows: [Option<usize>; COUNT],
}

pub(super) unsafe fn create(parent: HWND, on: bool) -> Result<Columns> {
    let mut lists = [HWND::default(); COUNT];
    let style = WS_TABSTOP
        | WS_CLIPSIBLINGS
        | WINDOW_STYLE(
            LVS_REPORT | LVS_SINGLESEL | LVS_SHOWSELALWAYS | LVS_SHAREIMAGELISTS | LVS_NOSORTHEADER,
        );
    let folder_icon = crate::icons::system_image_list();
    for (i, list) in lists.iter_mut().enumerate() {
        unsafe {
            *list = child(parent, WC_LISTVIEWW, w!(""), style, WINDOW_EX_STYLE(0), FIRST_ID + i)?;
            let ex = LVS_EX_FULLROWSELECT | LVS_EX_DOUBLEBUFFER;
            SendMessageW(
                *list,
                LVM_SETEXTENDEDLISTVIEWSTYLE,
                Some(WPARAM(ex as usize)),
                Some(LPARAM(ex as isize)),
            );
            let col = LVCOLUMNW {
                mask: LVCF_TEXT | LVCF_WIDTH,
                cx: 100,
                pszText: PWSTR(w!("").as_ptr() as *mut _),
                ..Default::default()
            };
            SendMessageW(*list, LVM_INSERTCOLUMNW, Some(WPARAM(0)), Some(LPARAM(&col as *const _ as isize)));
            if let Some((images, _)) = folder_icon {
                SendMessageW(
                    *list,
                    LVM_SETIMAGELIST,
                    Some(WPARAM(LVSIL_SMALL as usize)),
                    Some(LPARAM(images.0)),
                );
            }
            // Same row height as the file list (Settings > row spacing).
            super::panes::apply_prefs(*list);
            let _ = ShowWindow(*list, SW_HIDE);
        }
    }
    Ok(Columns {
        on,
        lists,
        dirs: Vec::new(),
        widths: [0; COUNT],
        shown_for: None,
        generation: 0,
        filling: false,
        path_rows: [None; COUNT],
    })
}

pub(super) fn lists(c: &Columns) -> [HWND; COUNT] {
    c.lists
}

/// Places the columns from `x` in a space `width` wide, and returns the width they take: none
/// when the view is off, or `shown` is false (two panes).
pub(super) fn layout(hwnd: HWND, x: i32, top: i32, width: i32, height: i32, shown: bool) -> i32 {
    let Some((lists, widths, count)) = with_app(|a| {
        (a.columns.lists, a.columns.widths, if a.columns.on && shown { a.columns.dirs.len() } else { 0 })
    }) else {
        return 0;
    };
    // Together the columns take at most half the space, so the file list keeps the rest.
    let cap = (width / 2 / count.max(1) as i32).max(scale(hwnd, 80));
    let gap = scale(hwnd, 1);
    let mut at = x;
    for (i, &list) in lists.iter().enumerate() {
        unsafe {
            if i < count {
                let w = if widths[i] > 0 { widths[i] } else { scale(hwnd, 160) }.min(cap);
                let _ = MoveWindow(list, at, top, w, height, true);
                // The text column fills the list exactly: long names end in "…", no sideways scrolling.
                let mut client = windows::Win32::Foundation::RECT::default();
                let _ = GetClientRect(list, &mut client);
                SendMessageW(list, LVM_SETCOLUMNWIDTH, Some(WPARAM(0)), Some(LPARAM(client.right as isize)));
                let _ = ShowWindow(list, SW_SHOWNA);
                at += w + gap;
            } else {
                let _ = ShowWindow(list, SW_HIDE);
            }
        }
    }
    at - x
}

/// The open folder's parents, farthest first, each with the folder below it on the path. Stops
/// at a drive root, a share, This PC or a server's root.
pub(super) fn chain(dir: &std::path::Path) -> Vec<(PathBuf, String)> {
    let mut out = Vec::new();
    let mut below = dir.to_path_buf();
    while out.len() < COUNT {
        let Some(parent) = crate::network::up_from(&below).filter(|p| !crate::places::is_this_pc(p)) else {
            break;
        };
        let name = below.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        if name.is_empty() {
            break;
        }
        out.push((parent.clone(), name));
        below = parent;
    }
    out.reverse();
    out
}

/// A column's heading: the folder's name, or the whole root (`C:\`, `\\srv\share`).
fn heading(dir: &std::path::Path) -> String {
    dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| dir.display().to_string())
}

/// Shows `names` in `list` with `selected` picked, without navigating.
fn fill(list: HWND, header: &str, names: &[String], selected: &str) {
    let folder = with_app(|a| a.view.icons.folder).unwrap_or(0);
    with_app(|a| a.columns.filling = true);
    unsafe {
        SendMessageW(list, WM_SETREDRAW, Some(WPARAM(0)), None);
        SendMessageW(list, LVM_DELETEALLITEMS, None, None);
        let text = HSTRING::from(header);
        let col =
            LVCOLUMNW { mask: LVCF_TEXT, pszText: PWSTR(text.as_ptr() as *mut _), ..Default::default() };
        SendMessageW(list, LVM_SETCOLUMNW, Some(WPARAM(0)), Some(LPARAM(&col as *const _ as isize)));
        for (row, name) in names.iter().enumerate() {
            let text = HSTRING::from(name.as_str());
            let item = LVITEMW {
                mask: LVIF_TEXT | LVIF_IMAGE,
                iItem: row as i32,
                pszText: PWSTR(text.as_ptr() as *mut _),
                iImage: folder,
                ..Default::default()
            };
            SendMessageW(list, LVM_INSERTITEMW, None, Some(LPARAM(&item as *const _ as isize)));
        }
        // The path's folder is tinted (see `paint`), not selected: a click on any row, the
        // tinted one included, then selects it and opens it.
        let row = names.iter().position(|n| n.eq_ignore_ascii_case(selected));
        if let Some(row) = row {
            SendMessageW(list, LVM_ENSUREVISIBLE, Some(WPARAM(row)), Some(LPARAM(0)));
        }
        with_app(|a| {
            if let Some(i) = a.columns.lists.iter().position(|&l| l == list) {
                a.columns.path_rows[i] = row;
            }
        });
        SendMessageW(list, WM_SETREDRAW, Some(WPARAM(1)), None);
        let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(list), None, true);
    }
    with_app(|a| a.columns.filling = false);
}

/// Custom draw for a column: the path's folder gets the active pane's accent tint across the
/// whole row, plainly visible without competing with the file list's selection.
fn paint(column: usize, lp: LPARAM) -> LRESULT {
    use windows::Win32::Graphics::Gdi::{CreateSolidBrush, DeleteObject, FillRect, HGDIOBJ};
    let cd = unsafe { &mut *(lp.0 as *mut NMLVCUSTOMDRAW) };
    match cd.nmcd.dwDrawStage {
        CDDS_PREPAINT => LRESULT(CDRF_NOTIFYITEMDRAW as isize),
        CDDS_ITEMPREPAINT => {
            let Some((path_row, list, tint)) = with_app(|a| {
                let tint = crate::theme::mix(
                    a.palette.window,
                    a.palette.accent,
                    if a.palette.dark { 35 } else { 22 },
                );
                (a.columns.path_rows[column], a.columns.lists[column], tint)
            }) else {
                return LRESULT(CDRF_DODEFAULT as isize);
            };
            let selected = unsafe {
                SendMessageW(
                    list,
                    LVM_GETITEMSTATE,
                    Some(WPARAM(cd.nmcd.dwItemSpec)),
                    Some(LPARAM(LVIS_SELECTED.0 as isize)),
                )
            }
            .0 != 0;
            if path_row != Some(cd.nmcd.dwItemSpec) || selected {
                return LRESULT(CDRF_DODEFAULT as isize);
            }
            let mut row = windows::Win32::Foundation::RECT { left: LVIR_BOUNDS as i32, ..Default::default() };
            unsafe {
                SendMessageW(
                    list,
                    LVM_GETITEMRECT,
                    Some(WPARAM(cd.nmcd.dwItemSpec)),
                    Some(LPARAM(&mut row as *mut _ as isize)),
                );
                let brush = CreateSolidBrush(windows::Win32::Foundation::COLORREF(tint));
                FillRect(cd.nmcd.hdc, &row, brush);
                let _ = DeleteObject(HGDIOBJ(brush.0));
            }
            cd.clrTextBk = windows::Win32::Foundation::COLORREF(tint);
            LRESULT(CDRF_NEWFONT as isize)
        }
        _ => LRESULT(CDRF_DODEFAULT as isize),
    }
}

/// Width that shows the longest of `names` (and the heading) with its icon and a scroll bar.
fn fitted_width(list: HWND, header: &str, names: &[String]) -> i32 {
    let measure = |s: &str| {
        let text = HSTRING::from(s);
        unsafe { SendMessageW(list, LVM_GETSTRINGWIDTHW, None, Some(LPARAM(text.as_ptr() as isize))) }.0
            as i32
    };
    let longest = names.iter().map(|n| measure(n)).chain([measure(header)]).max().unwrap_or(0);
    let chrome = scale(list, 16 + 24) + unsafe { GetSystemMetrics(SM_CXVSCROLL) };
    (longest + chrome).clamp(scale(list, 120), scale(list, 280))
}

/// Rebuilds the columns when the open folder changed. Cheap otherwise: call after any navigation.
pub(super) fn update() {
    let Some((hwnd, on, dir, shown_for, single, show_hidden, events)) = with_app(|a| {
        (
            a.hwnd,
            a.columns.on,
            a.view.browser.dir().map(PathBuf::from),
            a.columns.shown_for.clone(),
            !a.split_view,
            a.view.browser.show_hidden,
            a.events.clone(),
        )
    }) else {
        return;
    };
    if !on || !single || dir == shown_for {
        return;
    }
    let dirs = dir.as_deref().map(chain).unwrap_or_default();
    let Some((generation, lists, old)) = with_app(|a| {
        let c = &mut a.columns;
        c.generation += 1;
        let old = std::mem::replace(&mut c.dirs, dirs.clone());
        c.shown_for = dir.clone();
        (c.generation, c.lists, old)
    }) else {
        return;
    };
    for (column, (folder, selected)) in dirs.iter().cloned().enumerate() {
        // A column still on the same folder only moves its selection; a new folder starts with
        // just the path's folder until its listing arrives.
        if old.get(column).is_none_or(|(f, _)| f != &folder) {
            fill(lists[column], &heading(&folder), std::slice::from_ref(&selected), &selected);
        }
        let events = events.clone();
        spawn("columns", move || {
            let names = crate::crash::guard(|| subfolders(&folder, show_hidden)).unwrap_or_default();
            events.send(Event::ColumnListed { generation, column, names });
        });
    }
    if old.len() != dirs.len() {
        super::layout(hwnd);
    }
}

/// `dir`'s subfolders in name order, as the sidebar and the list sort them.
fn subfolders(dir: &std::path::Path, show_hidden: bool) -> Vec<String> {
    let Ok(s) = crate::network::list_location(dir, &|| false) else { return Vec::new() };
    let by_name = crate::sort::Sort { key: crate::sort::SortKey::Name, descending: false };
    crate::sort::sorted_order(&s, by_name, show_hidden, &Default::default())
        .into_iter()
        .map(|i| i as usize)
        .filter(|&i| s.is_dir(i))
        .map(|i| s.name_string(i))
        .collect()
}

/// A column's listing arrived: show it with the path's folder selected, and fit its width.
pub(super) fn on_listed(generation: u64, column: usize, names: Vec<String>) {
    let Some((hwnd, list, folder, selected)) = with_app(|a| {
        let c = &a.columns;
        let (folder, selected) = c.dirs.get(column)?.clone();
        (c.generation == generation).then_some((a.hwnd, c.lists[column], folder, selected))
    })
    .flatten() else {
        return;
    };
    let header = heading(&folder);
    fill(list, &header, &names, &selected);
    let width = fitted_width(list, &header, &names);
    if with_app(|a| std::mem::replace(&mut a.columns.widths[column], width)) != Some(width) {
        super::layout(hwnd);
    }
}

/// A column's selection changed (click or arrow keys): opens that folder. `None` if the
/// notification isn't from a column.
pub(super) fn on_notify(hdr: &NMHDR, lp: LPARAM) -> Option<LRESULT> {
    let column = hdr.idFrom.checked_sub(FIRST_ID).filter(|&c| c < COUNT)?;
    if hdr.code == NM_CUSTOMDRAW {
        return Some(paint(column, lp));
    }
    if hdr.code != LVN_ITEMCHANGED || with_app(|a| a.columns.filling) != Some(false) {
        return Some(LRESULT(0));
    }
    let nm = unsafe { &*(lp.0 as *const NMLISTVIEW) };
    let now_selected = nm.uNewState & LVIS_SELECTED.0 != 0 && nm.uOldState & LVIS_SELECTED.0 == 0;
    let Ok(row) = usize::try_from(nm.iItem) else { return Some(LRESULT(0)) };
    if !now_selected {
        return Some(LRESULT(0));
    }
    let Some((list, folder)) =
        with_app(|a| Some((a.columns.lists[column], a.columns.dirs.get(column)?.0.clone()))).flatten()
    else {
        return Some(LRESULT(0));
    };
    let mut buf = [0u16; 520];
    let item =
        LVITEMW { pszText: PWSTR(buf.as_mut_ptr()), cchTextMax: buf.len() as i32, ..Default::default() };
    let len = unsafe {
        SendMessageW(list, LVM_GETITEMTEXTW, Some(WPARAM(row)), Some(LPARAM(&item as *const _ as isize)))
    }
    .0;
    let name = String::from_utf16_lossy(&buf[..len.max(0) as usize]);
    if !name.is_empty() {
        super::go(folder.join(name));
    }
    Some(LRESULT(0))
}

/// View > Columns.
pub(super) fn toggle() {
    let Some(hwnd) = with_app(|a| {
        a.columns.on = !a.columns.on;
        a.columns.shown_for = None;
        a.columns.dirs.clear();
        a.columns.widths = [0; COUNT];
        a.hwnd
    }) else {
        return;
    };
    update();
    super::layout(hwnd);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parents_come_farthest_first_and_stop_at_the_top() {
        let names = |d: &str| -> Vec<(String, String)> {
            chain(std::path::Path::new(d)).into_iter().map(|(p, n)| (p.display().to_string(), n)).collect()
        };
        let pair = |p: &str, n: &str| (p.to_string(), n.to_string());
        // Three parents at most, the farthest first.
        assert_eq!(names(r"C:\a\b\c\d"), [pair(r"C:\a", "b"), pair(r"C:\a\b", "c"), pair(r"C:\a\b\c", "d")]);
        assert_eq!(names(r"C:\a"), [pair(r"C:\", "a")]);
        assert!(names(r"C:\").is_empty(), "a drive's parent is This PC: no column");
        assert_eq!(names(r"\\srv\share\x"), [pair(r"\\srv\share\", "x")], "a share's root is the top");
        assert_eq!(heading(std::path::Path::new(r"C:\")), r"C:\");
        assert_eq!(heading(std::path::Path::new(r"C:\a\b")), "b");
    }
}
