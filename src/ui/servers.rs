//! SFTP servers: the saved profiles, added, changed, removed and opened. Passwords go to
//! Windows Credential Manager; the profile file never holds one.
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{DeleteObject, HDC, HFONT, HGDIOBJ};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{HSTRING, w};

use super::{child, dark, scale, set_font, window_text};
use crate::sftp::Profile;

const LIST: usize = 10;
/// Name, host, port, user, key file, start folder, password; labels are `FIELD + 100`.
const FIELD: usize = 11;
const FIELDS: [&str; 7] = [
    "&Name",
    "&Host",
    "&Port",
    "&User",
    "&Key file (empty: ssh's default keys)",
    "&Start folder (empty: the login folder)",
    "Pass&word (empty: keep the saved one)",
];
const PASSWORD: usize = FIELD + 6;
const NEW: usize = 30;
const SAVE: usize = 31;
const DELETE: usize = 32;
const OPEN: usize = 33;
const STATUS: usize = 34;

struct State {
    owner: HWND,
    font: HFONT,
    /// The profile being edited, by its saved name; none for a new one.
    editing: Option<String>,
}

/// Opens the SFTP servers window, or brings it forward.
pub(super) fn open(owner: HWND) {
    if let Ok(hwnd) = unsafe { FindWindowW(w!("KestrelServers"), None) } {
        unsafe {
            let _ = SetForegroundWindow(hwnd);
        }
        return;
    }
    if let Err(e) = unsafe { create(owner) } {
        super::set_status(&format!("Couldn't open SFTP servers: {e}"));
    }
}

unsafe fn create(owner: HWND) -> windows::core::Result<()> {
    unsafe {
        let instance = GetModuleHandleW(None)?.into();
        let class = w!("KestrelServers");
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(proc),
            hInstance: instance,
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            lpszClassName: class,
            ..Default::default()
        };
        RegisterClassExW(&wc);
        let mut r = RECT::default();
        GetWindowRect(owner, &mut r)?;
        let hwnd = CreateWindowExW(
            WS_EX_CONTROLPARENT,
            class,
            w!("SFTP servers - Kestrel"),
            WS_OVERLAPPEDWINDOW,
            r.left + scale(owner, 60),
            r.top + scale(owner, 60),
            scale(owner, 720),
            scale(owner, 470),
            Some(owner),
            None,
            Some(instance),
            None,
        )?;
        let made = (|| -> windows::core::Result<()> {
            let list_style =
                WS_TABSTOP | WS_VSCROLL | WINDOW_STYLE((LBS_NOTIFY | LBS_NOINTEGRALHEIGHT) as u32);
            child(hwnd, w!("LISTBOX"), w!(""), list_style, WS_EX_CLIENTEDGE, LIST)?;
            for (i, label) in FIELDS.iter().enumerate() {
                child(
                    hwnd,
                    w!("STATIC"),
                    &HSTRING::from(*label),
                    WINDOW_STYLE(0),
                    WINDOW_EX_STYLE(0),
                    FIELD + 100 + i,
                )?;
                let mut style = WS_TABSTOP | WINDOW_STYLE(ES_AUTOHSCROLL as u32);
                if FIELD + i == PASSWORD {
                    style |= WINDOW_STYLE(ES_PASSWORD as u32);
                }
                child(hwnd, w!("EDIT"), w!(""), style, WS_EX_CLIENTEDGE, FIELD + i)?;
            }
            child(hwnd, w!("STATIC"), w!(""), WINDOW_STYLE(0), WINDOW_EX_STYLE(0), STATUS)?;
            for (id, text, default) in [
                (NEW, "&New", false),
                (SAVE, "S&ave", true),
                (DELETE, "&Delete", false),
                (OPEN, "&Open", false),
                (IDCANCEL.0 as usize, "Close", false),
            ] {
                let style = if default { BS_DEFPUSHBUTTON } else { BS_PUSHBUTTON };
                child(
                    hwnd,
                    w!("BUTTON"),
                    &HSTRING::from(text),
                    WS_TABSTOP | WINDOW_STYLE(style as u32),
                    WINDOW_EX_STYLE(0),
                    id,
                )?;
            }
            Ok(())
        })();
        if let Err(e) = made {
            let _ = DestroyWindow(hwnd);
            return Err(e);
        }
        let font = super::message_font(hwnd);
        SetWindowLongPtrW(
            hwnd,
            GWLP_USERDATA,
            Box::into_raw(Box::new(State { owner, font, editing: None })) as isize,
        );
        let mut c = GetWindow(hwnd, GW_CHILD).unwrap_or_default();
        while !c.is_invalid() {
            set_font(&[c], font);
            c = GetWindow(c, GW_HWNDNEXT).unwrap_or_default();
        }
        super::dialogs::track(hwnd);
        layout(hwnd);
        fill_list(hwnd, None);
        if crate::sftp::profiles().is_empty() {
            new_profile(hwnd);
        }
        dark::apply_dialog(hwnd);
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetFocus(
            GetDlgItem(Some(hwnd), if crate::sftp::profiles().is_empty() { FIELD } else { LIST } as i32).ok(),
        );
        Ok(())
    }
}

