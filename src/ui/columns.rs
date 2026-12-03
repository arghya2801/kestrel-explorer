//! View > Columns: the open folder's parents as columns left of the file list, macOS-style. Each
//! column lists one folder's subfolders with the next folder on the path tinted; picking any
//! opens it. Every parent up to the drive or share gets a column, in a strip that scrolls
//! sideways and starts at its right end, by the file list (the last column). Single pane only.
//! The columns are list views styled like the file list: theme, folder icons, row height, header.
use std::path::PathBuf;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::HDC;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::*;
use windows::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{HSTRING, PWSTR, Result, w};

use super::{Event, child, scale, spawn, with_app};

/// Control ids of the columns inside the strip, left to right.
const FIRST_ID: usize = 100;
/// Deeper paths than this show their nearest parents only.
const MOST: usize = 64;

pub(super) struct Columns {
    pub(super) on: bool,
    /// The scrolling strip that holds the columns.
    strip: HWND,
    /// One list per column, made as deeper paths need them; extra ones are hidden.
    lists: Vec<HWND>,
    /// Per shown column, left to right: the folder it lists and the subfolder on the path.
    dirs: Vec<(PathBuf, String)>,
    /// Per list: its names (to re-show without listing again), width and tinted row.
    names: Vec<Vec<String>>,
    widths: Vec<i32>,
    path_rows: Vec<Option<usize>>,
    /// How far the strip is scrolled from its left end, in pixels.
    scroll: i32,
    /// The open folder the columns were built for.
    shown_for: Option<PathBuf>,
    /// Listings for an older `shown_for` are ignored.
    generation: u64,
    /// Set while the columns fill themselves, so their changes don't navigate.
    filling: bool,
}

pub(super) unsafe fn create(parent: HWND, on: bool) -> Result<Columns> {
    unsafe {
        let class = w!("KestrelColumnStrip");
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(strip_proc),
            hInstance: GetModuleHandleW(None)?.into(),
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            lpszClassName: class,
            ..Default::default()
        };
        RegisterClassExW(&wc);
        let strip = child(
            parent,
            class,
            w!(""),
            WS_CLIPCHILDREN | WS_CLIPSIBLINGS | WS_HSCROLL,
            WINDOW_EX_STYLE(0),
            0,
        )?;
        let _ = ShowWindow(strip, SW_HIDE);
        Ok(Columns {
            on,
            strip,
            lists: Vec::new(),
            dirs: Vec::new(),
            names: Vec::new(),
            widths: Vec::new(),
            path_rows: Vec::new(),
            scroll: 0,
            shown_for: None,
            generation: 0,
            filling: false,
        })
    }
}

/// The column lists made so far, for fonts and theme.
pub(super) fn lists(c: &Columns) -> Vec<HWND> {
    c.lists.clone()
}

/// The strip's scroll bar follows the theme.
pub(super) fn theme(dark: bool) {
    if let Some(strip) = with_app(|a| a.columns.strip) {
        let name = if dark { w!("DarkMode_Explorer") } else { w!("Explorer") };
        let _ = unsafe { windows::Win32::UI::Controls::SetWindowTheme(strip, name, None) };
    }
}

