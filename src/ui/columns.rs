//! View > Columns: the open folder's parents as columns left of the file list, macOS-style. Each
//! column lists one folder's subfolders with the next folder on the path selected; picking
//! another opens it. The file list is the last column. Single pane only.
use std::path::PathBuf;

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{HSTRING, Result, w};

use super::{Event, child, scale, spawn, with_app};

/// Control ids of the columns, left to right.
pub(super) const FIRST_ID: usize = 280;
/// At most this many parent folders are shown.
pub(super) const COUNT: usize = 3;

pub(super) struct Columns {
    pub(super) on: bool,
    lists: [HWND; COUNT],
    /// The folder each column lists and the subfolder selected in it, left to right; `count` used.
    dirs: Vec<(PathBuf, String)>,
    /// The open folder the columns were built for.
    shown_for: Option<PathBuf>,
    /// Listings for an older `shown_for` are ignored.
    generation: u64,
}

pub(super) unsafe fn create(parent: HWND, on: bool) -> Result<Columns> {
    let mut lists = [HWND::default(); COUNT];
    let style = WS_TABSTOP | WS_VSCROLL | WINDOW_STYLE((LBS_NOTIFY | LBS_NOINTEGRALHEIGHT) as u32);
    for (i, list) in lists.iter_mut().enumerate() {
        *list = unsafe { child(parent, w!("LISTBOX"), w!(""), style, WINDOW_EX_STYLE(0), FIRST_ID + i)? };
        unsafe {
            let _ = ShowWindow(*list, SW_HIDE);
        }
    }
    Ok(Columns { on, lists, dirs: Vec::new(), shown_for: None, generation: 0 })
}

pub(super) fn lists(c: &Columns) -> [HWND; COUNT] {
    c.lists
}

/// Places the columns from `x` in a space `width` wide, and returns the width they take: none
/// when the view is off, or `shown` is false (two panes).
pub(super) fn layout(hwnd: HWND, x: i32, top: i32, width: i32, height: i32, shown: bool) -> i32 {
    let Some((lists, count)) =
        with_app(|a| (a.columns.lists, if a.columns.on && shown { a.columns.dirs.len() } else { 0 }))
    else {
        return 0;
    };
    // Each column at most a fifth of the space, so the file list keeps most of it.
    let column = scale(hwnd, 200).min(width / 5);
    let gap = scale(hwnd, 1);
    for (i, &list) in lists.iter().enumerate() {
        unsafe {
            if i < count {
                let _ = MoveWindow(list, x + i as i32 * (column + gap), top, column, height, true);
                let _ = ShowWindow(list, SW_SHOWNA);
            } else {
                let _ = ShowWindow(list, SW_HIDE);
            }
        }
    }
    if count == 0 { 0 } else { count as i32 * (column + gap) }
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
    let Some((generation, lists, count_changed)) = with_app(|a| {
        let c = &mut a.columns;
        c.generation += 1;
        let changed = c.dirs.len() != dirs.len();
        c.dirs = dirs.clone();
        c.shown_for = dir.clone();
        (c.generation, c.lists, changed)
    }) else {
        return;
    };
    for (column, (folder, selected)) in dirs.into_iter().enumerate() {
        // Keep what's there until the new listing arrives, unless the column now shows another folder.
        unsafe {
            SendMessageW(lists[column], LB_RESETCONTENT, None, None);
            let text = HSTRING::from(selected.as_str());
            SendMessageW(lists[column], LB_ADDSTRING, None, Some(LPARAM(text.as_ptr() as isize)));
            SendMessageW(lists[column], LB_SETCURSEL, Some(WPARAM(0)), None);
        }
        let events = events.clone();
        spawn("columns", move || {
            let names = crate::crash::guard(|| subfolders(&folder, show_hidden)).unwrap_or_default();
            events.send(Event::ColumnListed { generation, column, names });
        });
    }
    if count_changed {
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

/// A column's listing arrived: show it with the path's folder selected.
pub(super) fn on_listed(generation: u64, column: usize, names: Vec<String>) {
    let Some((list, selected)) = with_app(|a| {
        let c = &a.columns;
        (c.generation == generation).then(|| Some((c.lists[column], c.dirs.get(column)?.1.clone()))).flatten()
    })
    .flatten() else {
        return;
    };
    unsafe {
        SendMessageW(list, WM_SETREDRAW, Some(WPARAM(0)), None);
        SendMessageW(list, LB_RESETCONTENT, None, None);
        for name in &names {
            let text = HSTRING::from(name.as_str());
            SendMessageW(list, LB_ADDSTRING, None, Some(LPARAM(text.as_ptr() as isize)));
        }
        if let Some(row) = names.iter().position(|n| n.eq_ignore_ascii_case(&selected)) {
            SendMessageW(list, LB_SETCURSEL, Some(WPARAM(row)), None);
            // Some room above the selected row, as the list scrolls to it.
            SendMessageW(list, LB_SETTOPINDEX, Some(WPARAM(row.saturating_sub(3))), None);
        }
        SendMessageW(list, WM_SETREDRAW, Some(WPARAM(1)), None);
        let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(list), None, true);
    }
}

/// A column's selection changed (click or arrow keys): opens that folder. Returns false if
/// the message isn't from a column.
pub(super) fn on_command(id: usize, code: u32) -> bool {
    if !(FIRST_ID..FIRST_ID + COUNT).contains(&id) {
        return false;
    }
    if code != LBN_SELCHANGE {
        return true;
    }
    let column = id - FIRST_ID;
    let Some((list, folder)) =
        with_app(|a| Some((a.columns.lists[column], a.columns.dirs.get(column)?.0.clone()))).flatten()
    else {
        return true;
    };
    let row = unsafe { SendMessageW(list, LB_GETCURSEL, None, None) }.0;
    let Ok(row) = usize::try_from(row) else { return true };
    let len = unsafe { SendMessageW(list, LB_GETTEXTLEN, Some(WPARAM(row)), None) }.0.max(0) as usize;
    let mut buf = vec![0u16; len + 1];
    unsafe { SendMessageW(list, LB_GETTEXT, Some(WPARAM(row)), Some(LPARAM(buf.as_mut_ptr() as isize))) };
    let name = String::from_utf16_lossy(&buf[..len]);
    super::go(folder.join(name));
    true
}

/// View > Columns.
pub(super) fn toggle() {
    let Some(hwnd) = with_app(|a| {
        a.columns.on = !a.columns.on;
        a.columns.shown_for = None;
        a.columns.dirs.clear();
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
    }
}
