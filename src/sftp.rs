//! SFTP servers through Windows' own OpenSSH client (sftp.exe). A remote folder is a path
//! `sftp:PROFILE\dir\sub`; `sftp:PROFILE` alone is the server's root. Profiles live in
//! sftp.txt beside settings.txt; passwords live in Windows Credential Manager, never on disk.

use std::path::{Path, PathBuf};

use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_DIRECTORY;

use crate::listing::Snapshot;

mod console;

pub const PREFIX: &str = "sftp:";

/// Whether `path` is on an SFTP server.
pub fn is_remote(path: &Path) -> bool {
    path.to_str().is_some_and(|s| s.len() >= PREFIX.len() && s[..PREFIX.len()].eq_ignore_ascii_case(PREFIX))
}

/// `sftp:PROFILE\a\b` as (`PROFILE`, `/a/b`).
pub fn split(path: &Path) -> Option<(String, String)> {
    if !is_remote(path) {
        return None;
    }
    let rest = &path.to_str()?[PREFIX.len()..];
    let (profile, dir) = rest.split_once('\\').unwrap_or((rest, ""));
    let dir: Vec<&str> = dir.split('\\').filter(|p| !p.is_empty()).collect();
    (!profile.is_empty()).then(|| (profile.to_string(), format!("/{}", dir.join("/"))))
}

/// The local form of `remote` (`/a/b`) on `profile`.
pub fn path(profile: &str, remote: &str) -> PathBuf {
    let parts: Vec<&str> = remote.split('/').filter(|p| !p.is_empty()).collect();
    let mut s = format!("{PREFIX}{profile}");
    for p in parts {
        s.push('\\');
        s.push_str(p);
    }
    PathBuf::from(s)
}

/// The folder above a remote folder; none above the server's root.
pub fn parent(path: &Path) -> Option<PathBuf> {
    let (profile, remote) = split(path)?;
    (remote != "/").then(|| path_of_parent(&profile, &remote))
}

fn path_of_parent(profile: &str, remote: &str) -> PathBuf {
    let up = remote.rsplit_once('/').map_or("", |(p, _)| p);
    self::path(profile, up)
}

/// A saved server.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Profile {
    pub name: String,
    pub host: String,
    pub port: u16,
    pub user: String,
    /// Private key file; none uses ssh's defaults and agent.
    pub key: Option<PathBuf>,
    /// Folder to open first; empty opens the login folder.
    pub start: String,
}

impl Profile {
    /// Names become part of paths and Credential Manager targets.
    pub fn valid_name(name: &str) -> bool {
        !name.trim().is_empty() && !name.contains(['\\', '/', ':', '[', ']', '\r', '\n'])
    }

    pub fn parse_all(text: &str) -> Vec<Profile> {
        let mut out: Vec<Profile> = Vec::new();
        for line in text.lines().map(|l| l.trim_end_matches('\r')) {
            if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
                if Profile::valid_name(name) {
                    out.push(Profile { name: name.to_string(), port: 22, ..Default::default() });
                }
                continue;
            }
            let (Some(p), Some((key, value))) = (out.last_mut(), line.split_once('=')) else { continue };
            match key {
                "host" => p.host = value.to_string(),
                "port" => p.port = value.parse().unwrap_or(22),
                "user" => p.user = value.to_string(),
                "key" => p.key = (!value.is_empty()).then(|| PathBuf::from(value)),
                "start" => p.start = value.to_string(),
                _ => {}
            }
        }
        out.retain(|p| !p.host.is_empty());
        out
    }

    pub fn to_text(profiles: &[Profile]) -> String {
        let mut out = String::new();
        for p in profiles {
            out += &format!("[{}]\nhost={}\nport={}\nuser={}\n", p.name, p.host, p.port, p.user);
            if let Some(key) = &p.key {
                out += &format!("key={}\n", key.display());
            }
            if !p.start.is_empty() {
                out += &format!("start={}\n", p.start);
            }
        }
        out
    }

    /// The folder this profile opens in.
    pub fn home(&self) -> PathBuf {
        path(&self.name, if self.start.is_empty() { "/" } else { &self.start })
    }
}

fn profiles_file() -> PathBuf {
    crate::crash::data_dir().join("sftp.txt")
}

pub fn profiles() -> Vec<Profile> {
    std::fs::read_to_string(profiles_file()).map(|t| Profile::parse_all(&t)).unwrap_or_default()
}

pub fn profile(name: &str) -> Option<Profile> {
    profiles().into_iter().find(|p| p.name.eq_ignore_ascii_case(name))
}

pub fn save_profiles(profiles: &[Profile]) -> std::io::Result<()> {
    crate::settings::replace_file(&profiles_file(), Profile::to_text(profiles).as_bytes())
}

/// Credential Manager target for a profile's password.
fn target(profile: &str) -> String {
    format!("Kestrel/sftp/{profile}")
}

pub fn saved_password(profile: &str) -> Option<String> {
    use windows::Win32::Security::Credentials::{CRED_TYPE_GENERIC, CREDENTIALW, CredFree, CredReadW};
    let mut cred: *mut CREDENTIALW = std::ptr::null_mut();
    unsafe {
        CredReadW(&windows::core::HSTRING::from(target(profile)), CRED_TYPE_GENERIC, None, &mut cred).ok()?;
        let c = &*cred;
        let bytes = std::slice::from_raw_parts(c.CredentialBlob, c.CredentialBlobSize as usize);
        let units: Vec<u16> = bytes.as_chunks::<2>().0.iter().map(|b| u16::from_le_bytes(*b)).collect();
        CredFree(cred as *const _);
        Some(String::from_utf16_lossy(&units))
    }
}