/// A new column list in the strip, themed and sized like the file list's rows.
fn new_list(strip: HWND, index: usize) -> Option<HWND> {
    let style = WS_TABSTOP
        | WS_CLIPSIBLINGS
        | WINDOW_STYLE(
            LVS_REPORT | LVS_SINGLESEL | LVS_SHOWSELALWAYS | LVS_SHAREIMAGELISTS | LVS_NOSORTHEADER,
        );
    unsafe {
        let list = child(strip, WC_LISTVIEWW, w!(""), style, WINDOW_EX_STYLE(0), FIRST_ID + index).ok()?;
        let ex = LVS_EX_FULLROWSELECT | LVS_EX_DOUBLEBUFFER;
        SendMessageW(
            list,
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
        SendMessageW(list, LVM_INSERTCOLUMNW, Some(WPARAM(0)), Some(LPARAM(&col as *const _ as isize)));
        if let Some((images, _)) = crate::icons::system_image_list() {
            SendMessageW(list, LVM_SETIMAGELIST, Some(WPARAM(LVSIL_SMALL as usize)), Some(LPARAM(images.0)));
        }
        if let Some(font) = with_app(|a| a.font) {
            super::set_font(&[list], font);
        }
        super::panes::apply_prefs(list);
        super::dark::style_new_list(list);
        // Sideways wheel and Shift+wheel over a column scroll the strip, not the column.
        let _ = SetWindowSubclass(list, Some(forward_wheel), 1, 0);
        Some(list)
    }
}

/// Places the strip from `x` in a space `width` wide and returns the width it takes: none when
/// the view is off or `shown` is false (two panes). At most half the space; the rest scrolls.
pub(super) fn layout(_hwnd: HWND, x: i32, top: i32, width: i32, height: i32, shown: bool) -> i32 {
    let Some((strip, widths)) = with_app(|a| {
        let c = &a.columns;
        let count = if c.on && shown { c.dirs.len() } else { 0 };
        (c.strip, c.widths.iter().take(count).copied().collect::<Vec<_>>())
    }) else {
        return 0;
    };
    unsafe {
        if widths.is_empty() {
            let _ = ShowWindow(strip, SW_HIDE);
            return 0;
        }
        // Whole columns from the right that fit in half the space (the nearest one at least), so
        // at rest no column is cut in half; scrolling shows the rest.
        let cap = width / 2;
        let mut visible = 0;
        for &w in widths.iter().rev() {
            if visible > 0 && visible + w > cap {
                break;
            }
            visible += w;
        }
        let _ = MoveWindow(strip, x, top, visible, height, true);
        let _ = ShowWindow(strip, SW_SHOWNA);
    }
    // Keeps where you scrolled to; only a new folder goes back to the right end (`update`).
    place(false);
    with_app(|a| {
        let mut r = RECT::default();
        let _ = unsafe { GetWindowRect(a.columns.strip, &mut r) };
        r.right - r.left
    })
    .unwrap_or(0)
}

/// Moves the columns inside the strip for its scroll position; `to_end` scrolls to the right end
/// first, where the open folder's own parent is.
fn place(to_end: bool) {
    let Some((strip, lists, widths, count)) = with_app(|a| {
        (a.columns.strip, a.columns.lists.clone(), a.columns.widths.clone(), a.columns.dirs.len())
    }) else {
        return;
    };
    let mut client = RECT::default();
    let _ = unsafe { GetClientRect(strip, &mut client) };
    let content: i32 = widths.iter().take(count).sum();
    let max = (content - client.right).max(0);
    let scroll = with_app(|a| {
        if to_end {
            a.columns.scroll = max;
        }
        a.columns.scroll = a.columns.scroll.clamp(0, max);
        a.columns.scroll
    })
    .unwrap_or(0);
    unsafe {
        let info = SCROLLINFO {
            cbSize: size_of::<SCROLLINFO>() as u32,
            fMask: SIF_RANGE | SIF_PAGE | SIF_POS,
            nMin: 0,
            nMax: (content - 1).max(0),
            nPage: client.right.max(0) as u32,
            nPos: scroll,
            ..Default::default()
        };
        SetScrollInfo(strip, SB_HORZ, &info, true);
        // The scroll bar takes height when it shows: lay out in the client area after it.
        let _ = GetClientRect(strip, &mut client);
        // All columns move in one batch, so they don't repaint one by one.
        let mut batch = BeginDeferWindowPos(lists.len() as i32).ok();
        let mut at = -scroll;
        for (i, &list) in lists.iter().enumerate() {
            let (flags, w) = if i < count {
                (SWP_SHOWWINDOW, widths[i])
            } else {
                (SWP_HIDEWINDOW | SWP_NOMOVE | SWP_NOSIZE, 0)
            };
            let flags = flags | SWP_NOZORDER | SWP_NOACTIVATE;
            batch = batch.and_then(|b| {
                DeferWindowPos(b, list, None, at, 0, w - scale(strip, 1), client.bottom, flags).ok()
            });
            at += w;
        }
        if let Some(b) = batch {
            let _ = EndDeferWindowPos(b);
        }
        for &list in lists.iter().take(count) {
            let mut inner = RECT::default();
            let _ = GetClientRect(list, &mut inner);
            // The text column fills the list exactly: long names end in "…".
            SendMessageW(list, LVM_SETCOLUMNWIDTH, Some(WPARAM(0)), Some(LPARAM(inner.right as isize)));
        }
    }
}

/// Scrolls the strip by `delta` pixels (positive: right). The columns move as one block,
/// copied on screen by Windows, so fast scrolling doesn't tear.
fn scroll_by(delta: i32) {
    let Some((strip, content)) = with_app(|a| {
        let c = &a.columns;
        (c.strip, c.widths.iter().take(c.dirs.len()).sum::<i32>())
    }) else {
        return;
    };
    let mut client = RECT::default();
    let _ = unsafe { GetClientRect(strip, &mut client) };
    let max = (content - client.right).max(0);
    let Some((old, new)) = with_app(|a| {
        let old = a.columns.scroll;
        a.columns.scroll = old.saturating_add(delta).clamp(0, max);
        (old, a.columns.scroll)
    }) else {
        return;
    };
    if old == new {
        return;
    }
    unsafe {
        let dx = old - new;
        ScrollWindowEx(strip, dx, 0, None, None, None, None, SW_SCROLLCHILDREN | SW_INVALIDATE | SW_ERASE);
        // The newly shown edge, the column headers in it included (they're the lists' children).
        let exposed =
            if dx > 0 { RECT { right: dx, ..client } } else { RECT { left: client.right + dx, ..client } };
        let _ = windows::Win32::Graphics::Gdi::RedrawWindow(
            Some(strip),
            Some(&exposed),
            None,
            windows::Win32::Graphics::Gdi::RDW_INVALIDATE | windows::Win32::Graphics::Gdi::RDW_ALLCHILDREN,
        );
        let info = SCROLLINFO {
            cbSize: size_of::<SCROLLINFO>() as u32,
            fMask: SIF_POS,
            nPos: new,
            ..Default::default()
        };
        SetScrollInfo(strip, SB_HORZ, &info, true);
        let _ = windows::Win32::Graphics::Gdi::UpdateWindow(strip);
    }
}

/// The open folder's parents, farthest first, each with the folder below it on the path. Stops
/// at a drive root, a share, This PC or a server's root.
pub(super) fn chain(dir: &std::path::Path) -> Vec<(PathBuf, String)> {
    let mut out = Vec::new();
    let mut below = dir.to_path_buf();
    while out.len() < MOST {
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

/// Shows `names` in column `column` with `selected` tinted, without navigating.
fn fill(column: usize, header: &str, names: &[String], selected: &str) {
    let Some((list, folder)) = with_app(|a| {
        a.columns.filling = true;
        (a.columns.lists[column], a.view.icons.folder)
    }) else {
        return;
    };
    let row = names.iter().position(|n| n.eq_ignore_ascii_case(selected));
    unsafe {
        SendMessageW(list, WM_SETREDRAW, Some(WPARAM(0)), None);
        SendMessageW(list, LVM_DELETEALLITEMS, None, None);
        let text = HSTRING::from(header);
        let col =
            LVCOLUMNW { mask: LVCF_TEXT, pszText: PWSTR(text.as_ptr() as *mut _), ..Default::default() };
        SendMessageW(list, LVM_SETCOLUMNW, Some(WPARAM(0)), Some(LPARAM(&col as *const _ as isize)));
        for (i, name) in names.iter().enumerate() {
            let text = HSTRING::from(name.as_str());
            let item = LVITEMW {
                mask: LVIF_TEXT | LVIF_IMAGE,
                iItem: i as i32,
                pszText: PWSTR(text.as_ptr() as *mut _),
                iImage: folder,
                ..Default::default()
            };
            SendMessageW(list, LVM_INSERTITEMW, None, Some(LPARAM(&item as *const _ as isize)));
        }
        // The path's folder is tinted (see `paint`), not selected: a click on any row, the
        // tinted one included, selects it and opens it.
        if let Some(row) = row {
            SendMessageW(list, LVM_ENSUREVISIBLE, Some(WPARAM(row)), Some(LPARAM(0)));
        }
        SendMessageW(list, WM_SETREDRAW, Some(WPARAM(1)), None);
        let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(list), None, true);
    }
    with_app(|a| {
        a.columns.path_rows[column] = row;
        a.columns.names[column] = names.to_vec();
        a.columns.filling = false;
    });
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
    let Some((hwnd, on, dir, shown_for, single, show_hidden, events, strip, made)) = with_app(|a| {
        (
            a.hwnd,
            a.columns.on,
            a.view.browser.dir().map(PathBuf::from),
            a.columns.shown_for.clone(),
            !a.split_view,
            a.view.browser.show_hidden,
            a.events.clone(),
            a.columns.strip,
            a.columns.lists.len(),
        )
    }) else {
        return;
    };
    if !on || !single || dir == shown_for {
        return;
    }
    let dirs = dir.as_deref().map(chain).unwrap_or_default();
    // Lists for a deeper path than before; made outside `with_app`, which they call themselves.
    let new: Vec<HWND> = (made..dirs.len()).filter_map(|i| new_list(strip, i)).collect();
    let Some((generation, old)) = with_app(|a| {
        let c = &mut a.columns;
        for list in new {
            c.lists.push(list);
            c.names.push(Vec::new());
            c.widths.push(0);
            c.path_rows.push(None);
        }
        c.generation += 1;
        c.shown_for = dir.clone();
        (c.generation, std::mem::replace(&mut c.dirs, dirs.clone()))
    }) else {
        return;
    };
    for (column, (folder, selected)) in dirs.iter().cloned().enumerate() {
        if column >= with_app(|a| a.columns.lists.len()).unwrap_or(0) {
            break;
        }
        // A column still on the same folder shows its names again with the new path row; only
        // new folders are listed.
        if old.get(column).is_some_and(|(f, _)| f == &folder) {
            let names = with_app(|a| a.columns.names[column].clone()).unwrap_or_default();
            fill(column, &heading(&folder), &names, &selected);
            continue;
        }
        fill(column, &heading(&folder), std::slice::from_ref(&selected), &selected);
        with_app(|a| a.columns.widths[column] = 0);
        let events = events.clone();
        spawn("columns", move || {
            let names = crate::crash::guard(|| subfolders(&folder, show_hidden)).unwrap_or_default();
            events.send(Event::ColumnListed { generation, column, names });
        });
    }
    // Widths not known yet take a default until their names arrive.
    with_app(|a| {
        for w in a.columns.widths.iter_mut().filter(|w| **w == 0) {
            *w = scale(strip, 160);
        }
    });
    super::layout(hwnd);
    place(true);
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

/// A column's listing arrived: show it with the path's folder tinted, and fit its width.
pub(super) fn on_listed(generation: u64, column: usize, names: Vec<String>) {
    let Some((hwnd, list, folder, selected)) = with_app(|a| {
        let c = &a.columns;
        let (folder, selected) = c.dirs.get(column)?.clone();
        (c.generation == generation).then_some((a.hwnd, *c.lists.get(column)?, folder, selected))
    })
    .flatten() else {
        return;
    };
    let header = heading(&folder);
    fill(column, &header, &names, &selected);
    let width = fitted_width(list, &header, &names);
    if with_app(|a| std::mem::replace(&mut a.columns.widths[column], width)) != Some(width) {
        super::layout(hwnd);
        place(true);
    }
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
                Some((*a.columns.path_rows.get(column)?, *a.columns.lists.get(column)?, tint))
            })
            .flatten() else {
                return LRESULT(CDRF_DODEFAULT as isize);
            };
            let row = cd.nmcd.dwItemSpec;
            let selected = unsafe {
                SendMessageW(
                    list,
                    LVM_GETITEMSTATE,
                    Some(WPARAM(row)),
                    Some(LPARAM(LVIS_SELECTED.0 as isize)),
                )
            }
            .0 != 0;
            if path_row != Some(row) || selected {
                return LRESULT(CDRF_DODEFAULT as isize);
            }
            let mut r = RECT { left: LVIR_BOUNDS as i32, ..Default::default() };
            unsafe {
                SendMessageW(
                    list,
                    LVM_GETITEMRECT,
                    Some(WPARAM(row)),
                    Some(LPARAM(&mut r as *mut _ as isize)),
                );
                let brush = CreateSolidBrush(windows::Win32::Foundation::COLORREF(tint));
                FillRect(cd.nmcd.hdc, &r, brush);
                let _ = DeleteObject(HGDIOBJ(brush.0));
            }
            cd.clrTextBk = windows::Win32::Foundation::COLORREF(tint);
            LRESULT(CDRF_NEWFONT as isize)
        }
        _ => LRESULT(CDRF_DODEFAULT as isize),
    }
}