fn item(hwnd: HWND, id: usize) -> HWND {
    unsafe { GetDlgItem(Some(hwnd), id as i32) }.unwrap_or_default()
}

fn state(hwnd: HWND) -> Option<&'static mut State> {
    unsafe { (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut State).as_mut() }
}

fn set_text(hwnd: HWND, id: usize, text: &str) {
    unsafe {
        let _ = SetWindowTextW(item(hwnd, id), &HSTRING::from(text));
    }
}

fn say(hwnd: HWND, text: &str) {
    set_text(hwnd, STATUS, text);
}

/// Lists the saved profiles and selects `select` (by name) if given.
fn fill_list(hwnd: HWND, select: Option<&str>) {
    let list = item(hwnd, LIST);
    unsafe {
        SendMessageW(list, LB_RESETCONTENT, None, None);
        for (i, p) in crate::sftp::profiles().iter().enumerate() {
            let name = HSTRING::from(p.name.as_str());
            SendMessageW(list, LB_ADDSTRING, None, Some(LPARAM(name.as_ptr() as isize)));
            if select.is_some_and(|s| s.eq_ignore_ascii_case(&p.name)) {
                SendMessageW(list, LB_SETCURSEL, Some(WPARAM(i)), None);
            }
        }
    }
}

fn selected(hwnd: HWND) -> Option<Profile> {
    let i = unsafe { SendMessageW(item(hwnd, LIST), LB_GETCURSEL, None, None) }.0;
    usize::try_from(i).ok().and_then(|i| crate::sftp::profiles().into_iter().nth(i))
}

fn show(hwnd: HWND, p: &Profile) {
    let values = [
        p.name.clone(),
        p.host.clone(),
        p.port.to_string(),
        p.user.clone(),
        p.key.as_ref().map(|k| k.display().to_string()).unwrap_or_default(),
        p.start.clone(),
        String::new(),
    ];
    for (i, v) in values.iter().enumerate() {
        set_text(hwnd, FIELD + i, v);
    }
    if let Some(s) = state(hwnd) {
        s.editing = (!p.name.is_empty()).then(|| p.name.clone());
    }
    let saved = !p.name.is_empty() && crate::sftp::saved_password(&p.name).is_some();
    say(hwnd, if saved { "A password is saved for this server." } else { "" });
}

fn new_profile(hwnd: HWND) {
    unsafe { SendMessageW(item(hwnd, LIST), LB_SETCURSEL, Some(WPARAM(usize::MAX)), None) };
    show(hwnd, &Profile { port: 22, ..Default::default() });
    say(hwnd, "Fill in the server and press Save.");
    let _ = unsafe { SetFocus(Some(item(hwnd, FIELD))) };
}