pub fn save_password(profile: &str, user: &str, password: &str) -> windows::core::Result<()> {
    use windows::Win32::Security::Credentials::{
        CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC, CREDENTIALW, CredWriteW,
    };
    let target = windows::core::HSTRING::from(target(profile));
    let user = windows::core::HSTRING::from(user);
    let mut blob: Vec<u8> = password.encode_utf16().flat_map(u16::to_le_bytes).collect();
    let cred = CREDENTIALW {
        Type: CRED_TYPE_GENERIC,
        TargetName: windows::core::PWSTR(target.as_ptr() as *mut _),
        UserName: windows::core::PWSTR(user.as_ptr() as *mut _),
        CredentialBlobSize: blob.len() as u32,
        CredentialBlob: blob.as_mut_ptr(),
        Persist: CRED_PERSIST_LOCAL_MACHINE,
        ..Default::default()
    };
    unsafe { CredWriteW(&cred, 0) }
}

pub fn forget_password(profile: &str) {
    use windows::Win32::Security::Credentials::{CRED_TYPE_GENERIC, CredDeleteW};
    let _ = unsafe { CredDeleteW(&windows::core::HSTRING::from(target(profile)), CRED_TYPE_GENERIC, None) };
}

/// Set for ssh's askpass helper (kestrel.exe itself): the profile, and a file that counts the
/// prompts of this connection so a saved password is tried only once.
pub const ASKPASS_ENV: &str = "KESTREL_ASKPASS";

/// kestrel.exe started by ssh as SSH_ASKPASS: answers one prompt on stdout. Returns the exit code.
pub fn askpass(prompt: &str) -> i32 {
    use windows::Win32::UI::WindowsAndMessaging::{IDYES, MB_ICONWARNING, MB_TOPMOST, MB_YESNO, MessageBoxW};
    let Some(value) = std::env::var_os(ASKPASS_ENV) else { return 1 };
    let value = value.to_string_lossy().into_owned();
    let (profile, counter) = value.split_once('|').unwrap_or((&value, ""));
    // Host key checks ask a yes/no question.
    if prompt.contains("(yes/no") {
        let text = windows::core::HSTRING::from(prompt.trim());
        let title = windows::core::HSTRING::from(format!("Kestrel: {profile}"));
        let yes =
            unsafe { MessageBoxW(None, &text, &title, MB_YESNO | MB_ICONWARNING | MB_TOPMOST) } == IDYES;
        println!("{}", if yes { "yes" } else { "no" });
        return 0;
    }
    let tries = std::fs::read_to_string(counter).ok().and_then(|t| t.trim().parse::<u32>().ok()).unwrap_or(0);
    if !counter.is_empty() {
        let _ = std::fs::write(counter, (tries + 1).to_string());
    }
    let user = self::profile(profile).map(|p| p.user).unwrap_or_default();
    let answer = match saved_password(profile) {
        Some(saved) if tries == 0 => Some(saved),
        _ => ask_password(profile, &user, prompt),
    };
    match answer {
        Some(password) => {
            println!("{password}");
            0
        }
        None => 1,
    }
}

/// Windows' credential prompt for `profile`, with a box to remember the password.
fn ask_password(profile: &str, user: &str, prompt: &str) -> Option<String> {
    use windows::Win32::Foundation::ERROR_SUCCESS;
    use windows::Win32::Security::Credentials::{
        CREDUI_FLAGS_ALWAYS_SHOW_UI, CREDUI_FLAGS_DO_NOT_PERSIST, CREDUI_FLAGS_GENERIC_CREDENTIALS,
        CREDUI_FLAGS_KEEP_USERNAME, CREDUI_FLAGS_SHOW_SAVE_CHECK_BOX, CREDUI_INFOW,
        CredUIPromptForCredentialsW,
    };
    let message = windows::core::HSTRING::from(prompt.trim());
    let caption = windows::core::HSTRING::from(format!("Kestrel: {profile}"));
    let info = CREDUI_INFOW {
        cbSize: size_of::<CREDUI_INFOW>() as u32,
        pszMessageText: windows::core::PCWSTR(message.as_ptr()),
        pszCaptionText: windows::core::PCWSTR(caption.as_ptr()),
        ..Default::default()
    };
    let mut name = [0u16; 514];
    for (d, s) in name.iter_mut().zip(user.encode_utf16()) {
        *d = s;
    }
    let mut password = [0u16; 514];
    let mut save = windows::core::BOOL(0);
    let flags = CREDUI_FLAGS_GENERIC_CREDENTIALS
        | CREDUI_FLAGS_ALWAYS_SHOW_UI
        | CREDUI_FLAGS_DO_NOT_PERSIST
        | CREDUI_FLAGS_KEEP_USERNAME
        | CREDUI_FLAGS_SHOW_SAVE_CHECK_BOX;
    let target = windows::core::HSTRING::from(target(profile));
    let r = unsafe {
        CredUIPromptForCredentialsW(
            Some(&info),
            &target,
            None,
            0,
            &mut name,
            &mut password,
            Some(&mut save),
            flags,
        )
    };
    if r != ERROR_SUCCESS {
        return None;
    }
    let len = password.iter().position(|&c| c == 0).unwrap_or(0);
    let answer = String::from_utf16_lossy(&password[..len]);
    password.fill(0);
    if save.as_bool() {
        let _ = save_password(profile, user, &answer);
    }
    Some(answer)
}