/// A column's notification: custom draw, or a picked folder (click or arrow keys), which opens.
fn on_notify(hdr: &NMHDR, lp: LPARAM) -> Option<LRESULT> {
    let column = hdr.idFrom.checked_sub(FIRST_ID)?;
    if hdr.code == NM_CUSTOMDRAW {
        return Some(paint(column, lp));
    }
    if hdr.code != LVN_ITEMCHANGED || with_app(|a| a.columns.filling) != Some(false) {
        return None;
    }
    let nm = unsafe { &*(lp.0 as *const NMLISTVIEW) };
    let now_selected = nm.uNewState & LVIS_SELECTED.0 != 0 && nm.uOldState & LVIS_SELECTED.0 == 0;
    let row = usize::try_from(nm.iItem).ok().filter(|_| now_selected)?;
    let (list, folder) =
        with_app(|a| Some((*a.columns.lists.get(column)?, a.columns.dirs.get(column)?.0.clone())))
            .flatten()?;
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

/// Pixels a wheel notch (120) or a scroll-bar arrow click moves the strip.
fn step(hwnd: HWND) -> i32 {
    scale(hwnd, 60)
}

extern "system" fn strip_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    crate::crash::guard(|| unsafe {
        match msg {
            WM_NOTIFY if lp.0 != 0 => {
                if let Some(r) = on_notify(&*(lp.0 as *const NMHDR), lp) {
                    return r;
                }
            }
            WM_HSCROLL => {
                let page = with_app(|a| {
                    let mut r = RECT::default();
                    let _ = GetClientRect(a.columns.strip, &mut r);
                    r.right
                })
                .unwrap_or(0);
                let code = SCROLLBAR_COMMAND((wp.0 & 0xFFFF) as i32);
                match code {
                    SB_LINELEFT => scroll_by(-step(hwnd)),
                    SB_LINERIGHT => scroll_by(step(hwnd)),
                    SB_PAGELEFT => scroll_by(-page),
                    SB_PAGERIGHT => scroll_by(page),
                    SB_LEFT => scroll_by(i32::MIN / 2),
                    SB_RIGHT => scroll_by(i32::MAX / 2),
                    SB_THUMBTRACK | SB_THUMBPOSITION => {
                        let mut info = SCROLLINFO {
                            cbSize: size_of::<SCROLLINFO>() as u32,
                            fMask: SIF_TRACKPOS,
                            ..Default::default()
                        };
                        let _ = GetScrollInfo(hwnd, SB_HORZ, &mut info);
                        let now = with_app(|a| a.columns.scroll).unwrap_or(0);
                        scroll_by(info.nTrackPos - now);
                    }
                    _ => {}
                }
                return LRESULT(0);
            }
            WM_MOUSEHWHEEL | WM_MOUSEWHEEL => {
                let delta = ((wp.0 >> 16) & 0xFFFF) as i16 as i32;
                // A sideways swipe right moves the view right; Shift+wheel down does too.
                let pixels = if msg == WM_MOUSEHWHEEL { delta } else { -delta } * step(hwnd) / 120;
                scroll_by(pixels);
                return LRESULT(0);
            }
            WM_ERASEBKGND if super::dark::erase(hwnd, HDC(wp.0 as _)) => return LRESULT(1),
            _ => {}
        }
        DefWindowProcW(hwnd, msg, wp, lp)
    })
    .unwrap_or(LRESULT(0))
}

