//! A program in a hidden pseudo-console (ConPTY). sftp.exe buffers its output when it writes
//! to a pipe; in a console it writes each line as it goes, so commands can be answered one by one.

use std::ffi::c_void;
use std::io::{Read, Write};
use std::os::windows::io::{FromRawHandle, OwnedHandle};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows::Win32::System::Console::{COORD, ClosePseudoConsole, CreatePseudoConsole, HPCON};
use windows::Win32::System::Pipes::CreatePipe;
use windows::Win32::System::Threading::{
    CREATE_UNICODE_ENVIRONMENT, CreateProcessW, DeleteProcThreadAttributeList, EXTENDED_STARTUPINFO_PRESENT,
    InitializeProcThreadAttributeList, LPPROC_THREAD_ATTRIBUTE_LIST, PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE,
    PROCESS_INFORMATION, STARTUPINFOEXW, TerminateProcess, UpdateProcThreadAttribute, WaitForSingleObject,
};
use windows::core::PWSTR;

/// Wide enough that `ls -l` lines never wrap.
const COLUMNS: i16 = 4096;

pub struct Console {
    pcon: HPCON,
    process: OwnedHandle,
    input: std::fs::File,
    /// Everything the program wrote, escape codes removed, and whether it has exited.
    output: Arc<(Mutex<(String, bool)>, Condvar)>,
}

// The handles are only used behind the owner's lock.
unsafe impl Send for Console {}

impl Console {
    /// Starts `command_line` with `env` added to this process's environment.
    pub fn start(command_line: &str, env: &[(&str, &str)]) -> std::io::Result<Console> {
        unsafe {
            let (mut in_read, mut in_write, mut out_read, mut out_write) =
                (HANDLE::default(), HANDLE::default(), HANDLE::default(), HANDLE::default());
            CreatePipe(&mut in_read, &mut in_write, None, 0)?;
            CreatePipe(&mut out_read, &mut out_write, None, 0)?;
            let size = COORD { X: COLUMNS, Y: 50 };
            let pcon = CreatePseudoConsole(size, in_read, out_write, 0);
            // The console holds its own copies of these ends.
            let _ = CloseHandle(in_read);
            let _ = CloseHandle(out_write);
            let pcon = pcon?;

            let mut bytes = 0usize;
            let _ = InitializeProcThreadAttributeList(None, 1, None, &mut bytes);
            let mut buffer = vec![0u8; bytes];
            let list = LPPROC_THREAD_ATTRIBUTE_LIST(buffer.as_mut_ptr() as *mut c_void);
            InitializeProcThreadAttributeList(Some(list), 1, None, &mut bytes)?;
            UpdateProcThreadAttribute(
                list,
                0,
                PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE as usize,
                Some(pcon.0 as *const c_void),
                size_of::<HPCON>(),
                None,
                None,
            )?;
            let mut si = STARTUPINFOEXW::default();
            si.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
            // Empty standard handles, so the child can't pick up ours and uses the pseudo-console.
            si.StartupInfo.dwFlags = windows::Win32::System::Threading::STARTF_USESTDHANDLES;
            si.lpAttributeList = list;

            let mut block: Vec<u16> = Vec::new();
            let added: Vec<String> = env.iter().map(|(k, _)| k.to_ascii_uppercase()).collect();
            for (k, v) in std::env::vars_os() {
                if !added.contains(&k.to_string_lossy().to_ascii_uppercase()) {
                    block.extend(format!("{}={}", k.to_string_lossy(), v.to_string_lossy()).encode_utf16());
                    block.push(0);
                }
            }
            for (k, v) in env {
                block.extend(format!("{k}={v}").encode_utf16());
                block.push(0);
            }
            block.push(0);

            let mut line: Vec<u16> = command_line.encode_utf16().chain([0]).collect();
            let mut pi = PROCESS_INFORMATION::default();
            let started = CreateProcessW(
                None,
                Some(PWSTR(line.as_mut_ptr())),
                None,
                None,
                false,
                EXTENDED_STARTUPINFO_PRESENT | CREATE_UNICODE_ENVIRONMENT,
                Some(block.as_ptr() as *const c_void),
                None,
                &si.StartupInfo,
                &mut pi,
            );
            DeleteProcThreadAttributeList(list);
            if let Err(e) = started {
                ClosePseudoConsole(pcon);
                let _ = CloseHandle(in_write);
                let _ = CloseHandle(out_read);
                return Err(e.into());
            }
            let _ = CloseHandle(pi.hThread);

            let output = Arc::new((Mutex::new((String::new(), false)), Condvar::new()));
            let mut reader = std::fs::File::from_raw_handle(out_read.0);
            let shared = output.clone();
            std::thread::Builder::new().name("sftp-console".into()).spawn(move || {
                let mut buf = [0u8; 8192];
                let mut clean = Cleaner::default();
                loop {
                    let n = reader.read(&mut buf).unwrap_or(0);
                    let (lock, ready) = &*shared;
                    let mut out = lock.lock().unwrap_or_else(|e| e.into_inner());
                    if n == 0 {
                        out.1 = true;
                        ready.notify_all();
                        return;
                    }
                    clean.feed(&buf[..n], &mut out.0);
                    ready.notify_all();
                }
            })?;
            Ok(Console {
                pcon,
                process: OwnedHandle::from_raw_handle(pi.hProcess.0),
                input: std::fs::File::from_raw_handle(in_write.0),
                output,
            })
        }
    }

