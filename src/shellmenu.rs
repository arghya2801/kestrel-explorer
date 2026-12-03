//! Windows' full right-click menu (Open with, Send to, Properties, and every
//! installed add-on), shown by a helper copy of this program. Third-party menu
//! handlers are a common cause of crashes and hangs; in a helper process they
//! can only take down the helper, never the window you're browsing in.

use std::cell::RefCell;
use std::ffi::OsString;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    CMF_EXPLORE, CMF_NORMAL, CMIC_MASK_PTINVOKE, CMINVOKECOMMANDINFO, CMINVOKECOMMANDINFOEX, DEFCONTEXTMENU,
    GCS_VERBW, IContextMenu, IContextMenu2, IContextMenu3, ILFindLastID, ILFree, IQueryAssociations,
    IShellFolder, SHBindToParent, SHCreateDefaultContextMenu, SHGetDesktopFolder, SHParseDisplayName,
};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{BOOL, HSTRING, Interface, PCSTR, PCWSTR, Result, w};

use crate::crash;

pub const MENU_FLAG: &str = "--shell-menu";
/// Prints the menu's items instead of showing it (used by tests).
pub const LIST_FLAG: &str = "--shell-menu-list";
/// Opens the Properties sheet instead of the menu (Alt+Enter); same arguments as `MENU_FLAG`.
pub const PROPERTIES_FLAG: &str = "--shell-properties";
const FIRST_ID: u32 = 1;
/// Not in this version of the bindings; same value as SEE_MASK_UNICODE.
const CMIC_MASK_UNICODE: u32 = 0x4000;
const LAST_ID: u32 = 0x7FFF;
/// The helper never lingers longer than this, whatever a command left open.
const MAX_LINGER: Duration = Duration::from_secs(3600);
/// How long a chosen command gets to open its first window.
const FIRST_WINDOW_GRACE: Duration = Duration::from_secs(5);

pub fn helper_args(x: i32, y: i32, paths: &[PathBuf]) -> Vec<OsString> {
    let mut args: Vec<OsString> = vec![MENU_FLAG.into(), x.to_string().into(), y.to_string().into()];
    args.extend(paths.iter().map(|p| p.as_os_str().to_owned()));
    args
}

pub fn parse_helper_args(args: &[OsString]) -> Option<(i32, i32, Vec<PathBuf>)> {
    let (flag, rest) = args.split_first()?;
    if flag != MENU_FLAG {
        return None;
    }
    let num = |i: usize| rest.get(i)?.to_str()?.parse::<i32>().ok();
    let (x, y) = (num(0)?, num(1)?);
    let paths: Vec<PathBuf> = rest.get(2..)?.iter().map(PathBuf::from).collect();
    (!paths.is_empty()).then_some((x, y, paths))
}

/// Shows the full menu for `paths` at screen point (x, y) in a helper process. Doesn't wait.
pub fn launch(x: i32, y: i32, paths: &[PathBuf], properties: bool) -> std::io::Result<()> {
    // The helper must be allowed to come to the front, or its menu won't close properly.
    unsafe {
        let _ = AllowSetForegroundWindow(ASFW_ANY);
    }
    let mut args = helper_args(x, y, paths);
    if properties {
        args[0] = PROPERTIES_FLAG.into();
    }
    std::process::Command::new(std::env::current_exe()?).args(args).spawn().map(drop)
}

/// Item ID lists, freed on drop.
struct Pidls(Vec<*mut ITEMIDLIST>);
impl Drop for Pidls {
    fn drop(&mut self) {
        for &p in &self.0 {
            unsafe { ILFree(Some(p)) };
        }
    }
}

struct Menu {
    cm: IContextMenu,
    menu: HMENU,
    _pidls: Pidls,
}
impl Drop for Menu {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyMenu(self.menu);
        }
    }
}