/// One `ls -ln` line from sftp.exe:
/// `drwxr-xr-x    2 1000     1000         4096 Dec  3 10:00 name with spaces`.
/// Returns (name, is folder, is link, size, modified FILETIME).
fn parse_ls_line(line: &str, now: (i32, u32, u32)) -> Option<(String, bool, bool, u64, u64)> {
    let mut rest = line.trim_start();
    let mut fields = Vec::with_capacity(8);
    for _ in 0..8 {
        let end = rest.find(' ')?;
        fields.push(&rest[..end]);
        rest = rest[end..].trim_start_matches(' ');
    }
    let name = rest;
    let mode = fields[0];
    if name.is_empty() || name == "." || name == ".." || mode.len() < 10 {
        return None;
    }
    let size = fields[4].parse().ok()?;
    let modified = parse_date(fields[5], fields[6], fields[7], now).unwrap_or(0);
    Some((name.to_string(), mode.starts_with('d'), mode.starts_with('l'), size, modified))
}

/// `Dec`, `3`, `10:00` (this year, or last if that would be in the future) or `2024`,
/// as client local time, to a UTC FILETIME.
fn parse_date(
    month: &str,
    day: &str,
    time_or_year: &str,
    (year_now, month_now, day_now): (i32, u32, u32),
) -> Option<u64> {
    const MONTHS: [&str; 12] =
        ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let month = MONTHS.iter().position(|m| *m == month)? as u32 + 1;
    let day: u32 = day.parse().ok()?;
    let (year, hour, minute) = match time_or_year.split_once(':') {
        Some((h, m)) => {
            let later = (month, day) > (month_now, day_now);
            (if later { year_now - 1 } else { year_now }, h.parse().ok()?, m.parse().ok()?)
        }
        None => (time_or_year.parse().ok()?, 0, 0),
    };
    local_filetime(year, month, day, hour, minute)
}

fn local_filetime(year: i32, month: u32, day: u32, hour: u32, minute: u32) -> Option<u64> {
    use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
    use windows::Win32::System::Time::{SystemTimeToFileTime, TzSpecificLocalTimeToSystemTime};
    let local = SYSTEMTIME {
        wYear: u16::try_from(year).ok()?,
        wMonth: month as u16,
        wDay: day as u16,
        wHour: hour as u16,
        wMinute: minute as u16,
        ..Default::default()
    };
    let mut utc = SYSTEMTIME::default();
    let mut ft = FILETIME::default();
    unsafe {
        TzSpecificLocalTimeToSystemTime(None, &local, &mut utc).ok()?;
        SystemTimeToFileTime(&utc, &mut ft).ok()?;
    }
    Some((ft.dwHighDateTime as u64) << 32 | ft.dwLowDateTime as u64)
}

/// Today's (year, month, day) in local time, for dates `ls` prints without a year.
fn today() -> (i32, u32, u32) {
    let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    (t.wYear as i32, t.wMonth as u32, t.wDay as u32)
}

/// `ls -la "/remote/dir"` output as a snapshot of `dir`. sftp prints each name with the folder
/// in front (`/remote/dir/name`), which is taken off.
fn snapshot_of(dir: &Path, remote: &str, ls: &str) -> Snapshot {
    let mut snap = Snapshot::new(dir.to_path_buf());
    let now = today();
    let prefix = format!("{}/", remote.trim_end_matches('/'));
    for (name, is_dir, _, size, modified) in ls.lines().filter_map(|l| parse_ls_line(l, now)) {
        let name = name.strip_prefix(&prefix).unwrap_or(&name).to_string();
        if name.is_empty() || name == "." || name == ".." || name.contains('/') {
            continue;
        }
        let folder = is_dir;
        let mut attrs = if folder { FILE_ATTRIBUTE_DIRECTORY.0 } else { 0 };
        if name.starts_with('.') {
            attrs |= windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_HIDDEN.0;
        }
        let wide: Vec<u16> = name.encode_utf16().collect();
        snap.add(&wide, attrs, if folder { 0 } else { size }, modified);
    }
    snap
}

/// `text` as one sftp argument. Inside double quotes sftp takes wildcards literally, so a name
/// like `a*b` means that file only. Other escapes don't survive: Windows' sftp.exe turns a
/// backslash into `/`.
fn quote(text: &str) -> String {
    format!("\"{}\"", text.replace('"', "\\\""))
}

/// A local path as sftp.exe takes it: forward slashes (it reads a backslash as an escape).
fn local_arg(path: &Path) -> String {
    path.display().to_string().replace('\\', "/")
}

/// One sftp.exe connection to a server, typed at through a pseudo-console.
pub struct Session {
    console: console::Console,
    commands: u64,
}

/// How long to wait for a login: a password or host key prompt waits on the user.
const LOGIN_WAIT: std::time::Duration = std::time::Duration::from_secs(180);
/// How long a listing or a small command may take.
const COMMAND_WAIT: std::time::Duration = std::time::Duration::from_secs(60);