/// The profile in the fields, or why it can't be saved.
fn read(hwnd: HWND) -> Result<Profile, String> {
    let text = |i: usize| window_text(item(hwnd, FIELD + i)).trim().to_string();
    let name = text(0);
    if !Profile::valid_name(&name) {
        return Err("Give the server a name without \\ / : [ or ].".into());
    }
    let host = text(1);
    if host.is_empty() || host.contains(char::is_whitespace) {
        return Err("Enter the server's host name or address.".into());
    }
    let port =
        text(2).parse::<u16>().ok().filter(|&p| p > 0).ok_or("The port is a number from 1 to 65535.")?;
    let key =
        Some(text(4).trim_matches('"').to_string()).filter(|k| !k.is_empty()).map(std::path::PathBuf::from);
    if key.as_ref().is_some_and(|k| !k.is_file()) {
        return Err("There's no key file at that path.".into());
    }
    let start = text(5);
    if !start.is_empty() && !start.starts_with('/') {
        return Err("The start folder is a server path starting with /.".into());
    }
    Ok(Profile { name, host, port, user: text(3), key, start })
}

fn save(hwnd: HWND) {
    let p = match read(hwnd) {
        Ok(p) => p,
        Err(e) => return say(hwnd, &e),
    };
    let editing = state(hwnd).and_then(|s| s.editing.clone());
    let mut all = crate::sftp::profiles();
    let clash = all.iter().any(|o| {
        o.name.eq_ignore_ascii_case(&p.name)
            && editing.as_deref().is_none_or(|e| !e.eq_ignore_ascii_case(&o.name))
    });
    if clash {
        return say(hwnd, "Another server already has that name.");
    }
    match editing.as_deref().and_then(|e| all.iter().position(|o| o.name.eq_ignore_ascii_case(e))) {
        Some(i) => all[i] = p.clone(),
        None => all.push(p.clone()),
    }
    if let Err(e) = crate::sftp::save_profiles(&all) {
        return say(hwnd, &format!("Couldn't save: {e}"));
    }
    // A renamed server keeps its saved password.
    if let Some(old) = editing.as_deref().filter(|e| !e.eq_ignore_ascii_case(&p.name)) {
        if let Some(saved) = crate::sftp::saved_password(old) {
            let _ = crate::sftp::save_password(&p.name, &p.user, &saved);
        }
        crate::sftp::forget_password(old);
    }
    let password = window_text(item(hwnd, PASSWORD));
    if !password.is_empty()
        && let Err(e) = crate::sftp::save_password(&p.name, &p.user, &password)
    {
        return say(hwnd, &format!("Saved, but the password couldn't be stored: {}", e.message()));
    }
    set_text(hwnd, PASSWORD, "");
    fill_list(hwnd, Some(&p.name));
    show(hwnd, &p);
    say(hwnd, "Saved. Open it here or from the sidebar.");
    super::tree::reload();
}

fn delete(hwnd: HWND) {
    let Some(p) = selected(hwnd) else { return say(hwnd, "Select a server to delete.") };
    let text = HSTRING::from(format!("Delete the saved server {}? Files on it aren't touched.", p.name));
    if unsafe { MessageBoxW(Some(hwnd), &text, w!("Kestrel"), MB_YESNO | MB_ICONQUESTION) } != IDYES {
        return;
    }
    let all: Vec<Profile> =
        crate::sftp::profiles().into_iter().filter(|o| !o.name.eq_ignore_ascii_case(&p.name)).collect();
    if let Err(e) = crate::sftp::save_profiles(&all) {
        return say(hwnd, &format!("Couldn't save: {e}"));
    }
    crate::sftp::forget_password(&p.name);
    fill_list(hwnd, None);
    new_profile(hwnd);
    say(hwnd, &format!("Deleted {}.", p.name));
    super::tree::reload();
}

fn open_selected(hwnd: HWND) {
    let Some(p) = selected(hwnd) else { return say(hwnd, "Save the server first, then open it.") };
    let Some(owner) = state(hwnd).map(|s| s.owner) else { return };
    unsafe {
        let _ = SetForegroundWindow(owner);
    }
    super::go(p.home());
}