    /// Types `text` as keystrokes; `\r` is Enter.
    pub fn type_text(&mut self, text: &str) -> std::io::Result<()> {
        self.input.write_all(text.as_bytes())?;
        self.input.flush()
    }

    /// Waits until the output so far satisfies `done` (given the text after `from`), the program
    /// exits, or `timeout` passes (`Duration::MAX`: no limit). Returns that text and whether
    /// `done` was met.
    pub fn wait(&self, from: usize, timeout: Duration, done: impl Fn(&str) -> bool) -> (String, bool) {
        let (lock, ready) = &*self.output;
        let deadline = Instant::now().checked_add(timeout);
        let mut out = lock.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            let text = out.0.get(from..).unwrap_or("");
            if done(text) || out.1 || !self.alive() {
                return (text.to_string(), done(text));
            }
            let left = deadline.map_or(Duration::MAX, |d| d.saturating_duration_since(Instant::now()));
            if left.is_zero() {
                return (text.to_string(), false);
            }
            out = ready
                .wait_timeout(out, left.min(Duration::from_millis(200)))
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }

    /// How much output has arrived.
    pub fn len(&self) -> usize {
        self.output.0.lock().unwrap_or_else(|e| e.into_inner()).0.len()
    }

    pub fn alive(&self) -> bool {
        use std::os::windows::io::AsRawHandle;
        unsafe { WaitForSingleObject(HANDLE(self.process.as_raw_handle()), 0) != WAIT_OBJECT_0 }
    }
}

impl Drop for Console {
    fn drop(&mut self) {
        use std::os::windows::io::AsRawHandle;
        unsafe {
            let _ = TerminateProcess(HANDLE(self.process.as_raw_handle()), 1);
            // Also ends the reader thread: the output pipe closes.
            ClosePseudoConsole(self.pcon);
        }
    }
}

/// Turns console output into plain text: drops escape sequences and carriage returns.
#[derive(Default)]
struct Cleaner {
    pending: Vec<u8>,
}

impl Cleaner {
    fn feed(&mut self, bytes: &[u8], out: &mut String) {
        self.pending.extend_from_slice(bytes);
        let b = std::mem::take(&mut self.pending);
        let mut i = 0;
        let mut text = Vec::with_capacity(b.len());
        while i < b.len() {
            match b[i] {
                0x1b => match escape_len(&b[i..]) {
                    Some(n) => i += n,
                    None => {
                        self.pending = b[i..].to_vec(); // cut off mid-sequence; finish next time
                        break;
                    }
                },
                b'\r' | 0x07 => i += 1,
                c => {
                    text.push(c);
                    i += 1;
                }
            }
        }
        // A UTF-8 character split across reads waits for its other half.
        let valid = match std::str::from_utf8(&text) {
            Ok(_) => text.len(),
            Err(e) if e.error_len().is_none() => e.valid_up_to(),
            Err(_) => text.len(),
        };
        out.push_str(&String::from_utf8_lossy(&text[..valid]));
        if valid < text.len() {
            let mut rest = text[valid..].to_vec();
            rest.extend_from_slice(&self.pending);
            self.pending = rest;
        }
    }
}

/// Length of the escape sequence at the start of `b`, or none if it isn't complete yet.
fn escape_len(b: &[u8]) -> Option<usize> {
    match b.get(1)? {
        // CSI: ESC [ parameters, then a final byte 0x40..=0x7e.
        b'[' => b[2..].iter().position(|c| (0x40..=0x7e).contains(c)).map(|p| p + 3),
        // OSC: ESC ] text, ended by BEL or ESC \.
        b']' => {
            let body = &b[2..];
            body.iter().enumerate().find_map(|(k, &c)| match c {
                0x07 => Some(k + 3),
                0x1b if body.get(k + 1) == Some(&b'\\') => Some(k + 4),
                _ => None,
            })
        }
        // Character-set selection: ESC ( X.
        b'(' | b')' => b.get(2).map(|_| 3),
        _ => Some(2),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escape_codes_and_carriage_returns_are_dropped() {
        let mut c = Cleaner::default();
        let mut out = String::new();
        c.feed(b"\x1b[?25l\x1b[2J\x1b[mhello\r\n\x1b]0;title\x07sftp> ", &mut out);
        assert_eq!(out, "hello\nsftp> ");
        // A sequence and a UTF-8 character split between reads.
        let mut out = String::new();
        c.feed(b"a\x1b[3", &mut out);
        c.feed(b"8;5;1mb \xc3", &mut out);
        c.feed(b"\xa9", &mut out);
        assert_eq!(out, "ab \u{e9}");
    }
}