/// The shell's menu for `paths`. Items in one folder get that folder's menu. Items from
/// several folders (search results) get the desktop's, which takes each item's full ID.
fn build(paths: &[PathBuf], owner: HWND) -> Result<Menu> {
    let mut pidls = Pidls(Vec::new());
    unsafe {
        for p in paths {
            let mut pidl = std::ptr::null_mut();
            SHParseDisplayName(&HSTRING::from(p.as_os_str()), None, &mut pidl, 0, None)?;
            pidls.0.push(pidl);
        }
        let folder: IShellFolder = SHBindToParent(pidls.0[0], None)?;
        let cm: IContextMenu = if paths.iter().all(|p| p.parent() == paths[0].parent()) {
            let children: Vec<*const ITEMIDLIST> =
                pidls.0.iter().map(|&p| ILFindLastID(p) as *const _).collect();
            folder.GetUIObjectOf(owner, &children, None)?
        } else {
            // Handlers are chosen by the first item's type, as Explorer does for a mixed selection.
            let assoc: IQueryAssociations =
                folder.GetUIObjectOf(owner, &[ILFindLastID(pidls.0[0]) as *const _], None)?;
            let mut dcm = DEFCONTEXTMENU {
                hwnd: owner,
                psf: std::mem::ManuallyDrop::new(Some(SHGetDesktopFolder()?)),
                cidl: pidls.0.len() as u32,
                apidl: pidls.0.as_mut_ptr(),
                punkAssociationInfo: std::mem::ManuallyDrop::new(Some(assoc.cast()?)),
                ..Default::default()
            };
            let cm = SHCreateDefaultContextMenu(&dcm);
            std::mem::ManuallyDrop::drop(&mut dcm.psf);
            std::mem::ManuallyDrop::drop(&mut dcm.punkAssociationInfo);
            cm?
        };
        let menu = CreatePopupMenu()?;
        let menu = Menu { cm, menu, _pidls: pidls };
        menu.cm.QueryContextMenu(menu.menu, 0, FIRST_ID, LAST_ID, CMF_NORMAL | CMF_EXPLORE).ok()?;
        Ok(menu)
    }
}

/// The top-level item names of the menu for `paths`.
pub fn menu_items(paths: &[PathBuf]) -> Result<Vec<String>> {
    let menu = build(paths, HWND::default())?;
    let mut items = Vec::new();
    unsafe {
        for i in 0..GetMenuItemCount(Some(menu.menu)).max(0) {
            let mut buf = [0u16; 256];
            let n = GetMenuStringW(menu.menu, i as u32, Some(&mut buf), MF_BYPOSITION);
            if n > 0 {
                items.push(String::from_utf16_lossy(&buf[..n as usize]).replace('&', ""));
            }
        }
    }
    Ok(items)
}

thread_local! {
    /// Menu handlers that draw their own items (Send to, Open with) need these messages.
    static HANDLER: RefCell<Option<(Option<IContextMenu3>, Option<IContextMenu2>)>> = const { RefCell::new(None) };
}

extern "system" fn host_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    crash::guard(|| {
        if matches!(msg, WM_INITMENUPOPUP | WM_DRAWITEM | WM_MEASUREITEM | WM_MENUCHAR) {
            let handled = HANDLER.with(|h| {
                let h = h.borrow();
                let (cm3, cm2) = h.as_ref()?;
                let mut r = LRESULT(0);
                if let Some(cm3) = cm3 {
                    unsafe { cm3.HandleMenuMsg2(msg, wp, lp, Some(&mut r)) }.ok()?;
                } else {
                    unsafe { cm2.as_ref()?.HandleMenuMsg(msg, wp, lp) }.ok()?;
                }
                Some(r)
            });
            if let Some(r) = handled {
                return r;
            }
        }
        unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
    })
    .unwrap_or(LRESULT(0))
}

/// Entry point when this program was started as the menu helper (`args` without the program name).
/// Returns the process exit code.
pub fn run_helper(args: &[OsString]) -> i32 {
    if args.first().is_some_and(|a| a == LIST_FLAG) {
        let paths: Vec<PathBuf> = args[1..].iter().map(PathBuf::from).collect();
        return match menu_items(&paths) {
            Ok(items) => {
                println!("{}", items.join("\n"));
                0
            }
            Err(e) => {
                eprintln!("{e}");
                1
            }
        };
    }
    let properties = args.first().is_some_and(|a| a == PROPERTIES_FLAG);
    let mut args = args.to_vec();
    if properties {
        args[0] = MENU_FLAG.into();
    }
    let Some((x, y, paths)) = parse_helper_args(&args) else { return 2 };
    match crash::guard(|| show(x, y, &paths, properties)) {
        Some(Ok(())) => 0,
        Some(Err(e)) => {
            crash::log(&format!("shell menu failed: {e}"));
            1
        }
        None => 1,
    }
}