fn layout(hwnd: HWND) {
    let mut r = RECT::default();
    unsafe {
        let _ = GetClientRect(hwnd, &mut r);
        let s = |n| scale(hwnd, n);
        let (w, h) = (r.right, r.bottom);
        let list_w = s(190);
        let _ = MoveWindow(item(hwnd, LIST), s(12), s(12), list_w, (h - s(70)).max(0), true);
        let x = s(12) + list_w + s(16);
        let label_w = s(250);
        for i in 0..FIELDS.len() {
            let y = s(12 + i as i32 * 40);
            let _ = MoveWindow(item(hwnd, FIELD + 100 + i), x, y + s(4), label_w, s(24), true);
            let _ = MoveWindow(
                item(hwnd, FIELD + i),
                x + label_w,
                y,
                (w - x - label_w - s(12)).max(s(80)),
                s(28),
                true,
            );
        }
        let _ = MoveWindow(
            item(hwnd, STATUS),
            x,
            s(12 + FIELDS.len() as i32 * 40),
            (w - x - s(12)).max(0),
            s(40),
            true,
        );
        for (k, id) in [NEW, SAVE, DELETE, OPEN, IDCANCEL.0 as usize].into_iter().enumerate() {
            let _ = MoveWindow(item(hwnd, id), s(12) + k as i32 * s(96), h - s(44), s(88), s(30), true);
        }
    }
}

extern "system" fn proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    crate::crash::guard(|| unsafe {
        match msg {
            WM_COMMAND => match (wp.0 & 0xffff, (wp.0 >> 16) as u32) {
                (LIST, LBN_SELCHANGE) => {
                    if let Some(p) = selected(hwnd) {
                        show(hwnd, &p);
                    }
                }
                (LIST, LBN_DBLCLK) | (OPEN, _) => open_selected(hwnd),
                (NEW, _) => new_profile(hwnd),
                (SAVE, _) => save(hwnd),
                (id, _) if id == IDOK.0 as usize => save(hwnd),
                (DELETE, _) => delete(hwnd),
                (id, _) if id == IDCANCEL.0 as usize => {
                    let _ = DestroyWindow(hwnd);
                    return LRESULT(0);
                }
                _ => {}
            },
            WM_SIZE => layout(hwnd),
            WM_GETMINMAXINFO => {
                let info = &mut *(lp.0 as *mut MINMAXINFO);
                info.ptMinTrackSize.x = scale(hwnd, 640);
                info.ptMinTrackSize.y = scale(hwnd, 420);
                return LRESULT(0);
            }
            WM_CTLCOLORSTATIC if is_label(HWND(lp.0 as _)) => {
                if let Some(r) = dark::static_colors(HDC(wp.0 as _)) {
                    return r;
                }
            }
            WM_CTLCOLOREDIT | WM_CTLCOLORSTATIC | WM_CTLCOLORLISTBOX => {
                if let Some(r) = dark::edit_colors(HDC(wp.0 as _)) {
                    return r;
                }
            }
            WM_ERASEBKGND if dark::erase(hwnd, HDC(wp.0 as _)) => return LRESULT(1),
            WM_NCDESTROY => {
                super::dialogs::untrack(hwnd);
                let ptr = SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) as *mut State;
                if !ptr.is_null() {
                    let state = Box::from_raw(ptr);
                    let _ = DeleteObject(HGDIOBJ(state.font.0));
                }
            }
            _ => {}
        }
        DefWindowProcW(hwnd, msg, wp, lp)
    })
    .unwrap_or(LRESULT(0))
}

fn is_label(hwnd: HWND) -> bool {
    let mut class = [0u16; 16];
    let n = unsafe { GetClassNameW(hwnd, &mut class) } as usize;
    String::from_utf16_lossy(&class[..n]).eq_ignore_ascii_case("Static")
}