impl Session {
    /// Logs in to `p`. `options` are extra `-o` settings (tests use their own known_hosts).
    pub fn connect(p: &Profile, options: &[String]) -> std::io::Result<Session> {
        let mut line = format!("sftp.exe -q -P {} -o ServerAliveInterval=30", p.port);
        if let Some(key) = &p.key {
            line += &format!(" -i \"{}\"", key.display());
        }
        for o in options {
            line += &format!(" -o \"{o}\"");
        }
        let target = if p.user.is_empty() { p.host.clone() } else { format!("{}@{}", p.user, p.host) };
        line += &format!(" \"{target}\"");
        // ssh asks kestrel.exe for passwords and host-key answers (see `askpass`).
        let exe = std::env::current_exe()?.display().to_string();
        let counter =
            std::env::temp_dir().join(format!("kestrel-askpass-{}-{}", std::process::id(), next_id()));
        let askpass = format!("{}|{}", p.name, counter.display());
        let env = [
            ("SSH_ASKPASS", exe.as_str()),
            ("SSH_ASKPASS_REQUIRE", "force"),
            (ASKPASS_ENV, askpass.as_str()),
        ];
        let console = console::Console::start(&line, &env)?;
        let (text, ready) = console.wait(0, LOGIN_WAIT, |t| t.contains("sftp>"));
        let _ = std::fs::remove_file(&counter);
        if !ready {
            let why = text.lines().map(str::trim).rfind(|l| !l.is_empty()).unwrap_or("no answer");
            return Err(std::io::Error::other(format!("Couldn't connect to {}: {why}", p.name)));
        }
        Ok(Session { console, commands: 0 })
    }

    pub fn alive(&self) -> bool {
        self.console.alive()
    }

    /// Runs one command and returns what it printed. `wait`: none waits as long as it takes
    /// (transfers).
    fn run(&mut self, command: &str, wait: Option<std::time::Duration>) -> std::io::Result<String> {
        self.commands += 1;
        let marker = format!("# kestrel-done-{}", self.commands);
        let from = self.console.len();
        self.console.type_text(&format!("{command}\r{marker}\r"))?;
        let (text, done) =
            self.console.wait(from, wait.unwrap_or(std::time::Duration::MAX), |t| t.contains(&marker));
        if !done {
            return Err(std::io::Error::other(if self.alive() {
                "The server stopped answering.".to_string()
            } else {
                "The connection closed.".to_string()
            }));
        }
        // The first line echoes the command; the marker's line ends it. The console can show the
        // prompt and command again while a long command runs: prompt lines aren't output.
        let end = text.find(&marker).unwrap_or(text.len());
        let body = text[..end].split_once('\n').map_or("", |(_, rest)| rest);
        let lines: Vec<&str> = body.lines().filter(|l| !l.trim_start().starts_with("sftp>")).collect();
        Ok(lines.join("\n").trim_end().to_string())
    }

    /// A command that prints nothing when it works, apart from progress notes: anything else is
    /// the error.
    fn quiet(&mut self, command: &str, wait: Option<std::time::Duration>) -> std::io::Result<()> {
        const NOTES: [&str; 5] = ["Entering ", "Retrieving ", "Uploading ", "Fetching ", "Downloading "];
        let out = self.run(command, wait)?;
        match out.lines().map(str::trim).rfind(|l| !l.is_empty() && !NOTES.iter().any(|n| l.starts_with(n))) {
            None => Ok(()),
            Some(err) => Err(std::io::Error::other(err.to_string())),
        }
    }

    /// The folder at `dir` (`sftp:PROFILE\...`).
    pub fn list(&mut self, dir: &Path) -> std::io::Result<Snapshot> {
        let (_, remote) = split(dir).ok_or_else(|| std::io::Error::other("Not a server folder."))?;
        let out = self.run(&format!("ls -la {}", quote(&remote)), Some(COMMAND_WAIT))?;
        let now = today();
        if let Some(err) =
            out.lines().map(str::trim).find(|l| !l.is_empty() && parse_ls_line(l, now).is_none())
        {
            let kind = if err.contains("not found") {
                std::io::ErrorKind::NotFound
            } else {
                std::io::ErrorKind::Other
            };
            return Err(std::io::Error::new(kind, err.to_string()));
        }
        Ok(snapshot_of(dir, &remote, &out))
    }

    pub fn mkdir(&mut self, remote: &str) -> std::io::Result<()> {
        self.quiet(&format!("mkdir {}", quote(remote)), Some(COMMAND_WAIT))
    }

    pub fn rename(&mut self, from: &str, to: &str) -> std::io::Result<()> {
        self.quiet(&format!("rename {} {}", quote(from), quote(to)), Some(COMMAND_WAIT))
    }

    /// Deletes a file, or a folder and everything in it.
    pub fn delete(&mut self, remote: &str, folder: bool) -> std::io::Result<()> {
        if !folder {
            return self.quiet(&format!("rm {}", quote(remote)), Some(COMMAND_WAIT));
        }
        let dir = self.list(&path("_", remote))?;
        for i in 0..dir.len() {
            let child = format!("{}/{}", remote.trim_end_matches('/'), dir.name_string(i));
            self.delete(&child, dir.is_dir(i))?;
        }
        self.quiet(&format!("rmdir {}", quote(remote)), Some(COMMAND_WAIT))
    }

    /// Downloads a file or folder into the local folder `into`.
    pub fn download(&mut self, remote: &str, into: &Path) -> std::io::Result<()> {
        self.quiet(&format!("get -r -p {} {}", quote(remote), quote(&local_arg(into))), None)
    }

    /// Uploads a local file or folder into the remote folder `into`.
    pub fn upload(&mut self, local: &Path, into: &str) -> std::io::Result<()> {
        self.quiet(&format!("put -r -p {} {}", quote(&local_arg(local)), quote(into)), None)
    }
}