fn show(x: i32, y: i32, paths: &[PathBuf], properties: bool) -> Result<()> {
    unsafe {
        // Property sheets and many handlers need an STA thread; without it Properties fails with E_FAIL.
        windows::Win32::System::Ole::OleInitialize(None)?;
        let hinstance = windows::Win32::System::LibraryLoader::GetModuleHandleW(None)?.into();
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(host_proc),
            hInstance: hinstance,
            lpszClassName: w!("KestrelMenuHost"),
            ..Default::default()
        };
        RegisterClassExW(&wc);
        // Invisible owner for the menu and for dialogs the chosen command opens.
        let host = CreateWindowExW(
            WS_EX_TOOLWINDOW,
            w!("KestrelMenuHost"),
            w!("Kestrel"),
            WS_POPUP,
            x,
            y,
            0,
            0,
            None,
            None,
            Some(hinstance),
            None,
        )?;
        let menu = build(paths, host)?;
        HANDLER.with(|h| *h.borrow_mut() = Some((menu.cm.cast().ok(), menu.cm.cast().ok())));
        let _ = SetForegroundWindow(host);
        let cmd = if properties {
            verb_id(&menu, "properties")
        } else {
            let cmd = TrackPopupMenuEx(menu.menu, (TPM_RETURNCMD | TPM_RIGHTBUTTON).0, x, y, host, None).0;
            let _ = PostMessageW(Some(host), WM_NULL, WPARAM(0), LPARAM(0)); // lets the menu close cleanly
            (cmd >= FIRST_ID as i32).then_some(cmd as u32)
        };
        if let Some(cmd) = cmd {
            let verb = (cmd - FIRST_ID) as usize;
            let info = CMINVOKECOMMANDINFOEX {
                cbSize: size_of::<CMINVOKECOMMANDINFOEX>() as u32,
                fMask: CMIC_MASK_UNICODE | CMIC_MASK_PTINVOKE,
                hwnd: host,
                lpVerb: PCSTR(verb as *const u8),
                lpVerbW: PCWSTR(verb as *const u16),
                nShow: SW_SHOWNORMAL.0,
                ptInvoke: POINT { x, y },
                ..Default::default()
            };
            menu.cm.InvokeCommand(&info as *const _ as *const CMINVOKECOMMANDINFO)?;
        }
        // Properties and similar commands open windows in this process: stay until they close.
        linger(host);
        HANDLER.with(|h| *h.borrow_mut() = None);
        drop(menu);
        let _ = DestroyWindow(host);
    }
    Ok(())
}

/// The id of the top-level item with this canonical verb, such as "properties".
fn verb_id(menu: &Menu, verb: &str) -> Option<u32> {
    let count = unsafe { GetMenuItemCount(Some(menu.menu)) }.max(0);
    (0..count).find_map(|i| {
        let id = unsafe { GetMenuItemID(menu.menu, i) };
        if !(FIRST_ID..=LAST_ID).contains(&id) {
            return None;
        }
        let mut buf = [0u16; 64];
        let name = windows::core::PSTR(buf.as_mut_ptr().cast());
        unsafe {
            menu.cm.GetCommandString((id - FIRST_ID) as usize, GCS_VERBW, None, name, buf.len() as u32)
        }
        .ok()?;
        let len = buf.iter().position(|&c| c == 0)?;
        String::from_utf16_lossy(&buf[..len]).eq_ignore_ascii_case(verb).then_some(id)
    })
}

