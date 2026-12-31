//! Drives the real window: creates it on a temp folder, sends the messages a
//! user's input would produce, and pumps until the background work shows up.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use kestrel::{places, ui};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_HIDDEN, SetFileAttributesW};
use windows::Win32::UI::Controls::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{HSTRING, PWSTR, w};

const WAIT: Duration = Duration::from_secs(5);

struct TempDir(PathBuf);
impl TempDir {
    fn new(tag: &str) -> Self {
        let p = std::env::temp_dir().join(format!("fep-ui-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        // Long form, so it compares equal to paths the shell hands back.
        TempDir(dunce(std::fs::canonicalize(&p).unwrap()))
    }
}
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Strips the `\\?\` that canonicalize adds.
fn dunce(p: PathBuf) -> PathBuf {
    PathBuf::from(p.display().to_string().trim_start_matches(r"\\?\"))
}

/// Tests that show a window or depend on keyboard focus take this, so they
/// don't steal activation from each other.
static DESKTOP: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn desktop() -> std::sync::MutexGuard<'static, ()> {
    DESKTOP.lock().unwrap_or_else(|e| e.into_inner())
}

/// Runs this thread's message loop (with the app's shortcuts) until `done` or the timeout.
fn pump_until(timeout: Duration, mut done: impl FnMut() -> bool) -> bool {
    let start = Instant::now();
    let mut msg = MSG::default();
    while start.elapsed() < timeout {
        unsafe {
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                if !ui::translate(&msg) {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
        }
        if done() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    false
}

fn find(main: HWND, class: windows::core::PCWSTR) -> HWND {
    unsafe { FindWindowExW(Some(main), None, class, None) }.unwrap()
}

fn list_of(main: HWND) -> HWND {
    find(main, w!("SysListView32"))
}

fn item_count(list: HWND) -> usize {
    unsafe { SendMessageW(list, LVM_GETITEMCOUNT, None, None) }.0 as usize
}

fn item_text(list: HWND, row: usize) -> String {
    let mut buf = [0u16; 260];
    let mut item =
        LVITEMW { pszText: PWSTR(buf.as_mut_ptr()), cchTextMax: buf.len() as i32, ..Default::default() };
    let n = unsafe {
        SendMessageW(list, LVM_GETITEMTEXTW, Some(WPARAM(row)), Some(LPARAM(&mut item as *mut _ as isize)))
    };
    String::from_utf16_lossy(&buf[..n.0 as usize])
}

fn rows(list: HWND) -> Vec<String> {
    (0..item_count(list)).map(|r| item_text(list, r)).collect()
}

fn selected(list: HWND) -> Vec<String> {
    let mut out = Vec::new();
    let mut i = -1isize;
    loop {
        i = unsafe {
            SendMessageW(
                list,
                LVM_GETNEXTITEM,
                Some(WPARAM(i as usize)),
                Some(LPARAM(LVNI_SELECTED as isize)),
            )
        }
        .0;
        if i < 0 {
            return out;
        }
        out.push(item_text(list, i as usize));
    }
}

fn status_text(main: HWND) -> String {
    let status = find(main, w!("msctls_statusbar32"));
    let mut buf = [0u16; 1024];
    unsafe { SendMessageW(status, SB_GETTEXTW, Some(WPARAM(0)), Some(LPARAM(buf.as_mut_ptr() as isize))) };
    let n = buf.iter().position(|&c| c == 0).unwrap_or(0);
    String::from_utf16_lossy(&buf[..n])
}

fn key(to: HWND, vk: VIRTUAL_KEY) {
    unsafe { PostMessageW(Some(to), WM_KEYDOWN, WPARAM(vk.0 as usize), LPARAM(0)) }.unwrap();
}

/// Puts `text` in an edit box as if typed (typing also sets the "modified" flag).
fn type_into(edit: HWND, text: &str) {
    unsafe {
        SetWindowTextW(edit, &HSTRING::from(text)).unwrap();
        SendMessageW(edit, EM_SETMODIFY, Some(WPARAM(1)), None);
    }
}

fn alt_key(to: HWND, vk: VIRTUAL_KEY) {
    unsafe { PostMessageW(Some(to), WM_SYSKEYDOWN, WPARAM(vk.0 as usize), LPARAM(1 << 29)) }.unwrap();
}

/// Sends the WM_NOTIFY a ListView would send to its parent.
fn notify<T>(main: HWND, mut payload: T) {
    unsafe { SendMessageW(main, WM_NOTIFY, Some(WPARAM(0)), Some(LPARAM(&mut payload as *mut T as isize))) };
}

fn hdr(list: HWND, code: u32) -> NMHDR {
    NMHDR { hwndFrom: list, idFrom: 0, code }
}

fn activate(main: HWND, list: HWND, row: i32) {
    notify(main, NMITEMACTIVATE { hdr: hdr(list, LVN_ITEMACTIVATE), iItem: row, ..Default::default() });
}

fn open(dir: &Path) -> HWND {
    ui::init_process().unwrap();
    let hwnd = ui::create_main_window(dir, &kestrel::settings::Settings::default()).unwrap();
    // The sidebar fills in right after startup.
    let tree = tree_of(hwnd);
    assert!(pump_until(WAIT, || tv_next(tree, TVGN_ROOT, 0) != 0), "sidebar never filled");
    hwnd
}

fn close(hwnd: HWND) {
    unsafe { DestroyWindow(hwnd) }.unwrap();
}

#[test]
fn main_window_creates_and_destroys() {
    let t = TempDir::new("create");
    let hwnd = open(&t.0);
    assert!(unsafe { IsWindow(Some(hwnd)) }.as_bool());
    close(hwnd);
    assert!(!unsafe { IsWindow(Some(hwnd)) }.as_bool());
}

#[test]
fn shows_folder_contents_folders_first() {
    let t = TempDir::new("list");
    std::fs::write(t.0.join("b.txt"), "x").unwrap();
    std::fs::write(t.0.join("a.txt"), "x").unwrap();
    std::fs::create_dir(t.0.join("zdir")).unwrap();

    let hwnd = open(&t.0);
    let list = list_of(hwnd);
    assert!(pump_until(WAIT, || item_count(list) == 3), "folder never loaded");
    assert_eq!(rows(list), ["zdir", "a.txt", "b.txt"]);
    close(hwnd);
}

#[test]
fn column_click_sorts_by_size_then_toggles() {
    let t = TempDir::new("sort");
    std::fs::write(t.0.join("a.txt"), "xxx").unwrap();
    std::fs::write(t.0.join("b.txt"), "x").unwrap();
    std::fs::write(t.0.join("c.txt"), "x".repeat(5000)).unwrap();
    let hwnd = open(&t.0);
    let list = list_of(hwnd);
    assert!(pump_until(WAIT, || item_count(list) == 3));

    let click = |col| {
        notify(hwnd, NMLISTVIEW { hdr: hdr(list, LVN_COLUMNCLICK), iSubItem: col, ..Default::default() })
    };
    click(3); // Size ascending, by bytes: b (1) < a (3) < c
    assert!(pump_until(WAIT, || rows(list) == ["b.txt", "a.txt", "c.txt"]), "{:?}", rows(list));
    click(3); // same column again: descending
    assert!(pump_until(WAIT, || rows(list) == ["c.txt", "a.txt", "b.txt"]), "{:?}", rows(list));
    close(hwnd);
}

/// The column showing a sort arrow, if any.
fn sort_arrow_column(list: HWND) -> Option<usize> {
    let header = HWND(unsafe { SendMessageW(list, LVM_GETHEADER, None, None) }.0 as _);
    (0..6).find(|&i| {
        let mut item = HDITEMW { mask: HDI_FORMAT, ..Default::default() };
        unsafe {
            SendMessageW(header, HDM_GETITEMW, Some(WPARAM(i)), Some(LPARAM(&mut item as *mut _ as isize)))
        };
        item.fmt.0 & (HDF_SORTUP.0 | HDF_SORTDOWN.0) != 0
    })
}

#[test]
fn each_folder_keeps_its_own_sort() {
    let t = TempDir::new("folder-sort");
    std::fs::write(t.0.join("a.txt"), "x".repeat(5000)).unwrap();
    std::fs::write(t.0.join("b.txt"), "x").unwrap();
    std::fs::create_dir(t.0.join("sub")).unwrap();
    std::fs::write(t.0.join("sub").join("y.txt"), "x".repeat(5000)).unwrap();
    std::fs::write(t.0.join("sub").join("z.txt"), "x").unwrap();
    let hwnd = open(&t.0);
    let list = list_of(hwnd);
    assert!(pump_until(WAIT, || rows(list) == ["sub", "a.txt", "b.txt"]));

    notify(hwnd, NMLISTVIEW { hdr: hdr(list, LVN_COLUMNCLICK), iSubItem: 3, ..Default::default() });
    assert!(pump_until(WAIT, || rows(list) == ["sub", "b.txt", "a.txt"]), "{:?}", rows(list));
    assert_eq!(sort_arrow_column(list), Some(3));

    activate(hwnd, list, 0);
    assert!(
        pump_until(WAIT, || rows(list) == ["y.txt", "z.txt"]),
        "the subfolder stays by name: {:?}",
        rows(list)
    );
    assert_eq!(sort_arrow_column(list), Some(0));

    key(list, VK_BACK);
    assert!(pump_until(WAIT, || rows(list) == ["sub", "b.txt", "a.txt"]), "{:?}", rows(list));
    assert_eq!(sort_arrow_column(list), Some(3));
    close(hwnd);
    let saved = ui::take_final_settings().unwrap();
    assert_eq!(saved.sort.key, kestrel::sort::SortKey::Name, "the default is untouched");
    assert_eq!(saved.folder_sorts.len(), 1);
}
#[test]
fn opening_a_folder_then_backspace_returns_and_selects_it() {
    let t = TempDir::new("nav");
    std::fs::create_dir(t.0.join("first")).unwrap();
    std::fs::create_dir(t.0.join("inner")).unwrap();
    std::fs::write(t.0.join("inner").join("deep.txt"), "").unwrap();
    let hwnd = open(&t.0);
    let list = list_of(hwnd);
    assert!(pump_until(WAIT, || rows(list) == ["first", "inner"]));

    activate(hwnd, list, 1);
    assert!(pump_until(WAIT, || rows(list) == ["deep.txt"]), "{:?}", rows(list));

    key(list, VK_BACK);
    assert!(pump_until(WAIT, || rows(list) == ["first", "inner"]), "{:?}", rows(list));
    assert_eq!(selected(list), ["inner"]);
    close(hwnd);
}

#[test]
fn alt_arrows_go_back_forward_and_up() {
    let t = TempDir::new("alt");
    std::fs::create_dir_all(t.0.join("a").join("b")).unwrap();
    let hwnd = open(&t.0.join("a"));
    let list = list_of(hwnd);
    assert!(pump_until(WAIT, || rows(list) == ["b"]));

    alt_key(list, VK_UP);
    assert!(pump_until(WAIT, || rows(list) == ["a"]), "up: {:?}", rows(list));
    assert_eq!(selected(list), ["a"]);
    alt_key(list, VK_LEFT);
    assert!(pump_until(WAIT, || rows(list) == ["b"]), "back: {:?}", rows(list));
    alt_key(list, VK_RIGHT);
    assert!(pump_until(WAIT, || rows(list) == ["a"]), "forward: {:?}", rows(list));
    close(hwnd);
}

#[test]
fn address_bar_enter_navigates_and_rejects_nonsense() {
    let t = TempDir::new("addr");
    std::fs::create_dir(t.0.join("there")).unwrap();
    std::fs::write(t.0.join("there").join("file.txt"), "").unwrap();
    let hwnd = open(&t.0);
    let list = list_of(hwnd);
    let edit = find(hwnd, w!("Edit"));
    assert!(pump_until(WAIT, || rows(list) == ["there"]));

    let type_and_enter = |text: &str| {
        unsafe { SetWindowTextW(edit, &HSTRING::from(text)) }.unwrap();
        key(edit, VK_RETURN);
    };
    type_and_enter(&format!("  \"{}\"  ", t.0.join("there").display()));
    assert!(pump_until(WAIT, || rows(list) == ["file.txt"]), "{:?}", rows(list));

    type_and_enter("..");
    assert!(pump_until(WAIT, || rows(list) == ["there"]), "{:?}", rows(list));

    type_and_enter("   ");
    assert!(pump_until(WAIT, || status_text(hwnd).starts_with("Not a location")), "{}", status_text(hwnd));
    close(hwnd);
}

#[test]
fn escape_abandons_a_hanging_network_folder() {
    let t = TempDir::new("esc");
    std::fs::write(t.0.join("still here.txt"), "").unwrap();
    let hwnd = open(&t.0);
    let list = list_of(hwnd);
    let edit = find(hwnd, w!("Edit"));
    assert!(pump_until(WAIT, || rows(list) == ["still here.txt"]));

    // Nothing answers at this address, so listing it blocks for a long time. Windows
    // remembers failed hosts and then fails fast, so use a new address each run.
    let n = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().subsec_nanos();
    let dead = format!(r"\\10.255.{}.{}\nothing", n % 250 + 1, (n / 250) % 250 + 1);
    unsafe { SetWindowTextW(edit, &HSTRING::from(dead)) }.unwrap();
    key(edit, VK_RETURN);
    assert!(pump_until(WAIT, || status_text(hwnd).starts_with("Loading")), "{}", status_text(hwnd));

    key(list, VK_ESCAPE);
    assert!(pump_until(WAIT, || status_text(hwnd).starts_with("Stopped loading")), "{}", status_text(hwnd));
    assert_eq!(rows(list), ["still here.txt"]);
    close(hwnd);
}

#[test]
fn ctrl_h_toggles_hidden_files() {
    let t = TempDir::new("hidden");
    std::fs::write(t.0.join("seen.txt"), "").unwrap();
    let secret = t.0.join("secret.txt");
    std::fs::write(&secret, "").unwrap();
    unsafe { SetFileAttributesW(&HSTRING::from(secret.as_os_str()), FILE_ATTRIBUTE_HIDDEN) }.unwrap();
    let hwnd = open(&t.0);
    let list = list_of(hwnd);
    assert!(pump_until(WAIT, || rows(list) == ["seen.txt"]), "{:?}", rows(list));

    let ctrl_h = || unsafe {
        let mut keys = [0u8; 256];
        GetKeyboardState(&mut keys).unwrap();
        keys[VK_CONTROL.0 as usize] = 0x80;
        SetKeyboardState(&keys).unwrap();
        key(list, VK_H);
        pump_until(Duration::from_millis(50), || false);
        keys[VK_CONTROL.0 as usize] = 0;
        SetKeyboardState(&keys).unwrap();
    };
    ctrl_h();
    assert!(pump_until(WAIT, || rows(list) == ["secret.txt", "seen.txt"]), "{:?}", rows(list));
    ctrl_h();
    assert!(pump_until(WAIT, || rows(list) == ["seen.txt"]), "{:?}", rows(list));
    close(hwnd);
}

#[test]
fn shortcut_to_a_folder_opens_inside_the_app() {
    let t = TempDir::new("lnk");
    let target = t.0.join("target");
    std::fs::create_dir(&target).unwrap();
    std::fs::write(target.join("inside.txt"), "").unwrap();
    let lnk = t.0.join("go.lnk");
    let script = format!(
        "$s=(New-Object -ComObject WScript.Shell).CreateShortcut('{}'); $s.TargetPath='{}'; $s.Save()",
        lnk.display(),
        target.display()
    );
    let ok = std::process::Command::new("powershell").args(["-NoProfile", "-Command", &script]).status();
    assert!(ok.unwrap().success() && lnk.exists());

    let hwnd = open(&t.0);
    let list = list_of(hwnd);
    assert!(pump_until(WAIT, || rows(list) == ["target", "go.lnk"]), "{:?}", rows(list));
    activate(hwnd, list, 1);
    assert!(pump_until(WAIT, || rows(list) == ["inside.txt"]), "{:?}", rows(list));
    close(hwnd);
}

// ---- sidebar ----

fn tree_of(main: HWND) -> HWND {
    find(main, w!("SysTreeView32"))
}

fn tv_next(tree: HWND, flag: u32, item: isize) -> isize {
    unsafe { SendMessageW(tree, TVM_GETNEXTITEM, Some(WPARAM(flag as usize)), Some(LPARAM(item))) }.0
}

fn tv_item(tree: HWND, item: isize) -> (String, isize) {
    let mut buf = [0u16; 260];
    let mut tv = TVITEMW {
        mask: TVIF_TEXT | TVIF_PARAM,
        hItem: HTREEITEM(item),
        pszText: PWSTR(buf.as_mut_ptr()),
        cchTextMax: buf.len() as i32,
        ..Default::default()
    };
    unsafe { SendMessageW(tree, TVM_GETITEMW, None, Some(LPARAM(&mut tv as *mut _ as isize))) };
    let n = buf.iter().position(|&c| c == 0).unwrap_or(0);
    (String::from_utf16_lossy(&buf[..n]), tv.lParam.0)
}

/// Child items of `parent` (0 = roots) as (text, handle).
fn tv_children(tree: HWND, parent: isize) -> Vec<(String, isize)> {
    let mut out = Vec::new();
    let mut it = if parent == 0 { tv_next(tree, TVGN_ROOT, 0) } else { tv_next(tree, TVGN_CHILD, parent) };
    while it != 0 {
        out.push((tv_item(tree, it).0, it));
        it = tv_next(tree, TVGN_NEXT, it);
    }
    out
}

fn system_drive_node(tree: HWND) -> isize {
    let pc = tv_children(tree, 0).into_iter().find(|(t, _)| t == "This PC").expect("This PC").1;
    let sys = format!("({})", std::env::var("SystemDrive").unwrap());
    tv_children(tree, pc).into_iter().find(|(t, _)| t.ends_with(&sys)).expect("system drive").1
}

#[test]
fn sidebar_lists_quick_access_and_drives_with_labels() {
    let t = TempDir::new("side");
    let hwnd = open(&t.0);
    let tree = tree_of(hwnd);
    let roots: Vec<String> = tv_children(tree, 0).into_iter().map(|r| r.0).collect();
    assert_eq!(roots, ["Quick access", "This PC", "Network"]);
    let quick = tv_children(tree, 0)[0].1;
    assert_eq!(tv_children(tree, quick)[0].0, "Desktop");
    let c = system_drive_node(tree);
    // The generic name is replaced by the volume label once the label thread answers.
    let sys = std::env::var("SystemDrive").unwrap();
    let label = places::volume_label(Path::new(&format!("{sys}\\"))).unwrap();
    let letter = sys.chars().next().unwrap();
    let expected = places::drive_name(letter, places::DriveKind::Fixed, Some(&label));
    assert!(pump_until(WAIT, || tv_item(tree, c).0 == expected), "{:?} != {expected}", tv_item(tree, c).0);
    close(hwnd);
}

#[test]
fn expanding_a_drive_loads_folders_and_clicking_one_shows_it() {
    let t = TempDir::new("expand");
    let hwnd = open(&t.0);
    let tree = tree_of(hwnd);
    let list = list_of(hwnd);
    let c = system_drive_node(tree);

    unsafe { SendMessageW(tree, TVM_EXPAND, Some(WPARAM(TVE_EXPAND.0 as usize)), Some(LPARAM(c))) };
    let windows = || tv_children(tree, c).into_iter().find(|(t, _)| t.eq_ignore_ascii_case("Windows"));
    assert!(pump_until(WAIT, || windows().is_some()), "{:?}", tv_children(tree, c));

    let (_, item) = windows().unwrap();
    let (_, node) = tv_item(tree, item);
    let mut nm = NMTREEVIEWW { hdr: hdr(tree, TVN_SELCHANGEDW), action: TVC_BYMOUSE, ..Default::default() };
    nm.itemNew.hItem = HTREEITEM(item);
    nm.itemNew.lParam = LPARAM(node);
    notify(hwnd, nm);
    assert!(pump_until(WAIT, || rows(list).iter().any(|r| r.eq_ignore_ascii_case("System32"))));
    close(hwnd);
}

#[test]
fn dragging_the_splitter_resizes_the_sidebar() {
    let t = TempDir::new("split");
    let hwnd = open(&t.0);
    let tree = tree_of(hwnd);
    let width = || {
        let mut r = windows::Win32::Foundation::RECT::default();
        unsafe { GetWindowRect(tree, &mut r) }.unwrap();
        r.right - r.left
    };
    let start = width();
    let mut tr = windows::Win32::Foundation::RECT::default();
    unsafe { GetWindowRect(tree, &mut tr) }.unwrap();
    let mut pt = windows::Win32::Foundation::POINT { x: tr.right + 1, y: tr.top + 50 };
    unsafe { windows::Win32::Graphics::Gdi::ScreenToClient(hwnd, &mut pt) }.unwrap();
    let at = |x: i32, y: i32| LPARAM(((y as isize) << 16) | (x as isize & 0xFFFF));
    unsafe {
        SendMessageW(hwnd, WM_LBUTTONDOWN, Some(WPARAM(1)), Some(at(pt.x, pt.y)));
        SendMessageW(hwnd, WM_MOUSEMOVE, Some(WPARAM(1)), Some(at(pt.x + 100, pt.y)));
        SendMessageW(hwnd, WM_LBUTTONUP, Some(WPARAM(0)), Some(at(pt.x + 100, pt.y)));
    }
    assert_eq!(width(), start + 100);
    unsafe {
        SendMessageW(hwnd, WM_LBUTTONDOWN, Some(WPARAM(1)), Some(at(pt.x + 100, pt.y)));
        SendMessageW(hwnd, WM_MOUSEMOVE, Some(WPARAM(1)), Some(at(0, pt.y)));
        SendMessageW(hwnd, WM_LBUTTONUP, Some(WPARAM(0)), Some(at(0, pt.y)));
    }
    assert!(width() > 50, "sidebar collapsed to {}", width());
    close(hwnd);
}

#[test]
fn tab_cycles_address_filter_tabs_sidebar_list() {
    let _desktop = desktop();
    let t = TempDir::new("tab");
    let hwnd = open(&t.0);
    let edit = find(hwnd, w!("Edit"));
    let filter = unsafe { FindWindowExW(Some(hwnd), Some(edit), w!("Edit"), None) }.unwrap();
    let strip = find(hwnd, w!("SysTabControl32"));
    let order = [edit, filter, strip, tree_of(hwnd), list_of(hwnd)];
    for i in 0..order.len() {
        // Something else on the desktop can take activation away for a moment, leaving
        // nothing focused. Retry then; focus landing on the wrong control fails at once.
        let mut landed = HWND::default();
        for _ in 0..5 {
            unsafe {
                let _ = SetActiveWindow(hwnd);
                let _ = SetFocus(Some(order[i]));
            }
            key(order[i], VK_TAB);
            pump_until(Duration::from_millis(100), || false);
            landed = unsafe { GetFocus() };
            if !landed.is_invalid() {
                break;
            }
        }
        assert_eq!(landed, order[(i + 1) % order.len()], "after Tab #{}", i + 1);
    }
    close(hwnd);
}

// ---- icons and types ----

fn item_image(list: HWND, row: usize) -> i32 {
    let mut item = LVITEMW { mask: LVIF_IMAGE, iItem: row as i32, ..Default::default() };
    unsafe { SendMessageW(list, LVM_GETITEMW, None, Some(LPARAM(&mut item as *mut _ as isize))) };
    item.iImage
}

fn cell(list: HWND, row: usize, col: i32) -> String {
    let mut buf = [0u16; 260];
    let mut item = LVITEMW {
        iSubItem: col,
        pszText: PWSTR(buf.as_mut_ptr()),
        cchTextMax: buf.len() as i32,
        ..Default::default()
    };
    let n = unsafe {
        SendMessageW(list, LVM_GETITEMTEXTW, Some(WPARAM(row)), Some(LPARAM(&mut item as *mut _ as isize)))
    };
    String::from_utf16_lossy(&buf[..n.0 as usize])
}

#[test]
fn rows_get_type_names_and_icons() {
    let t = TempDir::new("icons");
    std::fs::create_dir(t.0.join("folder")).unwrap();
    std::fs::write(t.0.join("notes.txt"), "").unwrap();
    std::fs::copy(Path::new(&std::env::var("SystemRoot").unwrap()).join("notepad.exe"), t.0.join("app.exe"))
        .unwrap();
    let hwnd = open(&t.0);
    let list = list_of(hwnd);
    assert!(pump_until(WAIT, || rows(list) == ["folder", "app.exe", "notes.txt"]), "{:?}", rows(list));

    assert_eq!(cell(list, 0, 2), "File folder");
    // Text Document's name is localized, so just wait for it to be filled in.
    assert!(pump_until(WAIT, || !cell(list, 2, 2).is_empty() && !cell(list, 1, 2).is_empty()));
    // Folder, program and text file each end up with a distinct icon; the .exe gets its own.
    assert!(
        pump_until(WAIT, || {
            let (f, a, n) = (item_image(list, 0), item_image(list, 1), item_image(list, 2));
            f != a && a != n && f != n && n > 0
        }),
        "{:?}",
        (0..3).map(|r| item_image(list, r)).collect::<Vec<_>>()
    );
    close(hwnd);
}

// ---- live updates ----

fn select_row(list: HWND, row: usize) {
    let item = LVITEMW {
        state: LIST_VIEW_ITEM_STATE_FLAGS(LVIS_SELECTED.0 | LVIS_FOCUSED.0),
        stateMask: LIST_VIEW_ITEM_STATE_FLAGS(LVIS_SELECTED.0 | LVIS_FOCUSED.0),
        ..Default::default()
    };
    unsafe {
        SendMessageW(list, LVM_SETITEMSTATE, Some(WPARAM(row)), Some(LPARAM(&item as *const _ as isize)))
    };
}

#[test]
fn changes_on_disk_show_up_and_keep_the_selection() {
    let t = TempDir::new("live");
    for n in ["a.txt", "b.txt", "c.txt"] {
        std::fs::write(t.0.join(n), "").unwrap();
    }
    let hwnd = open(&t.0);
    let list = list_of(hwnd);
    assert!(pump_until(WAIT, || rows(list) == ["a.txt", "b.txt", "c.txt"]));
    pump_until(Duration::from_millis(300), || false); // let the watcher open the folder
    select_row(list, 2);

    std::fs::write(t.0.join("0new.txt"), "").unwrap();
    assert!(pump_until(WAIT, || rows(list) == ["0new.txt", "a.txt", "b.txt", "c.txt"]), "{:?}", rows(list));
    assert_eq!(selected(list), ["c.txt"]);

    std::fs::remove_file(t.0.join("a.txt")).unwrap();
    std::fs::rename(t.0.join("b.txt"), t.0.join("z.txt")).unwrap();
    assert!(pump_until(WAIT, || rows(list) == ["0new.txt", "c.txt", "z.txt"]), "{:?}", rows(list));
    assert_eq!(selected(list), ["c.txt"]);
    assert!(status_text(hwnd).starts_with("3 items    1 selected, "), "{}", status_text(hwnd));
    // Free space follows the rows.
    assert!(pump_until(WAIT, || status_text(hwnd).ends_with(" free")), "{}", status_text(hwnd));
    close(hwnd);
}

#[test]
fn a_burst_of_new_files_all_arrives() {
    let t = TempDir::new("burst");
    let hwnd = open(&t.0);
    let list = list_of(hwnd);
    assert!(pump_until(WAIT, || status_text(hwnd).starts_with("0 items")));
    pump_until(Duration::from_millis(300), || false);
    let dir = t.0.clone();
    let writer = std::thread::spawn(move || {
        for i in 0..1000 {
            std::fs::write(dir.join(format!("f{i:04}")), "").unwrap();
        }
    });
    assert!(pump_until(Duration::from_secs(10), || item_count(list) == 1000), "{}", item_count(list));
    writer.join().unwrap();
    close(hwnd);
}

#[test]
fn deleting_the_open_folder_moves_to_its_parent() {
    let t = TempDir::new("vanish");
    let doomed = t.0.join("doomed").join("deeper");
    std::fs::create_dir_all(&doomed).unwrap();
    std::fs::write(t.0.join("keep.txt"), "").unwrap();
    let hwnd = open(&doomed);
    let list = list_of(hwnd);
    assert!(pump_until(WAIT, || status_text(hwnd).starts_with("0 items")));
    pump_until(Duration::from_millis(300), || false);

    std::fs::remove_dir_all(t.0.join("doomed")).expect("watching must not block deletion");
    assert!(pump_until(WAIT, || rows(list) == ["keep.txt"]), "{:?} / {}", rows(list), status_text(hwnd));
    close(hwnd);
}

#[test]
fn drive_changes_rebuild_the_drive_list_safely() {
    let t = TempDir::new("drives");
    let hwnd = open(&t.0);
    let tree = tree_of(hwnd);
    let pc = tv_children(tree, 0).into_iter().find(|(t, _)| t == "This PC").unwrap().1;
    let before = tv_children(tree, pc);
    // Start loading C:'s children, then pull the drive list out from under it.
    let c = system_drive_node(tree);
    unsafe { SendMessageW(tree, TVM_EXPAND, Some(WPARAM(TVE_EXPAND.0 as usize)), Some(LPARAM(c))) };
    let vol = DEV_BROADCAST_VOLUME {
        dbcv_size: size_of::<DEV_BROADCAST_VOLUME>() as u32,
        dbcv_devicetype: DBT_DEVTYP_VOLUME.0,
        ..Default::default()
    };
    unsafe {
        SendMessageW(
            hwnd,
            WM_DEVICECHANGE,
            Some(WPARAM(DBT_DEVICEARRIVAL as usize)),
            Some(LPARAM(&vol as *const _ as isize)),
        )
    };
    pump_until(Duration::from_millis(500), || false); // the old C: node's children arrive late and are dropped
    let after = tv_children(tree, pc);
    assert_eq!(before.len(), after.len());
    assert_ne!(before[0].1, after[0].1, "drive items were rebuilt");
    close(hwnd);
}

// ---- file operations ----

/// The clipboard is shared by the whole machine: one test at a time, and put back what was there.
static CLIPBOARD: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn command(main: HWND, id: usize) {
    unsafe { SendMessageW(main, WM_COMMAND, Some(WPARAM(id)), Some(LPARAM(0))) };
}

fn edit_control(list: HWND) -> HWND {
    HWND(unsafe { SendMessageW(list, LVM_GETEDITCONTROL, None, None) }.0 as _)
}

fn clipboard_text() -> Option<String> {
    kestrel::clip::get_text()
}

#[test]
fn f2_renames_in_place_and_rejects_bad_names() {
    let _desktop = desktop();
    let t = TempDir::new("rename");
    std::fs::write(t.0.join("report.txt"), "").unwrap();
    let hwnd = open(&t.0);
    let list = list_of(hwnd);
    assert!(pump_until(WAIT, || rows(list) == ["report.txt"]));
    // The list only commits an in-place rename in a visible window.
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
    }
    select_row(list, 0);
    unsafe { SetFocus(Some(list)) }.unwrap();

    key(list, VK_F2);
    assert!(pump_until(WAIT, || !edit_control(list).is_invalid()), "no rename box");
    let edit = edit_control(list);
    let (mut from, mut to) = (0u32, 0u32);
    unsafe {
        SendMessageW(
            edit,
            EM_GETSEL,
            Some(WPARAM(&mut from as *mut _ as usize)),
            Some(LPARAM(&mut to as *mut _ as isize)),
        )
    };
    assert_eq!((from, to), (0, 6), "only \"report\" is selected");
    type_into(edit, "bad:name.txt");
    key(edit, VK_RETURN);
    assert!(
        pump_until(WAIT, || status_text(hwnd).starts_with("A name can't contain")),
        "{}",
        status_text(hwnd)
    );
    assert!(t.0.join("report.txt").exists());

    key(list, VK_F2);
    assert!(pump_until(WAIT, || !edit_control(list).is_invalid()));
    type_into(edit_control(list), "final.md");
    key(edit_control(list), VK_RETURN);
    assert!(pump_until(WAIT, || rows(list) == ["final.md"]), "{:?}", rows(list));
    assert_eq!(selected(list), ["final.md"]);
    assert!(t.0.join("final.md").exists() && !t.0.join("report.txt").exists());
    close(hwnd);
}

#[test]
fn a_zip_opens_as_a_folder_and_up_leaves_it() {
    let t = TempDir::new("zip");
    std::fs::create_dir(t.0.join("src")).unwrap();
    std::fs::write(t.0.join("src").join("inside.txt"), "x").unwrap();
    let made = std::process::Command::new("powershell")
        .args(["-NoProfile", "-Command", "Compress-Archive -Path $env:FEP_SRC -DestinationPath $env:FEP_ZIP"])
        .env("FEP_SRC", t.0.join("src").join("*"))
        .env("FEP_ZIP", t.0.join("pack.zip"))
        .status()
        .unwrap();
    assert!(made.success());
    std::fs::remove_dir_all(t.0.join("src")).unwrap();
    let hwnd = open(&t.0);
    let list = list_of(hwnd);
    assert!(pump_until(WAIT, || rows(list) == ["pack.zip"]));
    activate(hwnd, list, 0);
    assert!(pump_until(WAIT, || rows(list) == ["inside.txt"]), "{:?} / {}", rows(list), status_text(hwnd));
    assert!(status_text(hwnd).starts_with("1 item"), "{}", status_text(hwnd));
    alt_key(list, VK_UP);
    assert!(pump_until(WAIT, || rows(list) == ["pack.zip"]), "{:?}", rows(list));
    close(hwnd);
}

#[test]
fn unlabeled_controls_have_screen_reader_names() {
    use windows::Win32::UI::Accessibility::{AccessibleObjectFromWindow, IAccessible};
    use windows::core::Interface;
    let t = TempDir::new("a11y");
    let hwnd = open(&t.0); // returns after late init has run
    let name = |control: HWND| unsafe {
        let mut object = std::ptr::null_mut();
        AccessibleObjectFromWindow(control, OBJID_CLIENT.0 as u32, &IAccessible::IID, &mut object).unwrap();
        let object = IAccessible::from_raw(object);
        object.get_accName(&windows::Win32::System::Variant::VARIANT::from(0i32)).unwrap().to_string()
    };
    assert_eq!(name(find(hwnd, w!("Edit"))), "Address");
    assert_eq!(name(list_of(hwnd)), "Files");
    assert_eq!(name(tree_of(hwnd)), "Folders");
    close(hwnd);
}

#[test]
fn calculate_folder_sizes_fills_the_size_column() {
    let t = TempDir::new("sizes");
    std::fs::create_dir_all(t.0.join("sub").join("deep")).unwrap();
    std::fs::write(t.0.join("sub").join("deep").join("big.bin"), vec![0u8; 5000]).unwrap();
    let hwnd = open(&t.0);
    let list = list_of(hwnd);
    assert!(pump_until(WAIT, || rows(list) == ["sub"]));
    assert_eq!(cell(list, 0, 3), "", "folders have no size until asked");
    command(hwnd, ui::toolbar::FOLDER_SIZES);
    assert!(pump_until(WAIT, || cell(list, 0, 3) == kestrel::format::size(5000)), "{:?}", cell(list, 0, 3));
    assert!(status_text(hwnd).starts_with("Folder sizes calculated (1)"), "{}", status_text(hwnd));
    close(hwnd);
}

#[test]
fn f2_on_several_items_renames_them_together_with_one_undo() {
    let _desktop = desktop();
    let t = TempDir::new("batch");
    for name in ["IMG_1.jpg", "IMG_2.jpg"] {
        std::fs::write(t.0.join(name), "").unwrap();
    }
    let hwnd = open(&t.0);
    let list = list_of(hwnd);
    assert!(pump_until(WAIT, || rows(list) == ["IMG_1.jpg", "IMG_2.jpg"]));
    select_row(list, 0);
    select_row(list, 1);
    command(hwnd, ui::CMD_RENAME);
    let dialog = unsafe { FindWindowW(w!("KestrelRename"), None) }.expect("rename window");
    let field = |id: i32| unsafe { GetDlgItem(Some(dialog), id) }.unwrap();
    type_into(field(10), "IMG_");
    type_into(field(11), "Trip ");
    let preview = {
        let mut buf = [0u16; 512];
        let n = unsafe { GetWindowTextW(field(12), &mut buf) };
        String::from_utf16_lossy(&buf[..n as usize])
    };
    assert!(preview.contains("IMG_2.jpg  →  Trip 2.jpg"), "{preview}");
    unsafe { SendMessageW(dialog, WM_COMMAND, Some(WPARAM(IDOK.0 as usize)), None) };
    assert!(pump_until(WAIT, || rows(list) == ["Trip 1.jpg", "Trip 2.jpg"]), "{:?}", rows(list));
    assert!(pump_until(WAIT, || ui::running_operations() == 0));
    ctrl_key(list, VK_Z, false);
    assert!(pump_until(WAIT, || rows(list) == ["IMG_1.jpg", "IMG_2.jpg"]), "{:?}", rows(list));
    assert!(pump_until(WAIT, || ui::running_operations() == 0));
    close(hwnd);
}

#[test]
fn ctrl_z_brings_back_a_recycled_file() {
    let _desktop = desktop();
    let t = TempDir::new("undo");
    std::fs::write(t.0.join("x.txt"), "x").unwrap();
    let hwnd = open(&t.0);
    let list = list_of(hwnd);
    assert!(pump_until(WAIT, || rows(list) == ["x.txt"]));
    select_row(list, 0);
    command(hwnd, ui::CMD_DELETE);
    assert!(pump_until(WAIT, || rows(list).is_empty() && ui::running_operations() == 0));
    ctrl_key(list, VK_Z, false);
    assert!(pump_until(WAIT, || rows(list) == ["x.txt"]), "{}", status_text(hwnd));
    assert!(pump_until(WAIT, || ui::running_operations() == 0));
    close(hwnd);
}

#[test]
fn new_folder_appears_selected_and_ready_to_rename() {
    let t = TempDir::new("newdir");
    std::fs::write(t.0.join("x.txt"), "").unwrap();
    let hwnd = open(&t.0);
    let list = list_of(hwnd);
    assert!(pump_until(WAIT, || rows(list) == ["x.txt"]));
    command(hwnd, ui::CMD_NEW_FOLDER);
    assert!(pump_until(WAIT, || rows(list) == ["New folder", "x.txt"]), "{:?}", rows(list));
    assert!(t.0.join("New folder").is_dir());
    // The watcher may show the folder a moment before the operation reports back.
    assert!(pump_until(WAIT, || selected(list) == ["New folder"]), "{:?}", selected(list));
    assert!(pump_until(WAIT, || !edit_control(list).is_invalid()), "rename box not opened");
    close(hwnd);
}

#[test]
fn copy_and_cut_then_paste_into_another_folder() {
    let _lock = CLIPBOARD.lock().unwrap_or_else(|e| e.into_inner());
    let saved = clipboard_text();
    let t = TempDir::new("paste");
    std::fs::create_dir(t.0.join("sub")).unwrap();
    std::fs::write(t.0.join("a.txt"), "A").unwrap();
    std::fs::write(t.0.join("b.txt"), "B").unwrap();
    let hwnd = open(&t.0);
    let list = list_of(hwnd);
    assert!(pump_until(WAIT, || rows(list) == ["sub", "a.txt", "b.txt"]));

    select_row(list, 1);
    command(hwnd, ui::CMD_COPY);
    activate(hwnd, list, 0);
    assert!(pump_until(WAIT, || status_text(hwnd).starts_with("0 items")));
    command(hwnd, ui::CMD_PASTE);
    assert!(pump_until(WAIT, || rows(list) == ["a.txt"]), "{:?} / {}", rows(list), status_text(hwnd));
    assert!(t.0.join("a.txt").exists(), "copy keeps the original");

    key(list, VK_BACK);
    assert!(pump_until(WAIT, || rows(list) == ["sub", "a.txt", "b.txt"]));
    for r in 0..3 {
        let item = LVITEMW { stateMask: LIST_VIEW_ITEM_STATE_FLAGS(LVIS_SELECTED.0), ..Default::default() };
        unsafe {
            SendMessageW(list, LVM_SETITEMSTATE, Some(WPARAM(r)), Some(LPARAM(&item as *const _ as isize)))
        };
    }
    select_row(list, 2);
    command(hwnd, ui::CMD_CUT);
    activate(hwnd, list, 0);
    assert!(pump_until(WAIT, || rows(list) == ["a.txt"]));
    command(hwnd, ui::CMD_PASTE);
    assert!(pump_until(WAIT, || rows(list) == ["a.txt", "b.txt"]), "{:?}", rows(list));
    assert!(!t.0.join("b.txt").exists(), "cut moves the original");
    close(hwnd);
    if let Some(text) = saved {
        restore_text(&text);
    }
}

#[test]
fn copy_as_path_puts_quoted_paths_on_the_clipboard() {
    let _lock = CLIPBOARD.lock().unwrap_or_else(|e| e.into_inner());
    let saved = clipboard_text();
    let t = TempDir::new("path");
    std::fs::write(t.0.join("one.txt"), "").unwrap();
    let hwnd = open(&t.0);
    let list = list_of(hwnd);
    assert!(pump_until(WAIT, || rows(list) == ["one.txt"]));
    select_row(list, 0);
    command(hwnd, ui::CMD_COPY_PATH);
    assert_eq!(clipboard_text(), Some(format!("\"{}\"", t.0.join("one.txt").display())));
    close(hwnd);
    if let Some(text) = saved {
        restore_text(&text);
    }
}

fn restore_text(text: &str) {
    let owner = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("STATIC"),
            None,
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            None,
            None,
        )
    }
    .unwrap();
    let _ = kestrel::clip::set_text(owner, text);
    unsafe { DestroyWindow(owner) }.unwrap();
}

// ---- settings and startup ----

#[test]
fn settings_shape_the_window_and_are_captured_on_close() {
    use kestrel::settings::Settings;
    use kestrel::sort::{Sort, SortKey};
    let t = TempDir::new("settings");
    std::fs::write(t.0.join("big.txt"), "x".repeat(5000)).unwrap();
    std::fs::write(t.0.join("small.txt"), "x").unwrap();
    let hidden = t.0.join("hidden.txt");
    std::fs::write(&hidden, "").unwrap();
    unsafe { SetFileAttributesW(&HSTRING::from(hidden.as_os_str()), FILE_ATTRIBUTE_HIDDEN) }.unwrap();
    let s = Settings {
        // Date created hidden, Attributes shown.
        columns: vec![210, 111, 112, 113, 0, 90],
        sort: Sort { key: SortKey::Size, descending: true },
        show_hidden: true,
        split: Some(300),
        ..Default::default()
    };
    ui::init_process().unwrap();
    let hwnd = ui::create_main_window(&t.0, &s).unwrap();
    let list = list_of(hwnd);
    assert!(pump_until(WAIT, || rows(list) == ["big.txt", "small.txt", "hidden.txt"]), "{:?}", rows(list));
    let width = |c: usize| unsafe { SendMessageW(list, LVM_GETCOLUMNWIDTH, Some(WPARAM(c)), None) }.0;
    assert_eq!((width(0), width(4), width(5)), (210, 0, 90));
    assert!(cell(list, 2, 5).contains('H'), "{}", cell(list, 2, 5));
    assert!(!cell(list, 0, 4).is_empty(), "created date filled in");
    let mut r = windows::Win32::Foundation::RECT::default();
    unsafe { GetWindowRect(tree_of(hwnd), &mut r) }.unwrap();
    assert_eq!(r.right - r.left, 300);

    close(hwnd);
    let saved = ui::take_final_settings().expect("captured on close");
    assert_eq!((saved.sort, saved.show_hidden, saved.split), (s.sort, true, Some(300)));
    assert_eq!(saved.columns, s.columns);
    assert_eq!(saved.last_folder.as_deref(), Some(t.0.as_path()));
    assert!(saved.window.is_some_and(|(_, _, w, h)| w > 0 && h > 0));
}

#[test]
fn preferences_are_captured_on_close() {
    let t = TempDir::new("prefs-captured");
    let before = kestrel::prefs::get();
    let hwnd = open(&t.0);
    let changed = kestrel::prefs::Prefs { accent: 3, show_extensions: !before.show_extensions, ..before };
    kestrel::prefs::set(changed);
    close(hwnd);
    kestrel::prefs::set(before);
    assert_eq!(ui::take_final_settings().expect("captured on close").prefs, changed);
}

#[test]
fn a_start_folder_that_is_gone_falls_back_to_the_user_folder() {
    let t = TempDir::new("gone");
    let hwnd = open(&t.0.join("deleted since last time"));
    let edit = find(hwnd, w!("Edit"));
    let home = std::env::var("USERPROFILE").unwrap();
    let text = || {
        let mut buf = [0u16; 512];
        let n = unsafe { GetWindowTextW(edit, &mut buf) };
        String::from_utf16_lossy(&buf[..n as usize])
    };
    assert!(pump_until(WAIT, || text().eq_ignore_ascii_case(&home)), "{} / {}", text(), status_text(hwnd));
    close(hwnd);
}

// ---- drag and drop ----

#[test]
fn dropping_files_copies_onto_folders_and_moves_into_the_open_folder() {
    use kestrel::dnd;
    use windows::Win32::Foundation::{POINT, POINTL};
    use windows::Win32::System::Ole::DROPEFFECT;
    use windows::Win32::System::SystemServices::MODIFIERKEYS_FLAGS;
    const MK_LBUTTON: u32 = 1;

    let t = TempDir::new("drop");
    let elsewhere = TempDir::new("drop-src");
    std::fs::create_dir(t.0.join("dest")).unwrap();
    std::fs::write(elsewhere.0.join("a.txt"), "A").unwrap();
    std::fs::write(elsewhere.0.join("b.txt"), "B").unwrap();
    let hwnd = open(&t.0);
    let list = list_of(hwnd);
    assert!(pump_until(WAIT, || rows(list) == ["dest"]));
    let target = ui::drop_target().expect("list accepts drops");
    let screen = |x: i32, y: i32| {
        let mut p = POINT { x, y };
        unsafe { windows::Win32::Graphics::Gdi::ClientToScreen(list, &mut p) }.unwrap();
        POINTL { x: p.x, y: p.y }
    };
    let mut r = windows::Win32::Foundation::RECT { left: LVIR_BOUNDS as i32, ..Default::default() };
    unsafe { SendMessageW(list, LVM_GETITEMRECT, Some(WPARAM(0)), Some(LPARAM(&mut r as *mut _ as isize))) };
    let on_dest = screen(r.left + 20, (r.top + r.bottom) / 2);
    let below_rows = screen(r.left + 20, r.bottom + 200);
    let highlighted = || {
        let s = unsafe {
            SendMessageW(list, LVM_GETITEMSTATE, Some(WPARAM(0)), Some(LPARAM(LVIS_DROPHILITED.0 as isize)))
        };
        s.0 as u32 & LVIS_DROPHILITED.0 != 0
    };

    // Ctrl-drag a.txt onto the "dest" row: copy into dest.
    let data = dnd::data_object(&[elsewhere.0.join("a.txt")]).unwrap();
    let keys = MODIFIERKEYS_FLAGS(MK_LBUTTON | dnd::MK_CONTROL);
    let mut effect = DROPEFFECT(dnd::COPY | dnd::MOVE);
    unsafe { target.DragEnter(&data, keys, on_dest, &mut effect) }.unwrap();
    assert_eq!(effect.0, dnd::COPY);
    assert!(highlighted(), "destination folder row is highlighted");
    let mut effect = DROPEFFECT(dnd::COPY | dnd::MOVE);
    unsafe { target.Drop(&data, keys, on_dest, &mut effect) }.unwrap();
    assert_eq!(effect.0, dnd::COPY);
    assert!(!highlighted());
    assert!(pump_until(WAIT, || t.0.join("dest").join("a.txt").exists()));
    assert!(elsewhere.0.join("a.txt").exists(), "copy keeps the source");

    // Shift-drag b.txt onto empty space: move into the open folder; the source is told "none".
    let data = dnd::data_object(&[elsewhere.0.join("b.txt")]).unwrap();
    let keys = MODIFIERKEYS_FLAGS(MK_LBUTTON | dnd::MK_SHIFT);
    let mut effect = DROPEFFECT(dnd::COPY | dnd::MOVE);
    unsafe { target.DragEnter(&data, keys, below_rows, &mut effect) }.unwrap();
    assert_eq!(effect.0, dnd::MOVE);
    let mut effect = DROPEFFECT(dnd::COPY | dnd::MOVE);
    unsafe { target.Drop(&data, keys, below_rows, &mut effect) }.unwrap();
    assert_eq!(effect.0, dnd::NONE, "we move it ourselves; the source must not delete anything");
    assert!(pump_until(WAIT, || rows(list) == ["dest", "b.txt"]), "{:?}", rows(list));
    assert!(!elsewhere.0.join("b.txt").exists());

    // Dropping a file back into the folder it's in does nothing.
    let data = dnd::data_object(&[t.0.join("b.txt")]).unwrap();
    let mut effect = DROPEFFECT(dnd::COPY | dnd::MOVE);
    unsafe { target.DragEnter(&data, MODIFIERKEYS_FLAGS(MK_LBUTTON), below_rows, &mut effect) }.unwrap();
    assert_eq!(effect.0, dnd::NONE);
    unsafe { target.DragLeave() }.unwrap();
    close(hwnd);
}

// ---- full shell menu ----

#[test]
fn the_shell_menu_helper_runs_in_its_own_process() {
    let t = TempDir::new("shellmenu");
    std::fs::write(t.0.join("x.txt"), "").unwrap();
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_kestrel"))
        .args([kestrel::shellmenu::LIST_FLAG.as_ref(), t.0.join("x.txt").as_os_str()])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let items = String::from_utf8_lossy(&out.stdout);
    assert!(items.lines().count() >= 3, "{items}");
}

// ---- filter and search ----

#[test]
fn typing_in_the_filter_narrows_and_enter_searches_subfolders() {
    let t = TempDir::new("filter");
    std::fs::create_dir_all(t.0.join("deep").join("er")).unwrap();
    std::fs::write(t.0.join("apple.txt"), "").unwrap();
    std::fs::write(t.0.join("banana.txt"), "").unwrap();
    std::fs::write(t.0.join("deep").join("er").join("pineapple.md"), "").unwrap();
    let hwnd = open(&t.0);
    let list = list_of(hwnd);
    assert!(pump_until(WAIT, || rows(list) == ["deep", "apple.txt", "banana.txt"]));
    // The second Edit control is the filter box (the first is the address bar).
    let address = find(hwnd, w!("Edit"));
    let filter = unsafe { FindWindowExW(Some(hwnd), Some(address), w!("Edit"), None) }.unwrap();

    type_into(filter, "APP");
    assert!(pump_until(WAIT, || rows(list) == ["apple.txt"]), "{:?}", rows(list));
    assert!(status_text(hwnd).starts_with("1 of 3 items"), "{}", status_text(hwnd));

    key(filter, VK_RETURN);
    assert!(pump_until(WAIT, || rows(list).len() == 2), "{:?} / {}", rows(list), status_text(hwnd));
    let mut found = rows(list);
    found.sort();
    assert_eq!(found, ["apple.txt", r"deep\er\pineapple.md"]);
    assert!(status_text(hwnd).contains("results for \"APP\""), "{}", status_text(hwnd));

    alt_key(list, VK_LEFT);
    assert!(pump_until(WAIT, || rows(list) == ["deep", "apple.txt", "banana.txt"]), "{:?}", rows(list));
    close(hwnd);
}

// ---- tabs ----

/// Sends `vk` with Ctrl held, the way GetKeyState will see it.
fn ctrl_key(to: HWND, vk: VIRTUAL_KEY, shift: bool) {
    unsafe {
        let mut keys = [0u8; 256];
        GetKeyboardState(&mut keys).unwrap();
        keys[VK_CONTROL.0 as usize] = 0x80;
        if shift {
            keys[VK_SHIFT.0 as usize] = 0x80;
        }
        SetKeyboardState(&keys).unwrap();
        // Not through the queue, and released before pumping: real typing that reaches the test
        // window meanwhile would combine with the keys held (a "w" closed the tab as Ctrl+W).
        let msg = MSG { hwnd: to, message: WM_KEYDOWN, wParam: WPARAM(vk.0 as usize), ..Default::default() };
        if !ui::translate(&msg) {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        keys[VK_CONTROL.0 as usize] = 0;
        keys[VK_SHIFT.0 as usize] = 0;
        SetKeyboardState(&keys).unwrap();
        pump_until(Duration::from_millis(50), || false);
    }
}

/// Sends the NM_CLICK a ListView sends its parent when row `row` is clicked.
fn click_row(main: HWND, list: HWND, row: i32) {
    notify(main, NMITEMACTIVATE { hdr: hdr(list, NM_CLICK), iItem: row, ..Default::default() });
}

fn tab_labels(main: HWND) -> Vec<String> {
    let strip = find(main, w!("SysTabControl32"));
    let n = unsafe { SendMessageW(strip, TCM_GETITEMCOUNT, None, None) }.0 as usize;
    (0..n)
        .map(|i| {
            let mut buf = [0u16; 260];
            let mut item = TCITEMW {
                mask: TCIF_TEXT,
                pszText: PWSTR(buf.as_mut_ptr()),
                cchTextMax: buf.len() as i32,
                ..Default::default()
            };
            unsafe {
                SendMessageW(strip, TCM_GETITEMW, Some(WPARAM(i)), Some(LPARAM(&mut item as *mut _ as isize)))
            };
            let len = buf.iter().position(|&c| c == 0).unwrap_or(0);
            String::from_utf16_lossy(&buf[..len])
        })
        .collect()
}

#[test]
fn tabs_keep_their_own_folders() {
    let t = TempDir::new("tabs");
    std::fs::create_dir(t.0.join("sub")).unwrap();
    std::fs::write(t.0.join("sub").join("inner.txt"), "").unwrap();
    std::fs::write(t.0.join("a.txt"), "").unwrap();
    let hwnd = open(&t.0);
    let list = list_of(hwnd);
    let root_rows = ["sub", "a.txt"];
    assert!(pump_until(WAIT, || rows(ui::active_list().unwrap()) == root_rows));
    let root_name = format!(
        "{} · {}",
        t.0.file_name().unwrap().to_string_lossy(),
        t.0.parent().unwrap().file_name().unwrap().to_string_lossy()
    );
    let sub_name = format!("sub · {}", t.0.file_name().unwrap().to_string_lossy());
    assert_eq!(tab_labels(hwnd), std::slice::from_ref(&root_name));

    ctrl_key(list, VK_K, true);
    assert!(
        pump_until(WAIT, || tab_labels(hwnd).len() == 2 && rows(ui::active_list().unwrap()) == root_rows),
        "{:?}",
        tab_labels(hwnd)
    );
    let list = ui::active_list().unwrap();
    activate(hwnd, list, 0);
    assert!(
        pump_until(WAIT, || rows(ui::active_list().unwrap()) == ["inner.txt"]),
        "{:?}",
        rows(ui::active_list().unwrap())
    );
    assert_eq!(tab_labels(hwnd), [root_name.clone(), sub_name]);

    ctrl_key(ui::active_list().unwrap(), VK_TAB, false);
    assert!(
        pump_until(WAIT, || rows(ui::active_list().unwrap()) == root_rows),
        "{:?}",
        rows(ui::active_list().unwrap())
    );
    ctrl_key(ui::active_list().unwrap(), VK_TAB, true);
    assert!(
        pump_until(WAIT, || rows(ui::active_list().unwrap()) == ["inner.txt"]),
        "{:?}",
        rows(ui::active_list().unwrap())
    );

    ctrl_key(ui::active_list().unwrap(), VK_W, false);
    assert!(
        pump_until(WAIT, || tab_labels(hwnd).len() == 1 && rows(ui::active_list().unwrap()) == root_rows),
        "{:?}",
        rows(ui::active_list().unwrap())
    );
    ctrl_key(ui::active_list().unwrap(), VK_W, false); // the last tab stays
    assert_eq!(tab_labels(hwnd).len(), 1);
    close(hwnd);
}

#[test]
fn middle_click_closes_the_tab_under_the_cursor() {
    let t = TempDir::new("middle");
    std::fs::create_dir(t.0.join("sub")).unwrap();
    let hwnd = open(&t.0);
    assert!(pump_until(WAIT, || rows(ui::active_list().unwrap()) == ["sub"]));
    ctrl_key(ui::active_list().unwrap(), VK_K, true);
    assert!(pump_until(WAIT, || tab_labels(hwnd).len() == 2));
    activate(hwnd, ui::active_list().unwrap(), 0);
    assert!(pump_until(WAIT, || tab_labels(hwnd)
        .get(1)
        .is_some_and(|l| l == &format!("sub · {}", t.0.file_name().unwrap().to_string_lossy()))));
    // Middle-click the first (inactive) tab.
    let strip = find(hwnd, w!("SysTabControl32"));
    let mut r = windows::Win32::Foundation::RECT::default();
    unsafe {
        SendMessageW(strip, TCM_GETITEMRECT, Some(WPARAM(0)), Some(LPARAM(&mut r as *mut _ as isize)));
        let at = ((((r.top + r.bottom) / 2) << 16) | ((r.left + r.right) / 2)) as isize;
        SendMessageW(strip, WM_MBUTTONUP, None, Some(LPARAM(at)));
    }
    assert!(
        pump_until(WAIT, || tab_labels(hwnd)
            == [format!("sub · {}", t.0.file_name().unwrap().to_string_lossy())]),
        "{:?}",
        tab_labels(hwnd)
    );
    close(hwnd);
}

/// Client point `(x, y)` of `hwnd` as a mouse message's LPARAM.
fn at(x: i32, y: i32) -> LPARAM {
    LPARAM((((y & 0xFFFF) << 16) | (x & 0xFFFF)) as isize)
}

/// Tab `i`'s rectangle in the strip, as the strip draws it.
fn tab_rect(strip: HWND, i: usize) -> windows::Win32::Foundation::RECT {
    let mut r = windows::Win32::Foundation::RECT::default();
    let mut client = r;
    let px = |n: i32| n * unsafe { windows::Win32::UI::HiDpi::GetDpiForWindow(strip) } as i32 / 96;
    unsafe {
        SendMessageW(strip, TCM_GETITEMRECT, Some(WPARAM(i)), Some(LPARAM(&mut r as *mut _ as isize)));
        GetClientRect(strip, &mut client).unwrap();
    }
    r.top = client.top + px(4);
    r.bottom = client.bottom;
    r
}

#[test]
fn tabs_close_from_their_button_and_reorder_by_dragging() {
    let t = TempDir::new("tab-mouse");
    for name in ["a", "b", "c"] {
        std::fs::create_dir(t.0.join(name)).unwrap();
    }
    let hwnd = open(&t.0.join("a"));
    for name in ["b", "c"] {
        ctrl_key(ui::active_list().unwrap(), VK_T, false);
        navigate_to(hwnd, &t.0.join(name));
        assert!(pump_until(WAIT, || ui_dir(hwnd).ends_with(name)));
    }
    let names =
        || tab_labels(hwnd).iter().map(|l| l.split(" · ").next().unwrap().to_string()).collect::<Vec<_>>();
    assert!(pump_until(WAIT, || names() == ["a", "b", "c"]), "{:?}", names());
    let strip = find(hwnd, w!("SysTabControl32"));
    let px = |n: i32| n * unsafe { windows::Win32::UI::HiDpi::GetDpiForWindow(strip) } as i32 / 96;
    let middle = |i: usize| {
        let r = tab_rect(strip, i);
        (r.left + px(12), (r.top + r.bottom) / 2)
    };
    // Drag the first tab past the last.
    let (x0, y) = middle(0);
    let (x2, _) = middle(2);
    unsafe {
        SendMessageW(
            strip,
            WM_LBUTTONDOWN,
            Some(WPARAM(windows::Win32::System::SystemServices::MK_LBUTTON.0 as usize)),
            Some(at(x0, y)),
        );
        SendMessageW(
            strip,
            WM_MOUSEMOVE,
            Some(WPARAM(windows::Win32::System::SystemServices::MK_LBUTTON.0 as usize)),
            Some(at(x0 + px(20), y)),
        );
        SendMessageW(
            strip,
            WM_MOUSEMOVE,
            Some(WPARAM(windows::Win32::System::SystemServices::MK_LBUTTON.0 as usize)),
            Some(at(x2, y)),
        );
        SendMessageW(strip, WM_LBUTTONUP, None, Some(at(x2, y)));
    }
    assert_eq!(names(), ["b", "c", "a"]);
    assert!(pump_until(WAIT, || ui_dir(hwnd).ends_with("a")), "the dragged tab is active");
    // The active tab's close button closes it.
    let r = tab_rect(strip, 2);
    let x_button = (r.right - px(8) - px(8), (r.top + r.bottom) / 2);
    unsafe {
        SendMessageW(strip, WM_MOUSEMOVE, None, Some(at(x_button.0, x_button.1)));
        SendMessageW(
            strip,
            WM_LBUTTONDOWN,
            Some(WPARAM(windows::Win32::System::SystemServices::MK_LBUTTON.0 as usize)),
            Some(at(x_button.0, x_button.1)),
        );
        SendMessageW(strip, WM_LBUTTONUP, None, Some(at(x_button.0, x_button.1)));
    }
    assert!(pump_until(WAIT, || names() == ["b", "c"]), "{:?}", names());
    close(hwnd);
}

#[test]
fn a_full_strip_keeps_new_tab_and_all_tabs_beside_it() {
    let t = TempDir::new("tab-overflow");
    let hwnd = open(&t.0);
    let strip = find(hwnd, w!("SysTabControl32"));
    let plus = unsafe { GetDlgItem(Some(hwnd), 240) }.unwrap(); // tabbar::NEW_TAB
    let all = unsafe { GetDlgItem(Some(hwnd), ui::toolbar::TAB_LIST as i32) }.unwrap();
    let rect = |h: HWND| {
        let mut r = windows::Win32::Foundation::RECT::default();
        unsafe { GetWindowRect(h, &mut r) }.unwrap();
        r
    };
    assert!(rect(plus).right <= rect(strip).right, "with one tab, + follows it");
    for _ in 0..20 {
        unsafe { SendMessageW(plus, BM_CLICK, None, None) };
    }
    assert!(pump_until(WAIT, || tab_labels(hwnd).len() == 21));
    let visible = |h: HWND| unsafe { GetWindowLongPtrW(h, GWL_STYLE) } as u32 & WS_VISIBLE.0 != 0;
    assert!(visible(plus) && visible(all));
    assert!(rect(plus).left >= rect(strip).right, "+ moved right of the full strip");
    assert!(rect(all).left >= rect(plus).right);
    close(hwnd);
}

#[test]
fn plus_button_and_ctrl_shift_k_open_tabs() {
    let t = TempDir::new("plus");
    std::fs::create_dir(t.0.join("sub")).unwrap();
    let hwnd = open(&t.0);
    assert!(pump_until(WAIT, || rows(ui::active_list().unwrap()) == ["sub"]));
    let plus = unsafe { GetDlgItem(Some(hwnd), 240) }.unwrap(); // tabbar::NEW_TAB
    // Shown right of the last tab (the test window itself stays hidden, so check the style).
    assert!(unsafe { GetWindowLongW(plus, GWL_STYLE) } as u32 & WS_VISIBLE.0 != 0);
    unsafe { SendMessageW(plus, BM_CLICK, None, None) };
    assert!(pump_until(WAIT, || tab_labels(hwnd).len() == 2));
    navigate_to(hwnd, &t.0.join("sub"));
    assert!(pump_until(WAIT, || tab_labels(hwnd)
        .get(1)
        .is_some_and(|l| l == &format!("sub · {}", t.0.file_name().unwrap().to_string_lossy()))));
    ctrl_key(ui::active_list().unwrap(), VK_K, true);
    assert!(
        pump_until(WAIT, || tab_labels(hwnd).len() == 3
            && tab_labels(hwnd)[2] == format!("sub · {}", t.0.file_name().unwrap().to_string_lossy())),
        "{:?}",
        tab_labels(hwnd)
    );
    close(hwnd);
}

// ---- dark mode ----

/// Brightness (0-255) of the window's pixel at client point (x, y), rendered off-screen.
fn pixel_luma(hwnd: HWND, x: i32, y: i32) -> u32 {
    use windows::Win32::Graphics::Gdi::*;
    use windows::Win32::Storage::Xps::{PRINT_WINDOW_FLAGS, PrintWindow};
    unsafe {
        let mut r = windows::Win32::Foundation::RECT::default();
        GetClientRect(hwnd, &mut r).unwrap();
        let screen = GetDC(None);
        let dc = CreateCompatibleDC(Some(screen));
        let bmp = CreateCompatibleBitmap(screen, r.right, r.bottom);
        let old = SelectObject(dc, HGDIOBJ(bmp.0));
        // PW_CLIENTONLY | PW_RENDERFULLCONTENT
        let _ = PrintWindow(hwnd, dc, PRINT_WINDOW_FLAGS(1 | 2));
        let c = GetPixel(dc, x, y).0;
        SelectObject(dc, old);
        let _ = DeleteObject(HGDIOBJ(bmp.0));
        let _ = DeleteDC(dc);
        ReleaseDC(None, screen);
        ((c & 0xFF) * 299 + ((c >> 8) & 0xFF) * 587 + ((c >> 16) & 0xFF) * 114) / 1000
    }
}

#[test]
fn dark_theme_colours_the_window_and_is_remembered() {
    let _desktop = desktop();
    use kestrel::settings::Settings;
    use kestrel::theme::ThemeChoice;
    use windows::Win32::Graphics::Dwm::{DWMWA_USE_IMMERSIVE_DARK_MODE, DwmGetWindowAttribute};
    let t = TempDir::new("dark");
    std::fs::write(t.0.join("x.txt"), "").unwrap();
    ui::init_process().unwrap();
    let hwnd =
        ui::create_main_window(&t.0, &Settings { theme: ThemeChoice::Dark, ..Default::default() }).unwrap();
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
    }
    let list = list_of(hwnd);
    assert!(pump_until(WAIT, || rows(list) == ["x.txt"]));
    assert_eq!(unsafe { SendMessageW(list, LVM_GETBKCOLOR, None, None) }.0, 0x00202020);
    let mut dark = windows::core::BOOL(0);
    unsafe { DwmGetWindowAttribute(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, &mut dark as *mut _ as *mut _, 4) }
        .unwrap();
    assert!(dark.as_bool(), "dark title bar");

    // The status bar and tab strip are painted by us in dark mode.
    let mut sr = windows::Win32::Foundation::RECT::default();
    let status = find(hwnd, w!("msctls_statusbar32"));
    unsafe { GetWindowRect(status, &mut sr) }.unwrap();
    let mut cr = windows::Win32::Foundation::RECT::default();
    unsafe { GetClientRect(hwnd, &mut cr) }.unwrap();
    let status_y = cr.bottom - (sr.bottom - sr.top) / 2;
    assert!(pixel_luma(hwnd, cr.right - 80, status_y) < 80, "status bar not dark");

    close(hwnd);
    assert_eq!(ui::take_final_settings().unwrap().theme, ThemeChoice::Dark);

    let hwnd =
        ui::create_main_window(&t.0, &Settings { theme: ThemeChoice::Light, ..Default::default() }).unwrap();
    let list = list_of(hwnd);
    assert_eq!(unsafe { SendMessageW(list, LVM_GETBKCOLOR, None, None) }.0, 0x00FFFFFF);
    close(hwnd);
}

// ---- preview pane ----

fn visible_text_in(pane: HWND) -> String {
    let mut child = unsafe { FindWindowExW(Some(pane), None, None, None) }.unwrap_or_default();
    while !child.is_invalid() {
        if unsafe { IsWindowVisible(child) }.as_bool() {
            let mut buf = vec![0u16; 4096];
            let n = unsafe { GetWindowTextW(child, &mut buf) };
            let text = String::from_utf16_lossy(&buf[..n as usize]);
            if !text.is_empty() {
                return text;
            }
        }
        child = unsafe { FindWindowExW(Some(pane), Some(child), None, None) }.unwrap_or_default();
    }
    String::new()
}

#[test]
fn preview_pane_shows_text_and_says_when_it_cannot() {
    let _desktop = desktop();
    let t = TempDir::new("preview");
    std::fs::write(t.0.join("notes.txt"), "hello preview\nline two").unwrap();
    std::fs::write(t.0.join("data.fepbin"), [0x4D, 0x5A, 0, 0, 1, 2]).unwrap();
    let hwnd = open(&t.0);
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
    }
    let list = list_of(hwnd);
    assert!(pump_until(WAIT, || rows(list) == ["data.fepbin", "notes.txt"]), "{:?}", rows(list));
    let pane = find(hwnd, w!("KestrelPreview"));
    assert!(!unsafe { IsWindowVisible(pane) }.as_bool());

    alt_key(list, VK_P);
    assert!(pump_until(WAIT, || unsafe { IsWindowVisible(pane) }.as_bool()), "Alt+P shows the pane");

    select_row(list, 1);
    assert!(
        pump_until(WAIT, || visible_text_in(pane) == "hello preview\r\nline two"),
        "{:?}",
        visible_text_in(pane)
    );

    let none = LVITEMW {
        stateMask: LIST_VIEW_ITEM_STATE_FLAGS(LVIS_SELECTED.0 | LVIS_FOCUSED.0),
        ..Default::default()
    };
    unsafe {
        SendMessageW(list, LVM_SETITEMSTATE, Some(WPARAM(1)), Some(LPARAM(&none as *const _ as isize)))
    };
    select_row(list, 0);
    assert!(
        pump_until(WAIT, || visible_text_in(pane) == "No preview available."),
        "{:?}",
        visible_text_in(pane)
    );

    alt_key(list, VK_P);
    assert!(pump_until(WAIT, || !unsafe { IsWindowVisible(pane) }.as_bool()));
    close(hwnd);
}

// ---- side-by-side windows ----

/// Top-level Kestrel windows whose title starts with `prefix`, other than `except`.
fn windows_titled(prefix: &str, except: HWND) -> Vec<HWND> {
    struct S {
        prefix: String,
        except: HWND,
        found: Vec<HWND>,
    }
    extern "system" fn each(h: HWND, lp: LPARAM) -> windows::core::BOOL {
        let s = unsafe { &mut *(lp.0 as *mut S) };
        let mut buf = [0u16; 512];
        let n = unsafe { GetWindowTextW(h, &mut buf) };
        let title = String::from_utf16_lossy(&buf[..n as usize]);
        if h != s.except && title.starts_with(&s.prefix) && title.ends_with("Kestrel") {
            s.found.push(h);
        }
        true.into()
    }
    let mut s = S { prefix: prefix.to_string(), except, found: Vec::new() };
    unsafe {
        let _ = EnumWindows(Some(each), LPARAM(&mut s as *mut S as isize));
    }
    s.found
}

#[test]
fn ctrl_n_opens_a_second_window_side_by_side() {
    let _desktop = desktop();
    let t = TempDir::new("twin");
    std::fs::write(t.0.join("x.txt"), "").unwrap();
    let hwnd = open(&t.0);
    let list = list_of(hwnd);
    assert!(pump_until(WAIT, || rows(list) == ["x.txt"]));
    ctrl_key(list, VK_N, false);
    let prefix = t.0.display().to_string();
    assert!(pump_until(WAIT, || windows_titled(&prefix, hwnd).len() == 1), "no second window");
    let twin = windows_titled(&prefix, hwnd)[0];
    let (mut a, mut b) =
        (windows::Win32::Foundation::RECT::default(), windows::Win32::Foundation::RECT::default());
    unsafe {
        GetWindowRect(hwnd, &mut a).unwrap();
        GetWindowRect(twin, &mut b).unwrap();
    }
    assert!(a.right <= b.left + 20, "side by side: {a:?} {b:?}");
    unsafe { PostMessageW(Some(twin), WM_CLOSE, WPARAM(0), LPARAM(0)) }.unwrap();
    ui::wait_for_other_windows(); // returns once the second window's thread has ended
    assert!(windows_titled(&prefix, hwnd).is_empty());
    close(hwnd);
}

// ---- network ----

#[test]
#[ignore = "requires localhost SMB access and a readable C$ administrative share"]
fn a_computer_lists_its_shares_and_up_returns_to_them() {
    let t = TempDir::new("net");
    let hwnd = open(&t.0);
    let list = list_of(hwnd);
    let edit = find(hwnd, w!("Edit"));
    unsafe { SetWindowTextW(edit, w!(r"\\localhost")) }.unwrap();
    key(edit, VK_RETURN);
    assert!(
        pump_until(WAIT, || status_text(hwnd).ends_with("items") && window_text_of(edit) == r"\\localhost"),
        "{} / {}",
        status_text(hwnd),
        window_text_of(edit)
    );
    // Only admin shares (C$, ...) exist here: they show with hidden items.
    ctrl_key(list, VK_H, false);
    assert!(pump_until(WAIT, || rows(list).iter().any(|r| r.eq_ignore_ascii_case("C$"))), "{:?}", rows(list));
    let c = rows(list).iter().position(|r| r.eq_ignore_ascii_case("C$")).unwrap();
    activate(hwnd, list, c as i32);
    assert!(
        pump_until(WAIT, || rows(list).iter().any(|r| r.eq_ignore_ascii_case("Windows"))),
        "{:?}",
        rows(list)
    );
    alt_key(list, VK_UP);
    assert!(pump_until(WAIT, || window_text_of(edit) == r"\\localhost"), "{}", window_text_of(edit));
    close(hwnd);
}

fn window_text_of(h: HWND) -> String {
    let mut buf = [0u16; 512];
    let n = unsafe { GetWindowTextW(h, &mut buf) };
    String::from_utf16_lossy(&buf[..n as usize])
}

#[test]
fn toolbar_commands_follow_selection_and_help_opens_with_f1() {
    let _desktop = desktop();
    let t = TempDir::new("toolbar");
    std::fs::write(t.0.join("one.txt"), "").unwrap();
    let hwnd = open(&t.0);
    let list = list_of(hwnd);
    assert!(pump_until(WAIT, || rows(list) == ["one.txt"]));
    let copy = unsafe { GetDlgItem(Some(hwnd), ui::CMD_COPY as i32) }.unwrap();
    assert!(!unsafe { IsWindowEnabled(copy) }.as_bool());
    command(hwnd, ui::CMD_SELECT_ALL);
    assert!(pump_until(WAIT, || unsafe { IsWindowEnabled(copy) }.as_bool()));
    key(list, VK_F1);
    let mut guide = HWND::default();
    assert!(pump_until(WAIT, || {
        guide = unsafe { FindWindowW(w!("KestrelShortcuts"), None) }.unwrap_or_default();
        !guide.is_invalid()
    }));
    let edit = unsafe { GetDlgItem(Some(guide), 30) }.unwrap();
    let mut buf = vec![0u16; 8192];
    let n = unsafe { GetWindowTextW(edit, &mut buf) };
    let text = String::from_utf16_lossy(&buf[..n as usize]);
    assert!(text.contains("Shift+Delete") && text.contains("Ctrl+Shift+Tab") && text.contains("Text boxes"));
    key(edit, VK_ESCAPE);
    assert!(pump_until(WAIT, || !unsafe { IsWindow(Some(guide)) }.as_bool()));
    close(hwnd);
}

#[test]
fn settings_validate_apply_and_cancel_without_losing_preferences() {
    let _desktop = desktop();
    use kestrel::settings::Settings;
    use kestrel::theme::ThemeChoice;
    let t = TempDir::new("preferences");
    ui::init_process().unwrap();
    let hwnd =
        ui::create_main_window(&t.0, &Settings { theme: ThemeChoice::Light, ..Default::default() }).unwrap();
    command(hwnd, ui::toolbar::SETTINGS);
    let dialog = unsafe { FindWindowW(w!("KestrelSettings"), None) }.unwrap();
    let field = |id| unsafe { GetDlgItem(Some(dialog), id) }.unwrap();
    unsafe {
        SendMessageW(field(10), CB_SETCURSEL, Some(WPARAM(2)), None);
        SetWindowTextW(field(11), w!("invalid")).unwrap();
    }
    command(dialog, 3);
    assert!(window_text_of(field(26)).contains("whole number"));
    assert_eq!(unsafe { SendMessageW(list_of(hwnd), LVM_GETBKCOLOR, None, None) }.0, 0x00ffffff);
    unsafe {
        SetWindowTextW(field(11), w!("300")).unwrap();
        SendMessageW(field(13), BM_SETCHECK, Some(WPARAM(BST_CHECKED.0 as usize)), None);
    }
    command(dialog, 3);
    assert_eq!(unsafe { SendMessageW(list_of(hwnd), LVM_GETBKCOLOR, None, None) }.0, 0x00202020);
    assert_eq!(window_text_of(field(26)), "Settings applied.");
    command(dialog, 4); // Restore defaults edits the form, not the running app.
    command(dialog, IDCANCEL.0 as usize);
    assert!(!unsafe { IsWindow(Some(dialog)) }.as_bool());
    close(hwnd);
    let saved = ui::take_final_settings().unwrap();
    assert_eq!(saved.theme, ThemeChoice::Dark);
    assert_eq!(saved.split, Some(300));
    assert!(saved.show_hidden);
    while ui::running_operations() > 0 {
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn lists_in(hwnd: HWND) -> Vec<HWND> {
    let mut lists = Vec::new();
    let mut after = None;
    while let Ok(list) = unsafe { FindWindowExW(Some(hwnd), after, w!("SysListView32"), None) } {
        lists.push(list);
        after = Some(list);
    }
    // File lists only, not the vertical tab list.
    lists.retain(|&l| ui::tab_list() != Some(l));
    lists
}
fn focus_pane(hwnd: HWND, list: HWND) {
    notify(hwnd, hdr(list, NM_SETFOCUS));
}
fn navigate_to(hwnd: HWND, path: &Path) {
    let address = find(hwnd, w!("Edit"));
    // As a user would: unfocused, the address shows the current folder again on the next refresh.
    unsafe { SetFocus(Some(address)) }.ok();
    type_into(address, &path.display().to_string());
    key(address, VK_RETURN);
}

#[test]
fn synced_panes_follow_into_subfolders_and_compare_selects_differences() {
    let _desktop = desktop();
    let t = TempDir::new("sync");
    for side in ["left", "right"] {
        std::fs::create_dir_all(t.0.join(side).join("sub")).unwrap();
        std::fs::write(t.0.join(side).join("sub").join("same.txt"), "x").unwrap();
    }
    std::fs::write(t.0.join("left").join("sub").join("new.txt"), "x").unwrap();
    let same = std::fs::metadata(t.0.join("left").join("sub").join("same.txt")).unwrap().modified().unwrap();
    std::fs::File::options()
        .write(true)
        .open(t.0.join("right").join("sub").join("same.txt"))
        .unwrap()
        .set_modified(same)
        .unwrap();
    let hwnd = open(&t.0.join("left"));
    let left = list_of(hwnd);
    assert!(pump_until(WAIT, || rows(left) == ["sub"]));
    command(hwnd, ui::toolbar::SPLIT);
    let right = lists_in(hwnd).into_iter().find(|&h| h != left).unwrap();
    focus_pane(hwnd, right);
    navigate_to(hwnd, &t.0.join("right"));
    assert!(pump_until(WAIT, || rows(right) == ["sub"]));
    command(hwnd, ui::toolbar::SYNC_PANES);
    focus_pane(hwnd, left);
    navigate_to(hwnd, &t.0.join("left").join("sub"));
    assert!(pump_until(WAIT, || rows(left) == ["new.txt", "same.txt"]), "{:?}", rows(left));
    assert!(pump_until(WAIT, || rows(right) == ["same.txt"]), "the right pane followed: {:?}", rows(right));
    command(hwnd, ui::toolbar::COMPARE);
    assert_eq!(selected(left), ["new.txt"]);
    assert!(selected(right).is_empty());
    close(hwnd);
}

#[test]
fn split_panes_navigate_independently_and_survive_tab_switches() {
    let _desktop = desktop();
    let t = TempDir::new("split");
    for name in ["left", "right"] {
        std::fs::create_dir(t.0.join(name)).unwrap();
        std::fs::write(t.0.join(name).join(format!("{name}.txt")), "").unwrap();
    }
    let hwnd = open(&t.0);
    let left = list_of(hwnd);
    assert!(pump_until(WAIT, || rows(left) == ["left", "right"]));
    command(hwnd, ui::toolbar::SPLIT);
    let right = lists_in(hwnd).into_iter().find(|&h| h != left).unwrap();
    assert!(pump_until(WAIT, || rows(right) == ["left", "right"]));
    focus_pane(hwnd, right);
    navigate_to(hwnd, &t.0.join("right"));
    assert!(pump_until(WAIT, || rows(right) == ["right.txt"]));
    assert_eq!(rows(left), ["left", "right"]);
    focus_pane(hwnd, left);
    navigate_to(hwnd, &t.0.join("left"));
    assert!(
        pump_until(WAIT, || rows(left) == ["left.txt"]),
        "left {:?} right {:?} active {} status {}",
        rows(left),
        rows(right),
        ui::active_list() == Some(left),
        status_text(hwnd)
    );
    assert_eq!(rows(right), ["right.txt"]);
    ctrl_key(left, VK_T, false);
    assert!(pump_until(WAIT, || tab_labels(hwnd).len() == 2));
    let new_list = ui::active_list().unwrap();
    ctrl_key(new_list, VK_TAB, false);
    assert!(pump_until(WAIT, || ui::active_list() == Some(left)));
    assert_eq!(rows(left), ["left.txt"]);
    assert_eq!(rows(right), ["right.txt"]);
    key(left, VK_F6);
    assert!(pump_until(WAIT, || ui::active_list() == Some(right)));
    key(right, VK_BACK);
    assert!(pump_until(WAIT, || rows(right) == ["left", "right"]));
    assert_eq!(rows(left), ["left.txt"]);
    command(hwnd, ui::toolbar::SPLIT);
    command(hwnd, ui::toolbar::SPLIT);
    assert_eq!(rows(left), ["left.txt"]);
    assert_eq!(rows(right), ["left", "right"]);
    close(hwnd);
}

#[test]
fn creating_a_folder_keeps_its_destination_when_focus_changes() {
    let _desktop = desktop();
    let t = TempDir::new("split-op");
    std::fs::create_dir(t.0.join("target")).unwrap();
    std::fs::write(t.0.join("target").join("marker.txt"), "").unwrap();
    let hwnd = open(&t.0);
    let left = list_of(hwnd);
    assert!(pump_until(WAIT, || rows(left) == ["target"]));
    command(hwnd, ui::toolbar::SPLIT);
    let right = lists_in(hwnd).into_iter().find(|&h| h != left).unwrap();
    assert!(pump_until(WAIT, || rows(right) == ["target"]));
    focus_pane(hwnd, right);
    navigate_to(hwnd, &t.0.join("target"));
    assert!(pump_until(WAIT, || rows(right) == ["marker.txt"]));
    command(hwnd, ui::CMD_NEW_FOLDER);
    focus_pane(hwnd, left);
    assert!(
        pump_until(WAIT, || t.0.join("target").join("New folder").exists() && ui::running_operations() == 0)
    );
    assert!(!t.0.join("New folder").exists());
    assert_eq!(ui::active_list(), Some(left));
    assert!(edit_control(left).is_invalid(), "completion must not start renaming in the other pane");
    close(hwnd);
}

#[test]
fn split_and_preview_dividers_are_dragged_and_remembered() {
    let _desktop = desktop();
    let t = TempDir::new("split-size");
    let hwnd = open(&t.0);
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
    }
    let left = list_of(hwnd);
    command(hwnd, ui::toolbar::SPLIT);
    let right = lists_in(hwnd).into_iter().find(|&h| h != left).unwrap();
    let rect = |h| {
        let mut r = windows::Win32::Foundation::RECT::default();
        unsafe {
            GetWindowRect(h, &mut r).unwrap();
        }
        r
    };
    let a = rect(left);
    let mut point = windows::Win32::Foundation::POINT { x: a.right + 2, y: a.top + 40 };
    unsafe {
        let _ = windows::Win32::Graphics::Gdi::ScreenToClient(hwnd, &mut point);
    }
    let lp = |x: i32, y: i32| LPARAM(((y as isize & 0xffff) << 16) | (x as isize & 0xffff));
    unsafe {
        SendMessageW(hwnd, WM_LBUTTONDOWN, Some(WPARAM(1)), Some(lp(point.x, point.y)));
        SendMessageW(hwnd, WM_MOUSEMOVE, Some(WPARAM(1)), Some(lp(point.x + 70, point.y)));
        SendMessageW(hwnd, WM_LBUTTONUP, None, Some(lp(point.x + 70, point.y)));
    }
    assert!(rect(left).right > a.right + 30);
    assert!(rect(right).left > rect(left).right);
    command(hwnd, ui::toolbar::PREVIEW);
    let preview = find(hwnd, w!("KestrelPreview"));
    let p = rect(preview);
    let mut point = windows::Win32::Foundation::POINT { x: p.left - 2, y: p.top + 40 };
    unsafe {
        let _ = windows::Win32::Graphics::Gdi::ScreenToClient(hwnd, &mut point);
    }
    unsafe {
        SendMessageW(hwnd, WM_LBUTTONDOWN, Some(WPARAM(1)), Some(lp(point.x, point.y)));
        SendMessageW(hwnd, WM_MOUSEMOVE, Some(WPARAM(1)), Some(lp(point.x - 40, point.y)));
        SendMessageW(hwnd, WM_LBUTTONUP, None, Some(lp(point.x - 40, point.y)));
    }
    assert!(rect(preview).left < p.left);
    close(hwnd);
    let settings = ui::take_final_settings().unwrap();
    assert!(settings.dual_pane);
    assert!(settings.pane_ratio > 500);
    assert!(settings.preview_width.is_some());
}

#[test]
fn session_restores_tabs_and_both_folders() {
    let _desktop = desktop();
    let t = TempDir::new("restore");
    for name in ["one", "two", "three"] {
        std::fs::create_dir(t.0.join(name)).unwrap();
        std::fs::write(t.0.join(name).join(format!("{name}.txt")), "").unwrap();
    }
    use kestrel::settings::{SavedTab, Settings};
    let settings = Settings {
        tabs: vec![
            SavedTab {
                folder: t.0.join("one"),
                other: Some(t.0.join("two")),
                split: true,
                right_active: true,
                ratio: 620,
                back: Vec::new(),
                forward: Vec::new(),
                other_back: vec![t.0.join("three")],
                other_forward: Vec::new(),
            },
            SavedTab {
                folder: t.0.join("three"),
                other: None,
                split: false,
                right_active: false,
                ratio: 500,
                back: vec![t.0.join("one")],
                forward: vec![t.0.join("two")],
                other_back: Vec::new(),
                other_forward: Vec::new(),
            },
        ],
        active_tab: 0,
        ..Default::default()
    };
    ui::init_process().unwrap();
    let hwnd = ui::create_main_window(&t.0, &settings).unwrap();
    assert!(pump_until(WAIT, || rows(ui::active_list().unwrap()) == ["one.txt"]));
    assert_eq!(tab_labels(hwnd).len(), 2);
    let first = ui::active_list().unwrap();
    key(first, VK_F6);
    assert!(pump_until(WAIT, || rows(ui::active_list().unwrap()) == ["two.txt"]));
    ctrl_key(ui::active_list().unwrap(), VK_TAB, false);
    assert!(pump_until(WAIT, || rows(ui::active_list().unwrap()) == ["three.txt"]));
    close(hwnd);
    let saved = ui::take_final_settings().unwrap();
    assert_eq!(saved.active_tab, 1);
    assert_eq!(saved.tabs.len(), 2);
    assert_eq!(saved.tabs[0].folder, t.0.join("two"));
    assert_eq!(saved.tabs[0].other, Some(t.0.join("one")));
    assert_eq!(saved.tabs[0].ratio, 620);
    assert_eq!(saved.tabs[0].back, [t.0.join("three")], "the second pane's history follows it");
    assert_eq!(
        (saved.tabs[1].back.clone(), saved.tabs[1].forward.clone()),
        (vec![t.0.join("one")], vec![t.0.join("two")])
    );
    assert_eq!(Settings::parse(&saved.to_text()).tabs, saved.tabs);
}

#[test]
fn sidebar_reveals_the_open_folder_and_reloads_hidden_children() {
    let t = TempDir::new("sidebar-sync");
    std::fs::create_dir(t.0.join("visible")).unwrap();
    std::fs::create_dir(t.0.join("hidden")).unwrap();
    unsafe {
        windows::Win32::Storage::FileSystem::SetFileAttributesW(
            &HSTRING::from(t.0.join("hidden").as_os_str()),
            windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_HIDDEN,
        )
        .unwrap();
    }
    let hwnd = open(&t.0);
    let tree = tree_of(hwnd);
    let selected = || tv_next(tree, TVGN_CARET, 0);
    let name = t.0.file_name().unwrap().to_string_lossy().to_string();
    command(hwnd, ui::toolbar::REVEAL);
    assert!(
        pump_until(WAIT, || tv_item(tree, selected()).0 == name),
        "target {} selected {:?} children {:?}",
        t.0.display(),
        tv_item(tree, selected()),
        tv_children(tree, selected())
    );
    unsafe {
        SendMessageW(tree, TVM_EXPAND, Some(WPARAM(TVE_EXPAND.0 as usize)), Some(LPARAM(selected())));
    }
    assert!(pump_until(WAIT, || tv_children(tree, selected()).iter().any(|n| n.0 == "visible")));
    assert!(!tv_children(tree, selected()).iter().any(|n| n.0 == "hidden"));
    command(hwnd, ui::toolbar::HIDDEN);
    assert!(pump_until(WAIT, || rows(ui::active_list().unwrap()) == ["hidden", "visible"]));
    command(hwnd, ui::toolbar::REVEAL);
    assert!(
        pump_until(WAIT, || tv_item(tree, selected()).0 == name),
        "target {} selected {:?} children {:?}",
        t.0.display(),
        tv_item(tree, selected()),
        tv_children(tree, selected())
    );
    unsafe {
        SendMessageW(tree, TVM_EXPAND, Some(WPARAM(TVE_EXPAND.0 as usize)), Some(LPARAM(selected())));
    }
    assert!(pump_until(WAIT, || tv_children(tree, selected()).iter().any(|n| n.0 == "hidden")));
    close(hwnd);
}

#[test]
fn sidebar_offers_all_children_after_load_more() {
    let t = TempDir::new("sidebar-page");
    for i in 0..5002 {
        std::fs::create_dir(t.0.join(format!("child-{i:04}"))).unwrap();
    }
    let hwnd = open(&t.0);
    let tree = tree_of(hwnd);
    let name = t.0.file_name().unwrap().to_string_lossy().to_string();
    let selected = || tv_next(tree, TVGN_CARET, 0);
    command(hwnd, ui::toolbar::REVEAL);
    assert!(
        pump_until(WAIT, || tv_item(tree, selected()).0 == name),
        "target {} selected {:?} children {:?}",
        t.0.display(),
        tv_item(tree, selected()),
        tv_children(tree, selected())
    );
    let parent = selected();
    unsafe {
        SendMessageW(tree, TVM_EXPAND, Some(WPARAM(TVE_EXPAND.0 as usize)), Some(LPARAM(parent)));
    }
    assert!(pump_until(WAIT, || tv_children(tree, parent).len() == 5001));
    let more = tv_children(tree, parent).last().unwrap().1;
    assert!(tv_item(tree, more).0.starts_with("Load more"));
    let mut nm =
        NMTREEVIEWW { hdr: hdr(tree, TVN_SELCHANGEDW), action: TVC_BYKEYBOARD, ..Default::default() };
    nm.itemNew.hItem = HTREEITEM(more);
    nm.itemNew.lParam = LPARAM(tv_item(tree, more).1);
    notify(hwnd, nm);
    assert_eq!(tv_children(tree, parent).len(), 5002);
    assert_eq!(tv_children(tree, parent).last().unwrap().0, "child-5001");
    close(hwnd);
}

#[test]
fn refresh_preserves_bulk_selection_and_focused_row() {
    let t = TempDir::new("bulk-selection");
    for i in 0..64 {
        std::fs::write(t.0.join(format!("{i:03}.txt")), "").unwrap();
    }
    let hwnd = open(&t.0);
    let list = list_of(hwnd);
    assert!(pump_until(WAIT, || rows(list).len() == 64));
    command(hwnd, ui::CMD_SELECT_ALL);
    let focused = LVITEMW { state: LVIS_FOCUSED, stateMask: LVIS_FOCUSED, ..Default::default() };
    unsafe {
        SendMessageW(list, LVM_SETITEMSTATE, Some(WPARAM(17)), Some(LPARAM(&focused as *const _ as isize)));
    }
    std::fs::write(t.0.join("extra.txt"), "").unwrap();
    assert!(pump_until(WAIT, || rows(list).len() == 65));
    assert_eq!(unsafe { SendMessageW(list, LVM_GETSELECTEDCOUNT, None, None).0 }, 64);
    assert_eq!(
        unsafe {
            SendMessageW(list, LVM_GETNEXTITEM, Some(WPARAM(usize::MAX)), Some(LPARAM(LVNI_FOCUSED as isize)))
                .0
        },
        17
    );
    command(hwnd, ui::CMD_SELECT_ALL);
    command(hwnd, ui::toolbar::REFRESH);
    assert!(pump_until(WAIT, || status_text(hwnd).starts_with("65 items")));
    assert_eq!(unsafe { SendMessageW(list, LVM_GETSELECTEDCOUNT, None, None).0 }, 65);
    close(hwnd);
}

#[test]
fn thumbnail_grid_loads_images_and_switches_back_to_details() {
    let t = TempDir::new("grid");
    let mut bmp = vec![0u8; 70];
    bmp[..2].copy_from_slice(b"BM");
    bmp[2..6].copy_from_slice(&70u32.to_le_bytes());
    bmp[10..14].copy_from_slice(&54u32.to_le_bytes());
    bmp[14..18].copy_from_slice(&40u32.to_le_bytes());
    bmp[18..22].copy_from_slice(&2i32.to_le_bytes());
    bmp[22..26].copy_from_slice(&2i32.to_le_bytes());
    bmp[26..28].copy_from_slice(&1u16.to_le_bytes());
    bmp[28..30].copy_from_slice(&24u16.to_le_bytes());
    bmp[54..].fill(180);
    std::fs::write(t.0.join("photo.bmp"), bmp).unwrap();
    let hwnd = open(&t.0);
    let list = list_of(hwnd);
    assert!(pump_until(WAIT, || rows(list) == ["photo.bmp"]));
    command(hwnd, ui::toolbar::GRID);
    assert_eq!(unsafe { GetWindowLongPtrW(list, GWL_STYLE) as u32 } & LVS_TYPEMASK, LVS_ICON);
    assert!(pump_until(WAIT, || item_image(list, 0) > 0), "thumbnail was not loaded");
    for _ in 0..10 {
        command(hwnd, ui::toolbar::DETAILS);
        command(hwnd, ui::toolbar::GRID);
    }
    command(hwnd, ui::toolbar::DETAILS);
    assert_eq!(unsafe { GetWindowLongPtrW(list, GWL_STYLE) as u32 } & LVS_TYPEMASK, LVS_REPORT);
    assert_eq!(cell(list, 0, 0), "photo.bmp");
    // Ctrl+wheel up: Details to the smallest thumbnails, then one size larger.
    let dpi = unsafe { windows::Win32::UI::HiDpi::GetDpiForWindow(list) } as i32;
    let image_size = || {
        let images = HIMAGELIST(
            unsafe { SendMessageW(list, LVM_GETIMAGELIST, Some(WPARAM(LVSIL_NORMAL as usize)), None) }.0,
        );
        let (mut cx, mut cy) = (0, 0);
        unsafe { ImageList_GetIconSize(images, Some(&mut cx), Some(&mut cy)) }.unwrap();
        cx
    };
    let wheel = |up: bool| unsafe {
        let delta = if up { 120u16 } else { (-120i16) as u16 };
        PostMessageW(Some(list), WM_MOUSEWHEEL, WPARAM(((delta as usize) << 16) | 0x8), LPARAM(0)).unwrap();
        pump_until(Duration::from_millis(100), || false);
    };
    wheel(true);
    assert_eq!(unsafe { GetWindowLongPtrW(list, GWL_STYLE) as u32 } & LVS_TYPEMASK, LVS_ICON);
    assert_eq!(image_size(), 64 * dpi / 96);
    wheel(true);
    assert_eq!(image_size(), 96 * dpi / 96);
    assert!(pump_until(WAIT, || item_image(list, 0) > 0), "thumbnail was not reloaded at the new size");
    wheel(false);
    wheel(false);
    assert_eq!(unsafe { GetWindowLongPtrW(list, GWL_STYLE) as u32 } & LVS_TYPEMASK, LVS_REPORT);
    command(hwnd, ui::toolbar::THUMBS + 2);
    assert_eq!(image_size(), 160 * dpi / 96);
    close(hwnd);
    let saved = ui::take_final_settings().unwrap();
    assert!(saved.grid);
    assert_eq!(saved.thumb_size, 160);
}

#[test]
fn pins_breadcrumbs_and_address_editing_work_together() {
    let _desktop = desktop();
    let t = TempDir::new("places");
    std::fs::create_dir_all(t.0.join("one").join("two")).unwrap();
    std::fs::write(t.0.join("one").join("two").join("marker.txt"), "").unwrap();
    let hwnd = open(&t.0.join("one").join("two"));
    let list = list_of(hwnd);
    assert!(pump_until(WAIT, || rows(list) == ["marker.txt"]));
    command(hwnd, ui::toolbar::PIN);
    let tree = tree_of(hwnd);
    let quick = tv_children(tree, 0)[0].1;
    assert!(tv_children(tree, quick).iter().any(|(name, _)| name == "two"));
    command(hwnd, ui::toolbar::PIN);
    let quick = tv_children(tree, 0)[0].1;
    assert!(!tv_children(tree, quick).iter().any(|(name, _)| name == "two"));
    let parent = (400..405)
        .find(|&id| unsafe { GetDlgItem(Some(hwnd), id) }.ok().is_some_and(|h| window_text_of(h) == "one"))
        .unwrap();
    command(hwnd, parent as usize);
    assert!(pump_until(WAIT, || rows(list) == ["two"]));
    command(hwnd, 399);
    let address = find(hwnd, w!("Edit"));
    assert!(unsafe { GetWindowLongPtrW(address, GWL_STYLE) } as u32 & WS_VISIBLE.0 != 0);
    navigate_to(hwnd, &t.0);
    assert!(pump_until(WAIT, || rows(list) == ["one"]));
    close(hwnd);
    let saved = ui::take_final_settings().unwrap();
    assert_eq!(saved.recent.first(), Some(&t.0));
    assert!(saved.pins.is_empty());
    assert!(pump_until(WAIT, || ui::running_operations() == 0));
}

#[test]
fn quick_access_pins_folders_and_takes_out_known_ones() {
    let _desktop = desktop();
    let t = TempDir::new("quick");
    std::fs::create_dir_all(t.0.join("a").join("work")).unwrap();
    std::fs::create_dir_all(t.0.join("b").join("work")).unwrap();
    let hwnd = open(&t.0.join("a"));
    let list = list_of(hwnd);
    assert!(pump_until(WAIT, || rows(list) == ["work"]));
    let tree = tree_of(hwnd);
    let quick = || -> Vec<String> {
        let group = tv_children(tree, 0)[0].1;
        tv_children(tree, group).into_iter().map(|c| c.0).collect()
    };
    let desktop_name = quick()[0].clone();
    // The title names the folder shown; the address bar already has a path while it loads.
    let opened = |dir: &Path| pump_until(WAIT, || window_text_of(hwnd).contains(&*dir.to_string_lossy()));
    // The selected folder, from the list's right-click menu.
    select_row(list, 0);
    command(hwnd, ui::CMD_PIN);
    assert!(quick().contains(&"work".to_string()), "{:?}", quick());
    // A second folder of the same name: both show their parent.
    navigate_to(hwnd, &t.0.join("b"));
    assert!(opened(&t.0.join("b")) && rows(list) == ["work"]);
    select_row(list, 0);
    command(hwnd, ui::CMD_PIN);
    let names = quick();
    assert!(names.contains(&"work · a".to_string()) && names.contains(&"work · b".to_string()), "{names:?}");
    command(hwnd, ui::CMD_PIN);
    navigate_to(hwnd, &t.0.join("a").join("work"));
    assert!(pump_until(WAIT, || rows(list).is_empty()));
    // Nothing selected: the open folder.
    command(hwnd, ui::CMD_PIN);
    assert!(!quick().iter().any(|n| n.starts_with("work")), "{:?}", quick());
    // A known folder can be taken out, and put back.
    let desktop = places::known_folders()[0].1.clone();
    navigate_to(hwnd, &desktop);
    assert!(opened(&desktop), "{}", window_text_of(hwnd));
    command(hwnd, ui::toolbar::PIN);
    assert!(!quick().contains(&desktop_name), "{:?}", quick());
    command(hwnd, ui::toolbar::PIN);
    assert_eq!(quick()[0], desktop_name);
    close(hwnd);
    let saved = ui::take_final_settings().unwrap();
    assert!(saved.pins.is_empty() && saved.unpinned.is_empty(), "{:?} {:?}", saved.pins, saved.unpinned);
    // Six saves, each flushed to disk: slow on a busy machine.
    assert!(pump_until(Duration::from_secs(60), || ui::running_operations() == 0));
}

/// The folder in the address bar.
fn ui_dir(hwnd: HWND) -> String {
    window_text_of(find(hwnd, w!("Edit")))
}

#[test]
fn this_pc_lists_drives_and_is_above_each_drive() {
    let _desktop = desktop();
    let t = TempDir::new("thispc");
    let hwnd = open(&t.0);
    let list = list_of(hwnd);
    navigate_to(hwnd, Path::new("this pc"));
    let sys = format!("({})", std::env::var("SystemDrive").unwrap());
    assert!(pump_until(WAIT, || rows(list).iter().any(|r| r.ends_with(&sys))), "{:?}", rows(list));
    assert!(pump_until(WAIT, || ui_dir(hwnd) == "This PC"));
    let row = rows(list).iter().position(|r| r.ends_with(&sys)).unwrap();
    assert!(cell(list, row, 2).contains("free"), "{}", cell(list, row, 2));
    assert!(!cell(list, row, 3).is_empty());
    // Drives can't be deleted or renamed from here.
    select_row(list, row);
    let button = |text| unsafe { FindWindowExW(Some(hwnd), None, w!("Button"), text) }.unwrap();
    assert!(!unsafe { IsWindowEnabled(button(w!("Delete"))) }.as_bool());
    assert!(!unsafe { IsWindowEnabled(button(w!("New folder"))) }.as_bool());
    // Tiles in sections, as in Explorer; a drive's folder goes back to the chosen view.
    let view = || unsafe { SendMessageW(list, LVM_GETVIEW, None, None) }.0 as u32;
    assert_eq!(view(), LV_VIEW_TILE);
    assert_eq!(group_headers(list).first().map(String::as_str), Some("Devices and drives"));
    activate(hwnd, list, row as i32);
    let root = std::env::var("SystemDrive").unwrap() + "\\";
    assert!(pump_until(WAIT, || ui_dir(hwnd) == root), "{}", ui_dir(hwnd));
    assert!(pump_until(WAIT, || view() == LV_VIEW_DETAILS));
    alt_key(list, VK_UP);
    assert!(pump_until(WAIT, || ui_dir(hwnd) == "This PC"), "{}", ui_dir(hwnd));
    // The sidebar's This PC opens the page too.
    navigate_to(hwnd, &t.0);
    assert!(pump_until(WAIT, || ui_dir(hwnd) == t.0.display().to_string()));
    let tree = tree_of(hwnd);
    let pc = tv_children(tree, 0).into_iter().find(|(name, _)| name == "This PC").unwrap().1;
    click_node(hwnd, tree, pc);
    assert!(pump_until(WAIT, || ui_dir(hwnd) == "This PC"));
    close(hwnd);
}

/// A mouse click on a sidebar item, as the tree reports it.
fn click_node(hwnd: HWND, tree: HWND, item: isize) {
    unsafe { SendMessageW(tree, TVM_SELECTITEM, Some(WPARAM(TVGN_CARET as usize)), Some(LPARAM(item))) };
    let mut nm = NMTREEVIEWW { hdr: hdr(tree, TVN_SELCHANGEDW), action: TVC_BYMOUSE, ..Default::default() };
    nm.itemNew.hItem = HTREEITEM(item);
    nm.itemNew.lParam = LPARAM(tv_item(tree, item).1);
    notify(hwnd, nm);
}

#[test]
fn tabs_on_folders_of_the_same_name_show_their_parents() {
    let _desktop = desktop();
    let t = TempDir::new("samename");
    for parent in ["bin", "target"] {
        std::fs::create_dir_all(t.0.join(parent).join("MFA221")).unwrap();
    }
    let hwnd = open(&t.0.join("bin").join("MFA221"));
    let list = list_of(hwnd);
    assert!(pump_until(WAIT, || tab_labels(hwnd) == ["MFA221 · bin"]));
    ctrl_key(list, VK_T, false);
    assert!(pump_until(WAIT, || tab_labels(hwnd).len() == 2));
    navigate_to(hwnd, &t.0.join("target").join("MFA221"));
    assert!(
        pump_until(WAIT, || tab_labels(hwnd) == ["MFA221 · bin", "MFA221 · target"]),
        "{:?}",
        tab_labels(hwnd)
    );
    navigate_to(hwnd, &t.0.join("target"));
    assert!(
        pump_until(WAIT, || tab_labels(hwnd)
            == [
                "MFA221 · bin".to_string(),
                format!("target · {}", t.0.file_name().unwrap().to_string_lossy())
            ]),
        "{:?}",
        tab_labels(hwnd)
    );
    close(hwnd);
}

#[test]
fn vertical_tabs_get_their_own_column_at_the_right() {
    let _desktop = desktop();
    let t = TempDir::new("vertical");
    for name in ["one", "two"] {
        std::fs::create_dir(t.0.join(name)).unwrap();
    }
    let hwnd = open(&t.0.join("one"));
    let list = list_of(hwnd);
    ctrl_key(list, VK_T, false);
    navigate_to(hwnd, &t.0.join("two"));
    let one = format!("one · {}", t.0.file_name().unwrap().to_string_lossy());
    let two = format!("two · {}", t.0.file_name().unwrap().to_string_lossy());
    assert!(pump_until(WAIT, || tab_labels(hwnd) == [one.clone(), two.clone()]));
    let strip = find(hwnd, w!("SysTabControl32"));
    let tabs = ui::tab_list().unwrap();
    // The test window itself is never shown: look at the controls' own visibility.
    let visible = |h: HWND| unsafe { GetWindowLongPtrW(h, GWL_STYLE) } as u32 & WS_VISIBLE.0 != 0;
    assert!(visible(strip) && !visible(tabs));
    command(hwnd, ui::toolbar::VERTICAL_TABS);
    assert!(!visible(strip) && visible(tabs));
    assert_eq!(rows(tabs), [one, two.clone()]);
    assert_eq!(selected(tabs), [two]);
    // The tabs have a full-height column at the right; the file list ends left of it.
    let rect = |h: HWND| {
        let mut r = windows::Win32::Foundation::RECT::default();
        unsafe { GetWindowRect(h, &mut r) }.unwrap();
        r
    };
    assert!(rect(ui::active_list().unwrap()).right <= rect(tabs).left);
    assert!(rect(tabs).bottom >= rect(tree_of(hwnd)).bottom - 2, "the column runs the full height");
    // "+" moves into the list's heading.
    let plus = unsafe { GetDlgItem(Some(hwnd), 240) }.unwrap();
    assert!(visible(plus) && rect(plus).bottom <= rect(tabs).top, "+ sits in the heading");
    // Dragging the column's edge leftward widens it, and the width is remembered.
    let client = |h: HWND| {
        let r = rect(h);
        let mut pt = windows::Win32::Foundation::POINT { x: r.left, y: (r.top + r.bottom) / 2 };
        unsafe { windows::Win32::Graphics::Gdi::ScreenToClient(hwnd, &mut pt) }.unwrap();
        pt
    };
    let width = || rect(tabs).right - rect(tabs).left;
    let before = width();
    let edge = client(tabs);
    unsafe {
        SendMessageW(hwnd, WM_LBUTTONDOWN, None, Some(at(edge.x - 2, edge.y)));
        SendMessageW(hwnd, WM_MOUSEMOVE, None, Some(at(edge.x - 42, edge.y)));
        SendMessageW(hwnd, WM_LBUTTONUP, None, Some(at(edge.x - 42, edge.y)));
    }
    assert!(width() >= before + 30, "dragging the edge didn't widen the column");
    assert!(rect(ui::active_list().unwrap()).right <= rect(tabs).left);
    // Collapsing shrinks it to badges, with its buttons inside the narrow column.
    command(hwnd, ui::toolbar::TABS_COLLAPSE);
    assert!(width() < before / 2, "collapsed: {}", width());
    let fold = unsafe { GetDlgItem(Some(hwnd), ui::toolbar::TABS_COLLAPSE as i32) }.unwrap();
    for b in [plus, fold] {
        assert!(visible(b) && rect(b).left >= rect(tabs).left && rect(b).right <= rect(tabs).right);
    }
    // Resting the mouse on it widens it over the file list, which keeps its size.
    let files = rect(ui::active_list().unwrap());
    // The mouse entering starts a short timer (7); the hidden test window can't hold the mouse.
    unsafe { SendMessageW(tabs, WM_TIMER, Some(WPARAM(7)), None) };
    assert!(width() >= before + 30, "peek: {}", width());
    assert_eq!(rect(ui::active_list().unwrap()).right, files.right);
    unsafe { SendMessageW(tabs, WM_MOUSELEAVE, None, None) };
    assert!(width() < before / 2, "after the mouse leaves: {}", width());
    command(hwnd, ui::toolbar::TABS_COLLAPSE);
    assert!(width() >= before + 30);
    // Moving the selection (as the arrow keys do) only moves the cursor; it never switches or
    // opens a tab. Clicking a row, or Enter, switches.
    select_row(tabs, 0);
    pump_until(Duration::from_millis(200), || false);
    assert!(ui_dir(hwnd).ends_with("two") && tab_labels(hwnd).len() == 2);
    key(tabs, VK_RETURN);
    assert!(pump_until(WAIT, || ui_dir(hwnd).ends_with("one")), "{}", ui_dir(hwnd));
    click_row(hwnd, tabs, 1);
    assert!(pump_until(WAIT, || ui_dir(hwnd).ends_with("two")), "{}", ui_dir(hwnd));
    // The active row's close button closes it.
    unsafe { SendMessageW(plus, BM_CLICK, None, None) };
    assert!(pump_until(WAIT, || rows(tabs).len() == 3));
    let row = {
        let mut r = windows::Win32::Foundation::RECT { left: LVIR_BOUNDS as i32, ..Default::default() };
        unsafe {
            SendMessageW(tabs, LVM_GETITEMRECT, Some(WPARAM(2)), Some(LPARAM(&mut r as *mut _ as isize)))
        };
        r
    };
    let px = |n: i32| n * unsafe { windows::Win32::UI::HiDpi::GetDpiForWindow(tabs) } as i32 / 96;
    let x_button = at(row.right - px(6) - px(8), (row.top + row.bottom) / 2);
    unsafe {
        SendMessageW(tabs, WM_LBUTTONDOWN, Some(WPARAM(1)), Some(x_button));
        SendMessageW(tabs, WM_LBUTTONUP, None, Some(x_button));
    }
    assert!(pump_until(WAIT, || rows(tabs).len() == 2), "{:?}", rows(tabs));
    click_row(hwnd, tabs, 1);
    assert!(pump_until(WAIT, || ui_dir(hwnd).ends_with("two")), "{}", ui_dir(hwnd));
    // Shortcuts still work while the tab list has the focus.
    ctrl_key(tabs, VK_W, false);
    assert!(pump_until(WAIT, || tab_labels(hwnd).len() == 1 && ui_dir(hwnd).ends_with("one")));
    close(hwnd);
    let saved = ui::take_final_settings().unwrap();
    assert!(saved.vertical_tabs && saved.tabs_width.is_some() && !saved.tabs_collapsed);
}

#[test]
fn closed_tabs_reopen_and_tabs_move_jump_and_close_in_bulk() {
    let t = TempDir::new("tab-commands");
    for name in ["a", "b", "c"] {
        std::fs::create_dir(t.0.join(name)).unwrap();
    }
    let hwnd = open(&t.0.join("a"));
    for name in ["b", "c"] {
        ctrl_key(ui::active_list().unwrap(), VK_T, false);
        navigate_to(hwnd, &t.0.join(name));
        assert!(pump_until(WAIT, || ui_dir(hwnd).ends_with(name)));
    }
    let names =
        || tab_labels(hwnd).iter().map(|l| l.split(" · ").next().unwrap().to_string()).collect::<Vec<_>>();
    assert!(pump_until(WAIT, || names() == ["a", "b", "c"]), "{:?}", names());
    // Ctrl+1 is the first tab, Ctrl+9 the last.
    ctrl_key(ui::active_list().unwrap(), VK_1, false);
    assert!(pump_until(WAIT, || ui_dir(hwnd).ends_with("a")));
    ctrl_key(ui::active_list().unwrap(), VK_9, false);
    assert!(pump_until(WAIT, || ui_dir(hwnd).ends_with("c")));
    // Moving keeps the moved tab active.
    command(hwnd, ui::toolbar::MOVE_TAB_BACK);
    assert_eq!(names(), ["a", "c", "b"]);
    assert!(ui_dir(hwnd).ends_with("c"));
    // A closed tab comes back with Ctrl+Shift+T, which no longer opens a blank tab.
    ctrl_key(ui::active_list().unwrap(), VK_W, false);
    assert!(pump_until(WAIT, || names() == ["a", "b"]));
    ctrl_key(ui::active_list().unwrap(), VK_T, true);
    assert!(pump_until(WAIT, || names().len() == 3 && ui_dir(hwnd).ends_with("c")), "{:?}", names());
    ctrl_key(ui::active_list().unwrap(), VK_1, false);
    command(hwnd, ui::toolbar::CLOSE_TABS_AFTER);
    assert!(pump_until(WAIT, || names() == ["a"]), "{:?}", names());
    command(hwnd, ui::toolbar::REOPEN_TAB);
    command(hwnd, ui::toolbar::REOPEN_TAB);
    assert!(pump_until(WAIT, || names().len() == 3), "{:?}", names());
    command(hwnd, ui::toolbar::CLOSE_OTHER_TABS);
    assert!(pump_until(WAIT, || names().len() == 1), "{:?}", names());
    close(hwnd);
}

#[test]
fn split_tabs_keep_their_name_and_duplicate_with_both_panes() {
    let _desktop = desktop();
    let t = TempDir::new("split-tab");
    std::fs::create_dir_all(t.0.join("left")).unwrap();
    std::fs::create_dir_all(t.0.join("right").join("inside")).unwrap();
    let hwnd = open(&t.0);
    let left = list_of(hwnd);
    assert!(pump_until(WAIT, || rows(left) == ["left", "right"]));
    select_row(left, 1);
    command(hwnd, ui::CMD_OPEN_OTHER_PANE);
    let right = lists_in(hwnd).into_iter().find(|&h| h != left && h != ui::tab_list().unwrap()).unwrap();
    assert!(pump_until(WAIT, || rows(right) == ["inside"]));
    let label = tab_labels(hwnd);
    // Focusing the right pane leaves the tab named by the left one.
    key(left, VK_F6);
    assert!(pump_until(WAIT, || ui::active_list() == Some(right)));
    pump_until(Duration::from_millis(100), || false);
    assert_eq!(tab_labels(hwnd), label);
    // Duplicate copies both panes.
    ctrl_key(right, VK_K, true);
    assert!(pump_until(WAIT, || tab_labels(hwnd).len() == 2));
    assert!(
        pump_until(WAIT, || {
            let shown: Vec<_> = lists_in(hwnd)
                .into_iter()
                .filter(|&h| {
                    unsafe { IsWindowVisible(h) }.as_bool()
                        || unsafe { GetWindowLongPtrW(h, GWL_STYLE) } as u32 & WS_VISIBLE.0 != 0
                })
                .map(rows)
                .collect();
            shown.contains(&vec!["inside".to_string()])
                && shown.contains(&vec!["left".to_string(), "right".to_string()])
        }),
        "duplicate lost the second pane"
    );
    close(hwnd);
}

#[test]
fn a_new_tab_opens_last_on_this_pc_and_a_duplicate_beside_its_tab() {
    let t = TempDir::new("new-tab-end");
    for name in ["a", "b"] {
        std::fs::create_dir(t.0.join(name)).unwrap();
    }
    let hwnd = open(&t.0.join("a"));
    let names =
        || tab_labels(hwnd).iter().map(|l| l.split(" · ").next().unwrap().to_string()).collect::<Vec<_>>();
    ctrl_key(ui::active_list().unwrap(), VK_T, false);
    assert!(pump_until(WAIT, || names() == ["a", "This PC"]), "{:?}", names());
    navigate_to(hwnd, &t.0.join("b"));
    assert!(pump_until(WAIT, || names() == ["a", "b"]), "{:?}", names());
    ctrl_key(ui::active_list().unwrap(), VK_1, false);
    assert!(pump_until(WAIT, || ui_dir(hwnd).ends_with("a")));
    ctrl_key(ui::active_list().unwrap(), VK_K, true);
    assert!(pump_until(WAIT, || names() == ["a", "a", "b"]), "{:?}", names());
    ctrl_key(ui::active_list().unwrap(), VK_T, false);
    assert!(pump_until(WAIT, || names() == ["a", "a", "b", "This PC"]), "{:?}", names());
    close(hwnd);
}

#[test]
fn a_duplicated_tab_keeps_both_panes_history() {
    let _desktop = desktop();
    let t = TempDir::new("duplicate-history");
    for name in ["one", "two", "three", "four"] {
        std::fs::create_dir(t.0.join(name)).unwrap();
        std::fs::write(t.0.join(name).join(format!("{name}.txt")), "").unwrap();
    }
    let hwnd = open(&t.0.join("one"));
    let left = list_of(hwnd);
    assert!(pump_until(WAIT, || rows(left) == ["one.txt"]));
    navigate_to(hwnd, &t.0.join("two"));
    assert!(pump_until(WAIT, || rows(left) == ["two.txt"]));
    command(hwnd, ui::toolbar::DUPLICATE_TAB);
    let copy = ui::active_list().unwrap();
    assert!(copy != left && pump_until(WAIT, || rows(copy) == ["two.txt"]));
    alt_key(copy, VK_LEFT);
    assert!(pump_until(WAIT, || rows(copy) == ["one.txt"]), "Back in the copy: {:?}", rows(copy));
    alt_key(copy, VK_RIGHT);
    assert!(pump_until(WAIT, || rows(copy) == ["two.txt"]));

    // Split the copy, give its second pane a history too, and duplicate that.
    let before = lists_in(hwnd);
    command(hwnd, ui::toolbar::SPLIT);
    let right = lists_in(hwnd).into_iter().find(|l| !before.contains(l)).unwrap();
    key(copy, VK_F6);
    assert!(pump_until(WAIT, || ui::active_list() == Some(right)));
    navigate_to(hwnd, &t.0.join("three"));
    assert!(pump_until(WAIT, || rows(right) == ["three.txt"]));
    navigate_to(hwnd, &t.0.join("four"));
    assert!(pump_until(WAIT, || rows(right) == ["four.txt"]));
    key(right, VK_F6);
    assert!(pump_until(WAIT, || ui::active_list() == Some(copy)));
    let before = lists_in(hwnd);
    command(hwnd, ui::toolbar::DUPLICATE_TAB);
    let is_new_right = |l: &HWND| !before.contains(l) && rows(*l) == ["four.txt"];
    assert!(pump_until(WAIT, || lists_in(hwnd).iter().any(is_new_right)));
    let new_right = lists_in(hwnd).into_iter().find(is_new_right).unwrap();
    key(ui::active_list().unwrap(), VK_F6);
    assert!(pump_until(WAIT, || ui::active_list() == Some(new_right)));
    alt_key(new_right, VK_LEFT);
    assert!(pump_until(WAIT, || rows(new_right) == ["three.txt"]), "second pane: {:?}", rows(new_right));
    close(hwnd);
}

#[test]
fn middle_click_on_a_folder_opens_it_in_a_tab_behind() {
    let t = TempDir::new("middle-folder");
    std::fs::create_dir(t.0.join("sub")).unwrap();
    std::fs::write(t.0.join("file.txt"), "").unwrap();
    let hwnd = open(&t.0);
    let list = list_of(hwnd);
    assert!(pump_until(WAIT, || rows(list) == ["sub", "file.txt"]));
    let at = |row: usize| {
        let mut r = windows::Win32::Foundation::RECT { left: LVIR_LABEL as i32, ..Default::default() };
        unsafe {
            SendMessageW(list, LVM_GETITEMRECT, Some(WPARAM(row)), Some(LPARAM(&mut r as *mut _ as isize)))
        };
        LPARAM(((((r.top + r.bottom) / 2) << 16) | (r.left + 4)) as isize)
    };
    unsafe { PostMessageW(Some(list), WM_MBUTTONUP, WPARAM(0), at(1)) }.unwrap();
    pump_until(Duration::from_millis(200), || false);
    assert_eq!(tab_labels(hwnd).len(), 1, "a file doesn't open a tab");
    unsafe { PostMessageW(Some(list), WM_MBUTTONUP, WPARAM(0), at(0)) }.unwrap();
    assert!(pump_until(WAIT, || tab_labels(hwnd).len() == 2));
    assert!(pump_until(WAIT, || tab_labels(hwnd)[1].starts_with("sub · ")), "{:?}", tab_labels(hwnd));
    assert_eq!(rows(ui::active_list().unwrap()), ["sub", "file.txt"], "the current tab stays");
    close(hwnd);
}

#[test]
fn deep_paths_show_an_ellipsis_crumb_for_the_folders_left_out() {
    let t = TempDir::new("deep-crumbs");
    let deep = ["a", "b", "c", "d", "e", "f"].iter().fold(t.0.clone(), |p, n| p.join(n));
    std::fs::create_dir_all(&deep).unwrap();
    let hwnd = open(&t.0);
    let more = unsafe { FindWindowExW(Some(hwnd), None, w!("Button"), w!("…")) }.unwrap();
    let visible = |h: HWND| unsafe { GetWindowLongPtrW(h, GWL_STYLE) } as u32 & WS_VISIBLE.0 != 0;
    navigate_to(hwnd, &deep);
    assert!(pump_until(WAIT, || ui_dir(hwnd).ends_with("f")));
    assert!(pump_until(WAIT, || visible(more)), "a deep path shows \"…\"");
    navigate_to(hwnd, &t.0.join("a"));
    assert!(pump_until(WAIT, || ui_dir(hwnd).ends_with("a")));
    // fep-ui-deep-crumbs-N\a under %TEMP% is still deep; a drive root isn't.
    navigate_to(hwnd, Path::new("C:\\"));
    assert!(pump_until(WAIT, || !visible(more)), "a short path has no \"…\"");
    close(hwnd);
}

#[test]
fn splitting_fits_the_columns_and_saves_the_unsplit_name_width() {
    let t = TempDir::new("split-columns");
    std::fs::write(t.0.join("a.txt"), "").unwrap();
    let hwnd = open(&t.0);
    let list = list_of(hwnd);
    assert!(pump_until(WAIT, || rows(list) == ["a.txt"]));
    unsafe { SetWindowPos(hwnd, None, 0, 0, 1600, 700, SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOMOVE) }.unwrap();
    let widths = |l: HWND| {
        (0..4)
            .map(|c| unsafe { SendMessageW(l, LVM_GETCOLUMNWIDTH, Some(WPARAM(c)), None) }.0 as i32)
            .collect::<Vec<_>>()
    };
    let client = |l: HWND| {
        let mut r = windows::Win32::Foundation::RECT::default();
        unsafe { GetClientRect(l, &mut r) }.unwrap();
        r.right
    };
    let name = widths(list)[0];
    command(hwnd, ui::toolbar::SPLIT);
    let fitted = widths(list);
    assert!(fitted[0] < name, "{fitted:?}");
    assert!(fitted.iter().sum::<i32>() <= client(list), "{fitted:?} in {}", client(list));
    close_after_capturing_name(hwnd, name);
}

/// Closes a split window and checks the saved Name width is the unsplit one.
fn close_after_capturing_name(hwnd: HWND, name: i32) {
    close(hwnd);
    assert_eq!(ui::take_final_settings().unwrap().columns[0], name);
}

#[test]
fn unsplitting_restores_the_name_width() {
    let t = TempDir::new("unsplit-columns");
    std::fs::write(t.0.join("a.txt"), "").unwrap();
    let hwnd = open(&t.0);
    let list = list_of(hwnd);
    assert!(pump_until(WAIT, || rows(list) == ["a.txt"]));
    unsafe { SetWindowPos(hwnd, None, 0, 0, 1600, 700, SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOMOVE) }.unwrap();
    let width = || unsafe { SendMessageW(list, LVM_GETCOLUMNWIDTH, Some(WPARAM(0)), None) }.0 as i32;
    let name = width();
    command(hwnd, ui::toolbar::SPLIT);
    assert!(width() < name);
    command(hwnd, ui::toolbar::SPLIT);
    assert_eq!(width(), name);
    close(hwnd);
}

#[test]
fn the_command_palette_finds_commands_by_name_or_key_and_runs_them() {
    let _desktop = desktop();
    let t = TempDir::new("palette");
    let hwnd = open(&t.0);
    let list = list_of(hwnd);
    ctrl_key(list, VK_T, false);
    assert!(pump_until(WAIT, || tab_labels(hwnd).len() == 2));
    ctrl_key(ui::active_list().unwrap(), VK_P, true);
    assert!(pump_until(WAIT, || unsafe { FindWindowW(w!("KestrelPalette"), None) }.is_ok()));
    let palette = unsafe { FindWindowW(w!("KestrelPalette"), None) }.unwrap();
    let search = find(palette, w!("Edit"));
    let commands = find(palette, w!("SysListView32"));
    assert!(rows(commands).len() > 40, "every command is listed");
    // A key finds its command, and the shortcut column shows it.
    type_into(search, "ctrl+w");
    assert!(
        pump_until(WAIT, || rows(commands).first().is_some_and(|r| r == "Tabs: Close tab")),
        "{:?}",
        rows(commands)
    );
    type_into(search, "close tab");
    assert!(pump_until(WAIT, || rows(commands).first().is_some_and(|r| r == "Tabs: Close tab")));
    key(search, VK_RETURN);
    assert!(pump_until(WAIT, || tab_labels(hwnd).len() == 1), "Enter ran the command");
    assert!(unsafe { FindWindowW(w!("KestrelPalette"), None) }.is_err(), "and closed the palette");
    close(hwnd);
}

#[test]
fn sort_and_group_commands_set_rather_than_toggle() {
    let t = TempDir::new("sort-group");
    std::fs::write(t.0.join("a.txt"), "").unwrap();
    std::fs::write(t.0.join("b.txt"), "").unwrap();
    let hwnd = open(&t.0);
    let list = list_of(hwnd);
    assert!(pump_until(WAIT, || rows(list) == ["a.txt", "b.txt"]));
    command(hwnd, ui::toolbar::SORT_DOWN);
    assert!(pump_until(WAIT, || rows(list) == ["b.txt", "a.txt"]));
    command(hwnd, ui::toolbar::SORT_DOWN);
    assert!(pump_until(WAIT, || rows(list) == ["b.txt", "a.txt"]), "a second Descending keeps it");
    command(hwnd, ui::toolbar::SORT_UP);
    assert!(pump_until(WAIT, || rows(list) == ["a.txt", "b.txt"]));
    command(hwnd, ui::toolbar::GROUP_DATE);
    assert!(pump_until(WAIT, || !group_headers(list).is_empty()));
    command(hwnd, ui::toolbar::GROUP_DATE);
    assert!(pump_until(WAIT, || !group_headers(list).is_empty()), "a second Date keeps the groups");
    command(hwnd, ui::toolbar::GROUP_NONE);
    let grouped = || unsafe { SendMessageW(list, LVM_ISGROUPVIEWENABLED, None, None) }.0 != 0;
    assert!(pump_until(WAIT, || !grouped()));
    close(hwnd);
}

#[test]
fn settings_hide_extensions_and_change_date_style_at_once() {
    let _desktop = desktop();
    let t = TempDir::new("prefs-files");
    std::fs::create_dir(t.0.join("sub.d")).unwrap();
    std::fs::write(t.0.join("report.pdf"), "").unwrap();
    std::fs::write(t.0.join(".gitignore"), "").unwrap();
    let hwnd = open(&t.0);
    let list = list_of(hwnd);
    assert!(pump_until(WAIT, || rows(list) == ["sub.d", ".gitignore", "report.pdf"]), "{:?}", rows(list));
    command(hwnd, ui::toolbar::SETTINGS);
    let dialog = unsafe { FindWindowW(w!("KestrelSettings"), None) }.unwrap();
    let field = |id| unsafe { GetDlgItem(Some(dialog), id) }.unwrap();
    unsafe {
        SendMessageW(field(46), BM_SETCHECK, Some(WPARAM(0)), None); // file name extensions
        SendMessageW(field(53), CB_SETCURSEL, Some(WPARAM(2)), None); // ISO dates
    }
    command(dialog, 3); // Apply
    let reset = || kestrel::prefs::set(kestrel::prefs::Prefs::default());
    let shown = pump_until(WAIT, || rows(list) == ["sub.d", ".gitignore", "report"]);
    let date = cell(list, 2, 1);
    command(dialog, IDCANCEL.0 as usize);
    close(hwnd);
    reset();
    assert!(shown, "folders and dot-files keep their names; files lose the extension: {:?}", rows(list));
    let iso = date.len() == 16 && date.as_bytes()[4] == b'-' && date.as_bytes()[10] == b' ';
    assert!(iso, "{date}");
}

#[test]
fn settings_save_on_this_pc_and_with_a_hidden_column() {
    let _desktop = desktop();
    let t = TempDir::new("column-widths");
    std::fs::write(t.0.join("a.txt"), "").unwrap();
    let hwnd = open(&t.0);
    let list = list_of(hwnd);
    assert!(pump_until(WAIT, || rows(list) == ["a.txt"]));
    let widths = || -> Vec<isize> {
        (0..4).map(|i| unsafe { SendMessageW(list, LVM_GETCOLUMNWIDTH, Some(WPARAM(i)), None) }.0).collect()
    };
    let apply = |change: &dyn Fn(HWND)| {
        command(hwnd, ui::toolbar::SETTINGS);
        let dialog = unsafe { FindWindowW(w!("KestrelSettings"), None) }.unwrap();
        change(dialog);
        command(dialog, IDOK.0 as usize);
        let closed = !unsafe { IsWindow(Some(dialog)) }.as_bool();
        if !closed {
            command(dialog, IDCANCEL.0 as usize);
        }
        closed
    };
    // Type hidden from the header menu.
    unsafe { SendMessageW(list, LVM_SETCOLUMNWIDTH, Some(WPARAM(2)), Some(LPARAM(0))) };
    let before = widths();
    assert!(before[0] > 0 && before[2] == 0, "{before:?}");
    assert!(apply(&|_| ()), "Settings refused a hidden column");
    assert_eq!(widths(), before);

    // This PC shows tiles, where the list reports every width as 0.
    navigate_to(hwnd, Path::new("this pc"));
    let view = || unsafe { SendMessageW(list, LVM_GETVIEW, None, None) }.0 as u32;
    assert!(pump_until(WAIT, || view() == LV_VIEW_TILE));
    assert!(apply(&|_| ()), "Settings refused This PC's widths");
    let date = |dialog| unsafe { GetDlgItem(Some(dialog), 17) }.unwrap(); // COLUMN + 1
    assert!(apply(&|dialog| type_into(date(dialog), "222")));
    navigate_to(hwnd, &t.0);
    assert!(pump_until(WAIT, || view() == LV_VIEW_DETAILS));
    assert_eq!(widths(), [before[0], 222, 0, before[3]]);

    navigate_to(hwnd, Path::new("this pc"));
    assert!(pump_until(WAIT, || view() == LV_VIEW_TILE));
    close(hwnd);
    let saved = ui::take_final_settings().unwrap().columns;
    assert_eq!(saved[..4], [before[0] as i32, 222, 0, before[3] as i32]);
}

#[test]
fn the_keyboard_page_binds_a_command_to_new_keys() {
    let _desktop = desktop();
    let t = TempDir::new("prefs-keys");
    let hwnd = open(&t.0);
    command(hwnd, ui::toolbar::SETTINGS);
    let dialog = unsafe { FindWindowW(w!("KestrelSettings"), None) }.unwrap();
    let field = |id| unsafe { GetDlgItem(Some(dialog), id) }.unwrap();
    let commands = field(62);
    let row = rows(commands).iter().position(|r| r == "Tabs: New tab").expect("New tab is listed");
    select_row(commands, row);
    // Ctrl+Q in the key box: HKM_SETHOTKEY takes the key and HOTKEYF_CONTROL (2) above it.
    unsafe { SendMessageW(field(63), WM_USER + 1, Some(WPARAM(b'Q' as usize | (2 << 8))), None) };
    command(dialog, 64); // Assign
    assert!(cell(commands, row, 1).starts_with("Ctrl+Q"), "{}", cell(commands, row, 1));
    command(dialog, IDOK.0 as usize);
    ctrl_key(list_of(hwnd), VK_Q, false);
    let opened = pump_until(WAIT, || tab_labels(hwnd).len() == 2);
    close(hwnd);
    kestrel::keys::save(&[]).unwrap();
    assert!(opened, "Ctrl+Q opened a tab without a restart");
}

#[test]
fn split_panes_copy_move_swap_and_mirror() {
    let _desktop = desktop();
    let t = TempDir::new("panes");
    std::fs::create_dir_all(t.0.join("from").join("sub")).unwrap();
    std::fs::create_dir(t.0.join("to")).unwrap();
    std::fs::write(t.0.join("to").join("old.txt"), "").unwrap();
    for name in ["a.txt", "b.txt"] {
        std::fs::write(t.0.join("from").join(name), name).unwrap();
    }
    let hwnd = open(&t.0);
    let left = list_of(hwnd);
    assert!(pump_until(WAIT, || rows(left) == ["from", "to"]));
    // Open in other pane splits the view and shows the folder on the other side.
    select_row(left, 1);
    command(hwnd, ui::CMD_OPEN_OTHER_PANE);
    let right = lists_in(hwnd).into_iter().find(|&h| h != left).unwrap();
    assert!(pump_until(WAIT, || rows(right) == ["old.txt"] && rows(left) == ["from", "to"]));
    navigate_to(hwnd, &t.0.join("from"));
    assert!(pump_until(WAIT, || rows(left) == ["sub", "a.txt", "b.txt"]));
    select_row(left, 1);
    command(hwnd, ui::CMD_COPY_TO_OTHER);
    assert!(pump_until(WAIT, || rows(right) == ["a.txt", "old.txt"]), "{:?}", rows(right));
    assert!(t.0.join("from").join("a.txt").exists());
    // Only b.txt: a.txt is in the other folder now, and Windows would ask before replacing it.
    let none = LVITEMW { stateMask: LVIS_SELECTED, ..Default::default() };
    unsafe {
        SendMessageW(
            left,
            LVM_SETITEMSTATE,
            Some(WPARAM(usize::MAX)),
            Some(LPARAM(&none as *const _ as isize)),
        )
    };
    select_row(left, 2);
    command(hwnd, ui::CMD_MOVE_TO_OTHER);
    assert!(
        pump_until(WAIT, || rows(right) == ["a.txt", "b.txt", "old.txt"] && rows(left) == ["sub", "a.txt"])
    );
    // Swap: the panes change sides and keep their folders.
    let x = |h: HWND| {
        let mut r = windows::Win32::Foundation::RECT::default();
        unsafe { GetWindowRect(h, &mut r) }.unwrap();
        r.left
    };
    assert!(x(left) < x(right));
    command(hwnd, ui::toolbar::SWAP_PANES);
    assert!(x(left) > x(right));
    assert_eq!(rows(left), ["sub", "a.txt"]);
    // Mirror: the other pane shows the active pane's folder.
    command(hwnd, ui::toolbar::MIRROR_PANE);
    assert!(pump_until(WAIT, || rows(right) == ["sub", "a.txt"]));
    close(hwnd);
    assert!(pump_until(WAIT, || ui::running_operations() == 0));
}

#[test]
fn operation_status_shows_destination_and_completion() {
    let t = TempDir::new("operation-history");
    kestrel::ops::run(&kestrel::ops::Op::NewFolder { dir: t.0.clone() }, kestrel::ops::Mode::Silent).unwrap();
    let hwnd = open(&t.0);
    command(hwnd, ui::toolbar::OPERATIONS);
    let dialog = unsafe { FindWindowW(w!("KestrelOperations"), None) }.unwrap();
    let edit = unsafe { GetDlgItem(Some(dialog), 30) }.unwrap();
    let text = window_text_of(edit);
    assert!(text.contains("Completed") && text.contains(&t.0.display().to_string()), "{text}");
    command(dialog, IDCANCEL.0 as usize);
    close(hwnd);
}

#[test]
#[ignore = "diagnostic: copies 250 executables and measures shell icon queue latency"]
fn executable_icons_catch_up_after_scrolling() {
    let t = TempDir::new("icon-scroll");
    let source = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("notepad.exe");
    for i in 0..250 {
        std::fs::copy(&source, t.0.join(format!("app-{i:03}.exe"))).unwrap();
    }
    let hwnd = open(&t.0);
    let list = list_of(hwnd);
    assert!(pump_until(WAIT, || rows(list).len() == 250));
    let _com = unsafe {
        windows::Win32::System::Com::CoInitializeEx(
            None,
            windows::Win32::System::Com::COINIT_APARTMENTTHREADED,
        )
    };
    let expected = kestrel::icons::file_icon(&t.0.join("app-249.exe")).unwrap();
    let started = std::time::Instant::now();
    for row in 0..250 {
        item_image(list, row);
    }
    let hint = NMLVCACHEHINT { hdr: hdr(list, LVN_ODCACHEHINT), iFrom: 249, iTo: 249 };
    notify(hwnd, hint);
    assert!(pump_until(Duration::from_secs(20), || item_image(list, 249) == expected));
    eprintln!("250 executable requests; last visible icon ready after {:?}", started.elapsed());
    close(hwnd);
}

#[test]
fn narrow_window_keeps_toolbar_buttons_inside_the_client_area() {
    let _desktop = desktop();
    let t = TempDir::new("narrow");
    let hwnd = open(&t.0);
    unsafe {
        SetWindowPos(hwnd, None, 20, 20, 380, 420, SWP_NOZORDER | SWP_NOACTIVATE).unwrap();
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
    }
    command(hwnd, ui::toolbar::SPLIT);
    command(hwnd, ui::toolbar::PREVIEW);
    let mut rect = windows::Win32::Foundation::RECT::default();
    unsafe {
        GetClientRect(hwnd, &mut rect).unwrap();
    }
    let mut edge = windows::Win32::Foundation::POINT { x: rect.right, y: 0 };
    unsafe {
        windows::Win32::Graphics::Gdi::ClientToScreen(hwnd, &mut edge).unwrap();
    }
    let mut after = None;
    while let Ok(button) = unsafe { FindWindowExW(Some(hwnd), after, w!("Button"), None) } {
        if unsafe { IsWindowVisible(button) }.as_bool() {
            let mut bounds = windows::Win32::Foundation::RECT::default();
            unsafe {
                GetWindowRect(button, &mut bounds).unwrap();
            }
            assert!(bounds.right <= edge.x, "{} extends outside the window", window_text_of(button));
        }
        after = Some(button);
    }
    close(hwnd);
}

#[test]
fn closing_a_window_does_not_interrupt_its_copy() {
    use windows::Win32::System::Ole::DROPEFFECT;
    use windows::Win32::System::SystemServices::MODIFIERKEYS_FLAGS;
    let t = TempDir::new("close-copy");
    let source = TempDir::new("close-copy-source");
    let bytes = vec![123u8; 8 * 1024 * 1024];
    std::fs::write(source.0.join("payload.bin"), &bytes).unwrap();
    let hwnd = open(&t.0);
    let list = list_of(hwnd);
    assert!(pump_until(WAIT, || status_text(hwnd).starts_with("0 items")));
    let mut rect = windows::Win32::Foundation::RECT::default();
    unsafe {
        GetWindowRect(list, &mut rect).unwrap();
    }
    let point = windows::Win32::Foundation::POINTL { x: rect.left + 30, y: rect.top + 70 };
    let target = ui::drop_target().unwrap();
    let data = kestrel::dnd::data_object(&[source.0.join("payload.bin")]).unwrap();
    let mut effect = DROPEFFECT(kestrel::dnd::COPY);
    let keys = MODIFIERKEYS_FLAGS(kestrel::dnd::MK_CONTROL);
    unsafe {
        target.DragEnter(&data, keys, point, &mut effect).unwrap();
        target.Drop(&data, keys, point, &mut effect).unwrap();
    }
    close(hwnd);
    assert!(pump_until(Duration::from_secs(15), || ui::running_operations() == 0));
    assert_eq!(std::fs::read(t.0.join("payload.bin")).unwrap(), bytes);
    assert!(source.0.join("payload.bin").exists());
}

#[test]
#[ignore = "diagnostic: writes visual review bitmaps under target/ui-review"]
fn render_review_windows() {
    use windows::Win32::Graphics::Gdi::*;
    use windows::Win32::Storage::Xps::{PRINT_WINDOW_FLAGS, PrintWindow};
    fn capture(hwnd: HWND, path: &Path) {
        unsafe {
            let mut rect = windows::Win32::Foundation::RECT::default();
            GetClientRect(hwnd, &mut rect).unwrap();
            let (width, height) = (rect.right, rect.bottom);
            let screen = GetDC(None);
            let dc = CreateCompatibleDC(Some(screen));
            let bitmap = CreateCompatibleBitmap(screen, width, height);
            let previous = SelectObject(dc, HGDIOBJ(bitmap.0));
            assert!(PrintWindow(hwnd, dc, PRINT_WINDOW_FLAGS(3)).as_bool());
            SelectObject(dc, previous);
            let mut info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: width,
                    biHeight: -height,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut pixels = vec![0u8; width as usize * height as usize * 4];
            assert_eq!(
                GetDIBits(
                    dc,
                    bitmap,
                    0,
                    height as u32,
                    Some(pixels.as_mut_ptr() as _),
                    &mut info,
                    DIB_RGB_COLORS
                ),
                height
            );
            let mut bytes = b"BM".to_vec();
            bytes.extend((54 + pixels.len() as u32).to_le_bytes());
            bytes.extend([0u8; 4]);
            bytes.extend(54u32.to_le_bytes());
            bytes.extend(std::slice::from_raw_parts(&info.bmiHeader as *const _ as *const u8, 40));
            bytes.extend(pixels);
            std::fs::write(path, bytes).unwrap();
            let _ = DeleteObject(HGDIOBJ(bitmap.0));
            let _ = DeleteDC(dc);
            ReleaseDC(None, screen);
        }
    }
    let _desktop = desktop();
    let t = TempDir::new("visual");
    for folder in ["Documents", "Pictures", "Projects"] {
        std::fs::create_dir(t.0.join(folder)).unwrap();
    }
    std::fs::write(t.0.join("Read me.txt"), "Preview text\r\nKestrel navigation review.").unwrap();
    let out = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/ui-review");
    std::fs::create_dir_all(&out).unwrap();
    for (name, theme) in
        [("light", kestrel::theme::ThemeChoice::Light), ("dark", kestrel::theme::ThemeChoice::Dark)]
    {
        let settings = kestrel::settings::Settings { theme, dual_pane: true, ..Default::default() };
        ui::init_process().unwrap();
        let hwnd = ui::create_main_window(&t.0, &settings).unwrap();
        unsafe {
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        }
        assert!(pump_until(WAIT, || rows(ui::active_list().unwrap()).len() == 4));
        pump_until(Duration::from_millis(250), || false);
        capture(hwnd, &out.join(format!("{name}-main.bmp")));
        command(hwnd, 240); // new tab
        command(hwnd, ui::toolbar::VERTICAL_TABS);
        pump_until(Duration::from_millis(250), || false);
        capture(hwnd, &out.join(format!("{name}-vertical.bmp")));
        command(hwnd, ui::toolbar::TABS_COLLAPSE);
        pump_until(Duration::from_millis(250), || false);
        capture(hwnd, &out.join(format!("{name}-collapsed.bmp")));
        unsafe { SendMessageW(ui::tab_list().unwrap(), WM_TIMER, Some(WPARAM(7)), None) };
        pump_until(Duration::from_millis(250), || false);
        capture(hwnd, &out.join(format!("{name}-peek.bmp")));
        unsafe { SendMessageW(ui::tab_list().unwrap(), WM_MOUSELEAVE, None, None) };
        command(hwnd, ui::toolbar::TABS_COLLAPSE);
        command(hwnd, ui::toolbar::VERTICAL_TABS);
        command(hwnd, ui::toolbar::GRID);
        pump_until(Duration::from_millis(500), || false);
        capture(hwnd, &out.join(format!("{name}-grid.bmp")));
        command(hwnd, ui::toolbar::DETAILS);
        command(hwnd, ui::toolbar::SETTINGS);
        let settings = unsafe { FindWindowW(w!("KestrelSettings"), None) }.unwrap();
        let pages = unsafe { GetDlgItem(Some(settings), 5) }.unwrap();
        for page in 0..7 {
            unsafe {
                SendMessageW(pages, TCM_SETCURSEL, Some(WPARAM(page)), None);
            }
            notify(settings, hdr(pages, TCN_SELCHANGE));
            pump_until(Duration::from_millis(100), || false);
            capture(settings, &out.join(format!("{name}-settings-{page}.bmp")));
        }
        command(settings, IDCANCEL.0 as usize);
        key(ui::active_list().unwrap(), VK_F1);
        assert!(pump_until(WAIT, || unsafe { FindWindowW(w!("KestrelShortcuts"), None) }.is_ok()));
        let guide = unsafe { FindWindowW(w!("KestrelShortcuts"), None) }.unwrap();
        capture(guide, &out.join(format!("{name}-shortcuts.bmp")));
        command(guide, IDCANCEL.0 as usize);
        close(hwnd);
    }
}

#[test]
fn sign_out_saves_the_open_windows() {
    let data = kestrel::crash::data_dir();
    assert!(
        data.starts_with(env!("CARGO_TARGET_TMPDIR").trim_end_matches("tmp")),
        "set LOCALAPPDATA as in HANDOFF.md"
    );
    let t = TempDir::new("sign-out");
    kestrel::session::begin();
    let hwnd = open(&t.0);
    let _ = std::fs::remove_file(data.join("session.txt"));
    unsafe { SendMessageW(hwnd, WM_QUERYENDSESSION, None, None) };
    let saved = kestrel::session::restored();
    close(hwnd);
    assert!(saved.iter().any(|s| s.last_folder.as_deref() == Some(t.0.as_path())), "{saved:?}");
}

// ---- group by date ----

/// Header texts of the list's groups, in order.
fn group_headers(list: HWND) -> Vec<String> {
    let n = unsafe { SendMessageW(list, LVM_GETGROUPCOUNT, None, None) }.0 as usize;
    (0..n)
        .map(|i| {
            let mut buf = [0u16; 64];
            let mut g = LVGROUP {
                cbSize: size_of::<LVGROUP>() as u32,
                mask: LVGF_HEADER,
                pszHeader: PWSTR(buf.as_mut_ptr()),
                cchHeader: buf.len() as i32,
                ..Default::default()
            };
            unsafe {
                SendMessageW(
                    list,
                    LVM_GETGROUPINFOBYINDEX,
                    Some(WPARAM(i)),
                    Some(LPARAM(&mut g as *mut _ as isize)),
                )
            };
            String::from_utf16_lossy(&buf[..buf.iter().position(|&c| c == 0).unwrap_or(0)])
        })
        .collect()
}

#[test]
fn group_by_date_heads_sections_and_is_remembered_per_folder() {
    let t = TempDir::new("group");
    let old = std::time::SystemTime::now() - Duration::from_secs(3 * 365 * 24 * 3600);
    std::fs::write(t.0.join("a-old.txt"), "").unwrap();
    std::fs::File::options().write(true).open(t.0.join("a-old.txt")).unwrap().set_modified(old).unwrap();
    std::fs::write(t.0.join("b-new.txt"), "").unwrap();
    let hwnd = open(&t.0);
    let list = list_of(hwnd);
    assert!(pump_until(WAIT, || rows(list) == ["a-old.txt", "b-new.txt"]));
    assert_eq!(unsafe { SendMessageW(list, LVM_ISGROUPVIEWENABLED, None, None) }.0, 0);

    command(hwnd, ui::toolbar::GROUP);
    // Rows re-sort into the groups, newest first, so row order is what the list shows.
    assert!(pump_until(WAIT, || rows(list) == ["b-new.txt", "a-old.txt"]), "{:?}", rows(list));
    assert_eq!(unsafe { SendMessageW(list, LVM_ISGROUPVIEWENABLED, None, None) }.0, 1);
    assert_eq!(group_headers(list), ["Today", "A long time ago"]);

    std::fs::write(t.0.join("c-new.txt"), "").unwrap();
    assert!(pump_until(WAIT, || rows(list) == ["b-new.txt", "c-new.txt", "a-old.txt"]), "{:?}", rows(list));
    assert_eq!(group_headers(list), ["Today", "A long time ago"]);

    close(hwnd);
    let saved = ui::take_final_settings().unwrap();
    assert_eq!(saved.grouped, std::slice::from_ref(&t.0));

    // Reopened with those settings, the folder comes back grouped; toggling again ungroups it.
    let hwnd = ui::create_main_window(&t.0, &saved).unwrap();
    let list = list_of(hwnd);
    assert!(pump_until(WAIT, || rows(list) == ["b-new.txt", "c-new.txt", "a-old.txt"]), "{:?}", rows(list));
    assert_eq!(unsafe { SendMessageW(list, LVM_ISGROUPVIEWENABLED, None, None) }.0, 1);
    command(hwnd, ui::toolbar::GROUP);
    assert!(pump_until(WAIT, || rows(list) == ["a-old.txt", "b-new.txt", "c-new.txt"]), "{:?}", rows(list));
    assert_eq!(unsafe { SendMessageW(list, LVM_ISGROUPVIEWENABLED, None, None) }.0, 0);
    close(hwnd);
}

#[test]
fn seven_zip_commands_compress_and_extract() {
    use kestrel::sevenzip::{ACTIONS, Action};
    if kestrel::sevenzip::install_dir().is_none() {
        return; // 7-Zip isn't installed here: its menu doesn't show either.
    }
    let _desktop = desktop();
    let t = TempDir::new("7zip");
    std::fs::write(t.0.join("notes.txt"), "seven").unwrap();
    let hwnd = open(&t.0);
    let list = list_of(hwnd);
    assert!(pump_until(WAIT, || rows(list) == ["notes.txt"]));
    let run = |action| command(hwnd, ui::CMD_7ZIP + ACTIONS.iter().position(|a| *a == action).unwrap());
    select_row(list, 0);
    run(Action::AddZip);
    let slow = Duration::from_secs(30);
    assert!(pump_until(slow, || rows(list) == ["notes.txt", "notes.zip"]), "{:?}", rows(list));
    std::fs::remove_file(t.0.join("notes.txt")).unwrap();
    assert!(pump_until(WAIT, || rows(list) == ["notes.zip"]));
    select_row(list, 0);
    run(Action::ExtractToFolder);
    let out = t.0.join("notes").join("notes.txt");
    assert!(pump_until(slow, || std::fs::read_to_string(&out).is_ok_and(|s| s == "seven")));
    close(hwnd);
}

#[test]
fn columns_show_the_parents_and_picking_one_opens_it() {
    let t = TempDir::new("columns");
    for dir in [r"a\b\c", r"a\b\other", r"a\sibling"] {
        std::fs::create_dir_all(t.0.join(dir)).unwrap();
    }
    std::fs::write(t.0.join(r"a\b\c\inside.txt"), "").unwrap();
    std::fs::write(t.0.join(r"a\b\other\there.txt"), "").unwrap();
    let hwnd = open(&t.0.join(r"a\b\c"));
    let list = list_of(hwnd);
    assert!(pump_until(WAIT, || rows(list) == ["inside.txt"]));
    command(hwnd, ui::toolbar::COLUMNS_VIEW);
    // The test window itself stays hidden: check the controls' own visible flag.
    let shown = |w: HWND| unsafe { GetWindowLongW(w, GWL_STYLE) } as u32 & WS_VISIBLE.0 != 0;
    let strip = unsafe { FindWindowExW(Some(hwnd), None, w!("KestrelColumnStrip"), None) }.unwrap();
    // One column per parent up to the drive, left to right; the last two are a and b.
    let columns = || -> Vec<HWND> {
        (0..64)
            .map_while(|i| unsafe { GetDlgItem(Some(strip), 100 + i) }.ok())
            .filter(|&c| shown(c))
            .collect()
    };
    let from_end = |k: usize| {
        let all = columns();
        all[all.len() - 1 - k]
    };
    // Each column is a list view like the file list: its rows, and which one is selected. The
    // folder on the path is tinted, not selected: none is, until a click.
    let items = |lv: HWND| -> (Vec<String>, isize) {
        let selected = unsafe {
            SendMessageW(lv, LVM_GETNEXTITEM, Some(WPARAM(usize::MAX)), Some(LPARAM(LVNI_SELECTED as isize)))
        };
        (rows(lv), selected.0)
    };
    let names = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    let depth = t.0.join(r"a\b").components().count() - 1;
    assert!(pump_until(WAIT, || columns().len() == depth), "{} columns for {depth} parents", columns().len());
    assert!(
        pump_until(WAIT, || items(from_end(0)) == (names(&["c", "other"]), -1)),
        "{:?}",
        items(from_end(0))
    );
    assert!(
        pump_until(WAIT, || items(from_end(1)) == (names(&["b", "sibling"]), -1)),
        "{:?}",
        items(from_end(1))
    );
    assert!(!rows(columns()[0]).is_empty(), "the drive's own folders in the first column");

    // The strip starts at its right end, by the file list; Shift+wheel scrolls it back.
    let position = || {
        let mut info =
            SCROLLINFO { cbSize: size_of::<SCROLLINFO>() as u32, fMask: SIF_ALL, ..Default::default() };
        unsafe { GetScrollInfo(strip, SB_HORZ, &mut info) }.unwrap();
        (info.nPos, info.nMax + 1 - info.nPage as i32)
    };
    let (at, end) = position();
    assert!(end > 0, "deep temp folders don't fit: the strip scrolls");
    assert_eq!(at, end);
    let shift_wheel_up =
        WPARAM(((120u16 as usize) << 16) | windows::Win32::System::SystemServices::MK_SHIFT.0 as usize);
    unsafe { SendMessageW(from_end(0), WM_MOUSEWHEEL, Some(shift_wheel_up), Some(LPARAM(0))) };
    assert!(position().0 < end, "{:?}", position());

    // Picking "other" in b's column opens it; the columns keep the same parents and the strip
    // goes back to its right end.
    select_row(from_end(0), 1);
    assert!(pump_until(WAIT, || rows(list) == ["there.txt"]), "{:?}", rows(list));
    assert!(
        pump_until(WAIT, || items(from_end(0)) == (names(&["c", "other"]), -1)),
        "{:?}",
        items(from_end(0))
    );
    assert!(pump_until(WAIT, || position().0 == position().1));

    // Off again: the strip hides, and the window remembers it's off.
    command(hwnd, ui::toolbar::COLUMNS_VIEW);
    assert!(pump_until(WAIT, || !shown(strip)));
    close(hwnd);
    assert!(!ui::take_final_settings().unwrap().column_view);
}