/// Extra `-o` settings for the shared connections: none in the app. Tests use their own
/// known_hosts, since their askpass helper would be the test binary.
fn connect_options() -> Vec<String> {
    #[cfg(test)]
    return tests::OPTIONS.lock().unwrap_or_else(|e| e.into_inner()).clone();
    #[cfg(not(test))]
    Vec::new()
}

fn next_id() -> u64 {
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

/// Open browsing sessions by profile name. Transfers use their own (`transfer_session`).
static SESSIONS: std::sync::Mutex<Vec<(String, std::sync::Arc<std::sync::Mutex<Session>>)>> =
    std::sync::Mutex::new(Vec::new());

/// Runs `f` on the browsing session for the server `path` is on, connecting (or reconnecting
/// after a drop) as needed. Worker threads only: it can wait on the network and on login prompts.
pub fn with_session<T>(path: &Path, f: impl Fn(&mut Session) -> std::io::Result<T>) -> std::io::Result<T> {
    let (name, _) = split(path).ok_or_else(|| std::io::Error::other("Not a server folder."))?;
    let profile =
        profile(&name).ok_or_else(|| std::io::Error::other(format!("No saved server named {name}.")))?;
    for attempt in 0..2 {
        let existing = {
            let sessions = SESSIONS.lock().unwrap_or_else(|e| e.into_inner());
            sessions.iter().find(|(n, _)| n.eq_ignore_ascii_case(&name)).map(|(_, s)| s.clone())
        };
        let session = match existing {
            Some(s) if s.lock().unwrap_or_else(|e| e.into_inner()).alive() => s,
            _ => {
                let s = std::sync::Arc::new(std::sync::Mutex::new(Session::connect(
                    &profile,
                    &connect_options(),
                )?));
                let mut sessions = SESSIONS.lock().unwrap_or_else(|e| e.into_inner());
                sessions.retain(|(n, _)| !n.eq_ignore_ascii_case(&name));
                sessions.push((name.clone(), s.clone()));
                s
            }
        };
        let mut s = session.lock().unwrap_or_else(|e| e.into_inner());
        match f(&mut s) {
            // A dropped connection gets one fresh try.
            Err(_) if attempt == 0 && !s.alive() => continue,
            r => return r,
        }
    }
    Err(std::io::Error::other("The connection closed."))
}

/// A separate connection for one transfer, so browsing stays responsive while it runs.
pub fn transfer_session(path: &Path) -> std::io::Result<Session> {
    let (name, _) = split(path).ok_or_else(|| std::io::Error::other("Not a server folder."))?;
    let profile =
        profile(&name).ok_or_else(|| std::io::Error::other(format!("No saved server named {name}.")))?;
    Session::connect(&profile, &connect_options())
}

/// Whether `op` touches a server, so it runs here rather than through Windows (`ops::run`).
pub fn involves(op: &crate::ops::Op) -> bool {
    use crate::ops::Op;
    match op {
        Op::Delete { paths, .. } => paths.iter().any(|p| is_remote(p)),
        Op::Rename { path, .. } => is_remote(path),
        Op::NewFolder { dir } => is_remote(dir),
        Op::Copy { paths, dest } | Op::Move { paths, dest } => {
            is_remote(dest) || paths.iter().any(|p| is_remote(p))
        }
        Op::RenameMany { items } => items.iter().any(|(p, _)| is_remote(p)),
        Op::Restore { .. } => false,
    }
}

fn err(e: std::io::Error) -> String {
    e.to_string()
}

/// `name` in the remote folder `dir`.
fn child(dir: &str, name: &str) -> String {
    format!("{}/{name}", dir.trim_end_matches('/'))
}

fn name_of(path: &Path) -> String {
    path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

/// Runs a file operation that touches a server, as `ops::run` does for local ones: returns the
/// name to select afterwards. Server changes can't be undone. Transfers never overwrite: an item
/// already at the destination stops the operation before anything is copied.
pub fn run_op(op: &crate::ops::Op) -> Result<Option<String>, String> {
    use crate::ops::Op;
    let job = crate::activity::Job::start(label(op));
    let result = run_op_inner(op);
    job.finish(match &result {
        Ok(_) => "Completed".into(),
        Err(e) => format!("Stopped: {e}"),
    });
    if let (Ok(_), Op::Move { paths, .. }) = (&result, op)
        && paths.iter().all(|p| !is_remote(p))
    {
        // Moved up from this PC: the originals go to the Recycle Bin, so they can come back.
        crate::ops::run(&Op::Delete { paths: paths.clone(), recycle: true }, crate::ops::Mode::Silent)?;
    }
    result
}

fn label(op: &crate::ops::Op) -> String {
    use crate::ops::Op;
    let count = |n: usize| if n == 1 { "1 item".to_string() } else { format!("{n} items") };
    match op {
        Op::Copy { paths, dest } | Op::Move { paths, dest } => {
            let verb = if matches!(op, Op::Move { .. }) { "Move" } else { "Copy" };
            format!("{verb} {} to {}", count(paths.len()), dest.display())
        }
        Op::Delete { paths, .. } => format!("Delete {} on the server", count(paths.len())),
        Op::Rename { path, name } => format!("Rename {} to {name}", path.display()),
        Op::RenameMany { items } => format!("Rename {}", count(items.len())),
        Op::NewFolder { dir } => format!("New folder in {}", dir.display()),
        Op::Restore { .. } => "Restore".into(),
    }
}

fn run_op_inner(op: &crate::ops::Op) -> Result<Option<String>, String> {
    use crate::ops::Op;
    match op {
        Op::NewFolder { dir } => {
            let (_, remote) = split(dir).ok_or("Not a server folder.")?;
            with_session(dir, |s| {
                let taken: Vec<String> = {
                    let snap = s.list(dir)?;
                    (0..snap.len()).map(|i| snap.name_string(i).to_lowercase()).collect()
                };
                let name = (1..)
                    .map(|n| if n == 1 { "New folder".to_string() } else { format!("New folder ({n})") })
                    .find(|n| !taken.contains(&n.to_lowercase()))
                    .unwrap_or_default();
                s.mkdir(&child(&remote, &name))?;
                Ok(Some(name))
            })
            .map_err(err)
        }
        Op::Rename { path, name } => {
            let (_, from) = split(path).ok_or("Not a server folder.")?;
            let dir = from.rsplit_once('/').map_or("", |(d, _)| d);
            with_session(path, |s| s.rename(&from, &child(dir, name))).map_err(err)?;
            Ok(Some(name.clone()))
        }
        Op::RenameMany { items } => {
            for (path, name) in items {
                run_op_inner(&Op::Rename { path: path.clone(), name: name.clone() })?;
            }
            Ok(None)
        }
        Op::Delete { paths, .. } => {
            for path in paths {
                let (_, remote) = split(path).ok_or("Not a server folder.")?;
                // A file goes with `rm`; if that fails it is a folder (or gone).
                with_session(path, |s| s.delete(&remote, false).or_else(|_| s.delete(&remote, true)))
                    .map_err(err)?;
            }
            Ok(None)
        }
        Op::Copy { paths, dest } | Op::Move { paths, dest } => {
            let moving = matches!(op, Op::Move { .. });
            transfer(paths, dest, moving)?;
            Ok(paths.first().map(|p| name_of(p)))
        }
        Op::Restore { .. } => Err("Nothing to restore on a server.".into()),
    }
}

/// Copies (or moves) `paths` into `dest`: up to a server, down from one, or between servers
/// through a temporary folder.
fn transfer(paths: &[PathBuf], dest: &Path, moving: bool) -> Result<(), String> {
    let names: Vec<String> = paths.iter().map(|p| name_of(p)).collect();
    // Never overwrite: sftp.exe would, without asking.
    let existing: Vec<String> = if is_remote(dest) {
        let snap = with_session(dest, |s| s.list(dest)).map_err(err)?;
        (0..snap.len()).map(|i| snap.name_string(i).to_lowercase()).collect()
    } else {
        names.iter().filter(|n| dest.join(n).exists()).map(|n| n.to_lowercase()).collect()
    };
    if let Some(clash) = names.iter().find(|n| existing.contains(&n.to_lowercase())) {
        return Err(format!("{clash} is already in {}. Nothing was copied.", dest.display()));
    }
    for path in paths {
        match (is_remote(path), is_remote(dest)) {
            (false, true) => {
                let (_, into) = split(dest).ok_or("Not a server folder.")?;
                transfer_session(dest).and_then(|mut s| s.upload(path, &into)).map_err(err)?;
            }
            (true, false) => {
                let (_, from) = split(path).ok_or("Not a server folder.")?;
                transfer_session(path).and_then(|mut s| s.download(&from, dest)).map_err(err)?;
            }
            (true, true) => {
                let (from_profile, from) = split(path).ok_or("Not a server folder.")?;
                let (to_profile, into) = split(dest).ok_or("Not a server folder.")?;
                if moving && from_profile.eq_ignore_ascii_case(&to_profile) {
                    with_session(path, |s| s.rename(&from, &child(&into, &name_of(path)))).map_err(err)?;
                    continue;
                }
                // No copying on the server itself: down to a temporary folder, then up.
                let temp = std::env::temp_dir().join(format!(
                    "kestrel-sftp-copy-{}-{}",
                    std::process::id(),
                    next_id()
                ));
                std::fs::create_dir_all(&temp).map_err(|e| e.to_string())?;
                let result = transfer_session(path)
                    .and_then(|mut s| s.download(&from, &temp))
                    .and_then(|_| transfer_session(dest))
                    .and_then(|mut s| s.upload(&temp.join(name_of(path)), &into));
                let _ = std::fs::remove_dir_all(&temp);
                result.map_err(err)?;
            }
            (false, false) => return Err("Neither side is on a server.".into()),
        }
        if moving && is_remote(path) && !(is_remote(dest) && same_server(path, dest)) {
            let (_, from) = split(path).ok_or("Not a server folder.")?;
            with_session(path, |s| s.delete(&from, false).or_else(|_| s.delete(&from, true))).map_err(err)?;
        }
    }
    Ok(())
}

fn same_server(a: &Path, b: &Path) -> bool {
    matches!((split(a), split(b)), (Some((x, _)), Some((y, _))) if x.eq_ignore_ascii_case(&y))
}

/// Downloads a server file to a fresh temporary folder, for opening; returns the local copy.
pub fn download_to_temp(path: &Path) -> std::io::Result<PathBuf> {
    let (profile, remote) = split(path).ok_or_else(|| std::io::Error::other("Not a server file."))?;
    let dir = std::env::temp_dir()
        .join("Kestrel")
        .join("sftp")
        .join(&profile)
        .join(next_id().to_string() + &format!("-{}", std::process::id()));
    std::fs::create_dir_all(&dir)?;
    transfer_session(path)?.download(&remote, &dir)?;
    Ok(dir.join(name_of(path)))
}

/// Closes every connection (Kestrel is exiting).
pub fn disconnect_all() {
    SESSIONS.lock().unwrap_or_else(|e| e.into_inner()).clear();
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) static OPTIONS: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

    /// File operations through the shared connections, as the app runs them. Against the WSL
    /// test server; ignored: needs it running and LOCALAPPDATA pointed at test data (HANDOFF.md).
    #[test]
    #[ignore]
    fn file_operations_reach_the_server_and_never_overwrite() {
        use crate::ops::Op;
        let kh = std::env::temp_dir().join("kestrel-test-known-hosts");
        *OPTIONS.lock().unwrap() =
            vec![format!("UserKnownHostsFile={}", kh.display()), "StrictHostKeyChecking=accept-new".into()];
        let wsl = Profile {
            name: "wsl".into(),
            host: "127.0.0.1".into(),
            port: 2222,
            user: "kestrel".into(),
            ..Default::default()
        };
        save_profiles(std::slice::from_ref(&wsl)).unwrap();
        let base = path("wsl", "/home/kestrel/test");
        let ops_dir = base.join("ops");
        for leftover in ["ops", "New folder", "New folder (2)"] {
            let _ = run_op(&Op::Delete { paths: vec![base.join(leftover)], recycle: true });
        }
        assert_eq!(run_op(&Op::NewFolder { dir: base.clone() }).unwrap().as_deref(), Some("New folder"));
        let made = run_op(&Op::NewFolder { dir: base.clone() }).unwrap();
        assert_eq!(made.as_deref(), Some("New folder (2)"), "a second one gets a number");
        run_op(&Op::Rename { path: base.join("New folder"), name: "ops".into() }).unwrap();

        let local = std::env::temp_dir().join(format!("kestrel-ops-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&local);
        std::fs::create_dir_all(local.join("down")).unwrap();
        std::fs::write(local.join("up.txt"), "up").unwrap();
        run_op(&Op::Copy { paths: vec![local.join("up.txt")], dest: ops_dir.clone() }).unwrap();
        let again = run_op(&Op::Copy { paths: vec![local.join("up.txt")], dest: ops_dir.clone() });
        assert!(again.is_err_and(|e| e.contains("already")), "no silent overwrite");
        run_op(&Op::Copy { paths: vec![ops_dir.join("up.txt")], dest: local.join("down") }).unwrap();
        assert_eq!(std::fs::read_to_string(local.join("down").join("up.txt")).unwrap(), "up");
        run_op(&Op::Move { paths: vec![ops_dir.join("up.txt")], dest: base.join("New folder (2)") }).unwrap();
        let names = |dir: &Path| {
            let s = with_session(dir, |s| s.list(dir)).unwrap();
            (0..s.len()).map(|i| s.name_string(i)).collect::<Vec<_>>()
        };
        assert!(names(&ops_dir).is_empty());
        assert_eq!(names(&base.join("New folder (2)")), ["up.txt"]);

        run_op(&Op::Delete { paths: vec![ops_dir, base.join("New folder (2)")], recycle: true }).unwrap();
        let mut left = names(&base);
        left.sort();
        assert_eq!(left, ["a file.txt", "hello.txt", "sub"]);
        std::fs::remove_dir_all(local).unwrap();
        save_profiles(&[]).unwrap();
    }

    fn test_server() -> Session {
        let kh = std::env::temp_dir().join("kestrel-test-known-hosts");
        let p = Profile {
            name: "wsl".into(),
            host: "127.0.0.1".into(),
            port: 2222,
            user: "kestrel".into(),
            ..Default::default()
        };
        let options =
            [format!("UserKnownHostsFile={}", kh.display()), "StrictHostKeyChecking=accept-new".into()];
        Session::connect(&p, &options).expect("WSL test server on 127.0.0.1:2222 (see TASKS.md)")
    }

    /// Against the WSL test server. Ignored: needs it running.
    #[test]
    #[ignore]
    fn a_session_lists_changes_and_transfers() {
        let mut s = test_server();
        let base = "/home/kestrel/test";
        let work = format!("{base}/work dir");
        let _ = s.delete(&work, true);
        let names = |s: &mut Session, dir: &str| {
            let snap = s.list(&path("wsl", dir)).unwrap();
            let mut v: Vec<String> = (0..snap.len()).map(|i| snap.name_string(i)).collect();
            v.sort();
            v
        };
        assert_eq!(names(&mut s, base), ["a file.txt", "hello.txt", "sub"]);
        let missing = s.list(&path("wsl", "/nope")).unwrap_err();
        assert_eq!(missing.kind(), std::io::ErrorKind::NotFound, "{missing}");

        s.mkdir(&work).unwrap();
        assert!(s.mkdir(&work).is_err(), "already there");
        // Brackets in folder names: ls and get expand wildcards, mkdir and put's target don't.
        let br = format!("{work}/br [x]");
        s.mkdir(&br).unwrap();
        let local = std::env::temp_dir().join(format!("kestrel-sftp-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&local);
        std::fs::create_dir_all(local.join("up").join("inner")).unwrap();
        std::fs::write(local.join("up").join("odd [1].txt"), "upload").unwrap();
        std::fs::write(local.join("up").join("inner").join("deep.txt"), "deep").unwrap();
        s.upload(&local.join("up"), &br).unwrap();
        assert_eq!(names(&mut s, &br), ["up"]);
        assert_eq!(names(&mut s, &format!("{br}/up")), ["inner", "odd [1].txt"]);
        // `*` can't be in a Windows name, but can be on the server.
        s.rename(&format!("{br}/up/odd [1].txt"), &format!("{br}/up/star*.txt")).unwrap();
        assert_eq!(names(&mut s, &format!("{br}/up")), ["inner", "star*.txt"]);

        let down = local.join("down");
        std::fs::create_dir_all(&down).unwrap();
        s.download(&format!("{br}/up/inner"), &down).unwrap();
        assert_eq!(std::fs::read_to_string(down.join("inner").join("deep.txt")).unwrap(), "deep");
        s.rename(&format!("{br}/up/star*.txt"), &format!("{br}/up/renamed [2].txt")).unwrap();
        s.download(&format!("{br}/up/renamed [2].txt"), &down).unwrap();
        assert_eq!(std::fs::read_to_string(down.join("renamed [2].txt")).unwrap(), "upload");

        s.delete(&work, true).unwrap();
        assert_eq!(names(&mut s, base), ["a file.txt", "hello.txt", "sub"]);
        std::fs::remove_dir_all(local).unwrap();
    }

    #[test]
    fn remote_paths_map_both_ways() {
        let p = path("box", "/home/kestrel/test");
        assert_eq!(p, PathBuf::from(r"sftp:box\home\kestrel\test"));
        assert_eq!(split(&p), Some(("box".into(), "/home/kestrel/test".into())));
        assert_eq!(split(Path::new("SFTP:box")), Some(("box".into(), "/".into())));
        assert_eq!(path("box", "/"), PathBuf::from("sftp:box"));
        assert_eq!(parent(&p), Some(path("box", "/home/kestrel")));
        assert_eq!(parent(&path("box", "/home")), Some(path("box", "/")));
        assert_eq!(parent(&path("box", "/")), None);
        assert!(!is_remote(Path::new(r"C:\sftp:x")) && split(Path::new("sftp:")).is_none());
        assert_eq!(split(&p.join("a b.txt")).unwrap().1, "/home/kestrel/test/a b.txt");
    }

    #[test]
    fn profiles_round_trip_and_skip_broken_entries() {
        let profiles = vec![
            Profile {
                name: "box".into(),
                host: "127.0.0.1".into(),
                port: 2222,
                user: "kestrel".into(),
                key: None,
                start: "/home/kestrel/test".into(),
            },
            Profile {
                name: "work".into(),
                host: "example.com".into(),
                port: 22,
                user: "me".into(),
                key: Some(PathBuf::from(r"C:\keys\id")),
                start: String::new(),
            },
        ];
        assert_eq!(Profile::parse_all(&Profile::to_text(&profiles)), profiles);
        assert!(Profile::parse_all("[bad:name]\nhost=x\n[nohost]\nuser=y\n").is_empty());
        assert!(!Profile::valid_name("a\\b") && Profile::valid_name("my server"));
    }

    #[test]
    fn ls_lines_parse_names_sizes_and_dates() {
        let now = (2026, 12, 3);
        let (name, dir, link, size, modified) =
            parse_ls_line("-rw-r--r--    1 1000     1000           17 Dec  3 10:00 a  file.txt", now)
                .unwrap();
        assert_eq!((name.as_str(), dir, link, size), ("a  file.txt", false, false, 17));
        assert_eq!(modified, local_filetime(2026, 12, 3, 10, 0).unwrap());
        let (_, dir, ..) =
            parse_ls_line("drwxr-xr-x    2 1000     1000         4096 Jan  5  2024 sub", now).unwrap();
        assert!(dir);
        let (.., m) =
            parse_ls_line("-rw-r--r--    1 0        0               0 Dec 25 09:00 x", now).unwrap();
        assert_eq!(m, local_filetime(2025, 12, 25, 9, 0).unwrap(), "a later day this year means last year");
        let (_, _, link, ..) =
            parse_ls_line("lrwxrwxrwx    1 0        0               4 Dec  1 09:00 up", now).unwrap();
        assert!(link);
        assert!(parse_ls_line("drwxr-xr-x    2 0        0            4096 Dec  1 09:00 .", now).is_none());
        assert!(parse_ls_line("sftp> ls -ln", now).is_none());
        assert!(parse_ls_line("", now).is_none());
    }

    #[test]
    fn listings_take_off_the_folder_and_mark_folders_and_dot_files() {
        // As sftp.exe prints them (owner names, masked modes, no link count).
        let ls = "drwx******    ? kestrel  kestrel      4096 Dec  3 23:23 /x/.\n\
                  drwx******    ? kestrel  kestrel      4096 Dec  3 23:23 /x/..\n\
                  drwx******    ? kestrel  kestrel      4096 Dec  1 09:00 /x/sub\n\
                  -rw-******    ? kestrel  kestrel         5 Dec  1 09:00 /x/.profile\n\
                  -rw-******    ? kestrel  kestrel        17 Dec  1 09:00 /x/a file.txt\n";
        let s = snapshot_of(&path("box", "/x"), "/x", ls);
        assert_eq!(
            (0..s.len()).map(|i| s.name_string(i)).collect::<Vec<_>>(),
            ["sub", ".profile", "a file.txt"]
        );
        assert!(s.is_dir(0) && !s.is_dir(1));
        assert!(s.is_hidden(1));
        assert_eq!((s.entries[1].size, s.entries[0].size), (5, 0));
        let root = snapshot_of(&path("box", "/"), "/", "drwx******    ? 0  0  4096 Dec  1 09:00 /home\n");
        assert_eq!(root.name_string(0), "home");
    }
}