/// Pumps messages until no visible window of this process is left (or an hour passes).
fn linger(host: HWND) {
    let start = Instant::now();
    let (mut quiet_checks, mut seen) = (0, false);
    // Properties opens its sheet on another thread, often more than a second later.
    while start.elapsed() < MAX_LINGER && (quiet_checks < 2 || !seen && start.elapsed() < FIRST_WINDOW_GRACE)
    {
        let until = Instant::now() + Duration::from_millis(500);
        let mut msg = MSG::default();
        while Instant::now() < until {
            unsafe {
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        let visible = has_visible_windows(host);
        seen |= visible;
        quiet_checks = if visible { 0 } else { quiet_checks + 1 };
    }
}

fn has_visible_windows(except: HWND) -> bool {
    struct Search {
        pid: u32,
        except: HWND,
        found: bool,
    }
    extern "system" fn each(hwnd: HWND, lp: LPARAM) -> BOOL {
        let s = unsafe { &mut *(lp.0 as *mut Search) };
        let mut pid = 0;
        unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
        if pid == s.pid && hwnd != s.except && unsafe { IsWindowVisible(hwnd) }.as_bool() {
            s.found = true;
            return false.into();
        }
        true.into()
    }
    let mut s = Search { pid: unsafe { GetCurrentProcessId() }, except, found: false };
    unsafe {
        let _ = EnumWindows(Some(each), LPARAM(&mut s as *mut _ as isize));
    }
    s.found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn helper_arguments_round_trip() {
        let paths = vec![PathBuf::from(r"C:\a b\x.txt"), PathBuf::from(r"C:\a b\ünï 😀")];
        let args = helper_args(-12, 340, &paths);
        assert_eq!(args[0], MENU_FLAG);
        assert_eq!(parse_helper_args(&args), Some((-12, 340, paths)));
    }

    #[test]
    fn malformed_helper_arguments_are_rejected() {
        let s = |v: &[&str]| v.iter().map(OsString::from).collect::<Vec<_>>();
        assert_eq!(parse_helper_args(&s(&[MENU_FLAG, "1", "2"])), None, "no paths");
        assert_eq!(parse_helper_args(&s(&[MENU_FLAG, "x", "2", r"C:\a"])), None);
        assert_eq!(parse_helper_args(&s(&["--other", "1", "2", r"C:\a"])), None);
        assert_eq!(parse_helper_args(&s(&[])), None);
    }

    #[test]
    fn menu_for_a_file_has_items() {
        let d = std::env::temp_dir().join(format!("fep-menu-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("x.txt"), "").unwrap();
        let _ole = crate::shell::Com::init();
        let items = menu_items(&[d.join("x.txt")]).unwrap();
        assert!(items.len() >= 3, "{items:?}");
        let menu = build(&[d.join("x.txt")], HWND::default()).unwrap();
        assert!(verb_id(&menu, "properties").is_some(), "Alt+Enter finds Properties");
        assert_eq!(verb_id(&menu, "no-such-verb"), None);
        drop(menu);
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn menu_for_same_names_in_different_folders_keeps_each_item() {
        let d = std::env::temp_dir().join(format!("fep-menu-mixed-{}", std::process::id()));
        let paths = vec![d.join("a").join("same.txt"), d.join("b").join("same.txt")];
        for p in &paths {
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, "").unwrap();
        }
        let _ole = crate::shell::Com::init();
        let menu = build(&paths, HWND::default()).unwrap();
        assert!(verb_id(&menu, "properties").is_some());
        // The menu hands its handlers the desktop's data object for the same absolute IDs.
        let data: windows::Win32::System::Com::IDataObject = unsafe {
            let ids: Vec<*const ITEMIDLIST> = menu._pidls.0.iter().map(|&p| p as *const ITEMIDLIST).collect();
            SHGetDesktopFolder().unwrap().GetUIObjectOf(HWND::default(), &ids, None).unwrap()
        };
        let got = crate::dnd::paths_of(&data);
        drop(menu);
        assert_eq!(got.len(), 2);
        assert!(got[0].ends_with(r"a\same.txt") && got[1].ends_with(r"b\same.txt"), "{got:?}");
        std::fs::remove_dir_all(d).unwrap();
    }
}