/// Subclass for the column lists: sideways scrolling goes to the strip.
unsafe extern "system" fn forward_wheel(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
    _: usize,
    _: usize,
) -> LRESULT {
    unsafe {
        let shift = (wp.0 & 0xFFFF) as u32 & windows::Win32::System::SystemServices::MK_SHIFT.0 != 0;
        if (msg == WM_MOUSEHWHEEL || (msg == WM_MOUSEWHEEL && shift))
            && let Ok(strip) = GetParent(hwnd)
        {
            return SendMessageW(strip, msg, Some(wp), Some(lp));
        }
        DefSubclassProc(hwnd, msg, wp, lp)
    }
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
        // Every parent up to the drive, the farthest first.
        assert_eq!(
            names(r"C:\a\b\c\d"),
            [pair(r"C:\", "a"), pair(r"C:\a", "b"), pair(r"C:\a\b", "c"), pair(r"C:\a\b\c", "d")]
        );
        assert_eq!(names(r"C:\a"), [pair(r"C:\", "a")]);
        assert!(names(r"C:\").is_empty(), "a drive's parent is This PC: no column");
        assert_eq!(names(r"\\srv\share\x"), [pair(r"\\srv\share\", "x")], "a share's root is the top");
        assert_eq!(heading(std::path::Path::new(r"C:\")), r"C:\");
        assert_eq!(heading(std::path::Path::new(r"C:\a\b")), "b");
    }
}
