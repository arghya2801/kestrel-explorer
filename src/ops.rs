//! File operations through Windows' own engine (`IFileOperation`): Recycle Bin,
//! undo records, progress and conflict dialogs. Each call blocks until the
//! operation ends, so it runs on its own worker thread.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use windows::Win32::Foundation::{HWND, S_OK};
use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_DIRECTORY;
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance, CoTaskMemFree};
use windows::Win32::UI::Shell::{
    FILEOPERATION_FLAGS, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOCONFIRMMKDIR, FOF_NOERRORUI,
    FOF_RENAMEONCOLLISION, FOF_SILENT, FOFX_RECYCLEONDELETE, FileOperation, IFileOperation,
    IFileOperationProgressSink, IFileOperationProgressSink_Impl, IShellItem, SHCreateItemFromParsingName,
    SIGDN, SIGDN_DESKTOPABSOLUTEPARSING, SIGDN_FILESYSPATH,
};
use windows::core::{HRESULT, HSTRING, PCWSTR, Ref, implement};

use crate::shell::Com;

#[derive(Debug, Clone, PartialEq)]
pub enum Op {
    Delete {
        paths: Vec<PathBuf>,
        recycle: bool,
    },
    Rename {
        path: PathBuf,
        name: String,
    },
    NewFolder {
        dir: PathBuf,
    },
    Copy {
        paths: Vec<PathBuf>,
        dest: PathBuf,
    },
    Move {
        paths: Vec<PathBuf>,
        dest: PathBuf,
    },
    /// Undo of a move, rename or recycle: each item (by parsing name; Recycle Bin
    /// items have no file path) goes back to its original path.
    Restore {
        items: Vec<(String, PathBuf)>,
    },
    /// Batch rename: each path gets its new name, in one operation (one undo).
    RenameMany {
        items: Vec<(PathBuf, String)>,
    },
}

/// Batch rename: `find` is replaced by `replace` in each name's stem (the extension stays);
/// an empty `find` replaces the whole stem. `#` in `replace` becomes 1, 2, 3... padded to
/// the same width. Fails with the reason if any result is invalid or two results collide.
pub fn batch_names(names: &[String], find: &str, replace: &str) -> Result<Vec<String>, String> {
    let width = names.len().to_string().len();
    let mut seen = std::collections::HashSet::new();
    names
        .iter()
        .enumerate()
        .map(|(i, name)| {
            let (stem, ext) = match name.rfind('.') {
                Some(dot) if dot > 0 => name.split_at(dot),
                _ => (name.as_str(), ""),
            };
            let replacement = replace.replace('#', &format!("{:0width$}", i + 1));
            let stem = if find.is_empty() { replacement } else { stem.replace(find, &replacement) };
            let new = validate_name(&format!("{stem}{ext}")).map_err(|e| format!("{name}: {e}"))?;
            if !seen.insert(new.to_lowercase()) {
                return Err(format!("Two items would both be named \"{new}\"."));
            }
            Ok(new)
        })
        .collect()
}

#[derive(Debug, Clone, Copy)]
pub enum Mode {
    /// Windows shows progress, confirmations and errors, owned by this window.
    Interactive(isize),
    /// No UI at all; failures come back as errors. For tests.
    Silent,
}

const RESERVED: [&str; 22] = [
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8", "COM9",
    "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

/// A file name as Windows will store it (outer spaces and trailing dots
/// dropped), or why it can't be used.
pub fn validate_name(name: &str) -> Result<String, String> {
    let name = name.trim_matches(' ').trim_end_matches(['.', ' ']);
    if name.is_empty() {
        return Err("A name can't be empty.".into());
    }
    if name.chars().any(|c| (c as u32) < 32 || r#"\/:*?"<>|"#.contains(c)) {
        return Err(r#"A name can't contain any of these characters: \ / : * ? " < > |"#.into());
    }
    if name.encode_utf16().count() > 255 {
        return Err("That name is too long.".into());
    }
    let stem = name.split('.').next().unwrap_or("").trim_end().to_ascii_uppercase();
    if RESERVED.contains(&stem.as_str()) {
        return Err(format!("\"{name}\" is reserved by Windows."));
    }
    Ok(name.to_string())
}

/// `base`, or `base (2)`, `base (3)`, ... whichever doesn't exist yet.
pub fn unique_name(base: &str, exists: impl Fn(&str) -> bool) -> String {
    if !exists(base) {
        return base.to_string();
    }
    (2..).map(|n| format!("{base} ({n})")).find(|n| !exists(n)).unwrap_or_default()
}

fn item(path: &Path) -> Result<IShellItem, String> {
    unsafe { SHCreateItemFromParsingName(&HSTRING::from(path.as_os_str()), None) }
        .map_err(|e| format!("{}: {}", path.display(), e.message()))
}

const NO_SINK: Option<&IFileOperationProgressSink> = None;

/// Runs `op` to completion and records it for Undo. Returns the name of the item to
/// select afterwards (new or renamed), or `None`. Cancelled by the user counts as success.
pub fn run(op: &Op, mode: Mode) -> Result<Option<String>, String> {
    run_recorded(&spelled_out(op), mode, true).0
}

/// `path` without 8.3 short names, as the shell reports finished items; unchanged if it doesn't exist.
fn long(path: &Path) -> PathBuf {
    use std::os::windows::ffi::OsStringExt;
    let mut buf = vec![0u16; 32768];
    let n = unsafe {
        windows::Win32::Storage::FileSystem::GetLongPathNameW(
            &HSTRING::from(path.as_os_str()),
            Some(&mut buf),
        )
    };
    match n as usize {
        0 => path.to_path_buf(),
        n if n >= buf.len() => path.to_path_buf(),
        n => std::ffi::OsString::from_wide(&buf[..n]).into(),
    }
}

/// `op` with its sources spelled out by `long`, so finished items match them.
fn spelled_out(op: &Op) -> Op {
    let all = |paths: &[PathBuf]| paths.iter().map(|p| long(p)).collect();
    match op {
        Op::Delete { paths, recycle } => Op::Delete { paths: all(paths), recycle: *recycle },
        Op::Copy { paths, dest } => Op::Copy { paths: all(paths), dest: dest.clone() },
        Op::Move { paths, dest } => Op::Move { paths: all(paths), dest: dest.clone() },
        Op::Rename { path, name } => Op::Rename { path: long(path), name: name.clone() },
        Op::RenameMany { items } => {
            Op::RenameMany { items: items.iter().map(|(p, n)| (long(p), n.clone())).collect() }
        }
        Op::NewFolder { .. } | Op::Restore { .. } => op.clone(),
    }
}

/// How an operation ended. Items finished before a cancel or failure stay done.
#[derive(Debug, Clone, PartialEq)]
enum Ended {
    Completed,
    Cancelled,
    Failed(String),
}

impl Ended {
    fn status(&self) -> String {
        match self {
            Ended::Completed => "Completed".into(),
            Ended::Cancelled => "Cancelled".into(),
            Ended::Failed(e) => format!("Stopped: {e}"),
        }
    }
    fn result(self, select: Option<String>) -> Result<Option<String>, String> {
        match self {
            Ended::Completed => Ok(select),
            Ended::Cancelled => Ok(None),
            Ended::Failed(e) => Err(e),
        }
    }
}

/// `fresh`: a new operation, which ends what Redo could repeat. Also returns what finished.
fn run_recorded(op: &Op, mode: Mode, fresh: bool) -> (Result<Option<String>, String>, Vec<Done>) {
    let job = crate::activity::Job::start(label(op));
    let (select, done, ended) = run_inner(op, mode).unwrap_or_else(|e| (None, Vec::new(), Ended::Failed(e)));
    job.finish(ended.status());
    let mut history = HISTORY.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(entry) = undo_of(op, &done) {
        if history.undo.len() == MAX_UNDO {
            history.undo.remove(0);
        }
        history.undo.push(entry);
    }
    if fresh && !done.is_empty() {
        history.redo.clear();
    }
    (ended.result(select), done)
}

/// The operation as the File operations window lists it.
fn label(op: &Op) -> String {
    match op {
        Op::Copy { paths, dest } => format!("Copy {} items to {}", paths.len(), dest.display()),
        Op::Move { paths, dest } => format!("Move {} items to {}", paths.len(), dest.display()),
        Op::Delete { paths, recycle } => format!(
            "{} {} items\r\n{}",
            if *recycle { "Recycle" } else { "Delete permanently" },
            paths.len(),
            paths.first().map(|p| p.display().to_string()).unwrap_or_default()
        ),
        Op::Rename { path, name } => format!("Rename {} to {name}", path.display()),
        Op::NewFolder { dir } => format!("New folder in {}", dir.display()),
        Op::Restore { items } => format!("Put back {} items", items.len()),
        Op::RenameMany { items } => format!("Rename {} items", items.len()),
    }
}

/// This process's Undo and Redo stacks, like Explorer's: (undo, original) pairs, and originals.
struct History {
    undo: Vec<(Op, Op)>,
    redo: Vec<Op>,
}
const MAX_UNDO: usize = 100;
static HISTORY: Mutex<History> = Mutex::new(History { undo: Vec::new(), redo: Vec::new() });

/// Whether Undo and Redo have anything to do.
pub fn can_undo_redo() -> (bool, bool) {
    let h = HISTORY.lock().unwrap_or_else(|e| e.into_inner());
    (!h.undo.is_empty(), !h.redo.is_empty())
}

/// Reverses the latest operation. `None`: nothing to undo. Items it put back move to Redo;
/// the rest stay on Undo.
pub fn undo(mode: Mode) -> Option<Result<Option<String>, String>> {
    let (undo, original) = HISTORY.lock().unwrap_or_else(|e| e.into_inner()).undo.pop()?;
    let job = crate::activity::Job::start(format!("Undo {}", label(&original)));
    let (_, done, ended) = run_inner(&undo, mode).unwrap_or_else(|e| (None, Vec::new(), Ended::Failed(e)));
    job.finish(ended.status());
    let reversed = completed(&undo, &done);
    let mut h = HISTORY.lock().unwrap_or_else(|e| e.into_inner());
    if reversed.iter().any(|&r| r) {
        h.redo.push(pick(&original, |k| reversed[k]));
    }
    if !reversed.iter().all(|&r| r) {
        h.undo.push((pick(&undo, |k| !reversed[k]), pick(&original, |k| !reversed[k])));
    }
    Some(ended.result(None))
}

/// Repeats the latest undone operation. `None`: nothing to redo. Items it didn't get to stay on Redo.
pub fn redo(mode: Mode) -> Option<Result<Option<String>, String>> {
    let op = HISTORY.lock().unwrap_or_else(|e| e.into_inner()).redo.pop()?;
    let (result, done) = run_recorded(&op, mode, false);
    let finished = completed(&op, &done);
    if !finished.iter().all(|&f| f) {
        HISTORY.lock().unwrap_or_else(|e| e.into_inner()).redo.push(pick(&op, |k| !finished[k]));
    }
    Some(result)
}

/// What each item became, collected while Windows works, so Undo knows the real names.
#[implement(IFileOperationProgressSink)]
struct Sink(std::sync::Arc<Mutex<Vec<Done>>>);

/// A finished item: its source path (none for a new item) and what it became, as a
/// parsing name (none once permanently deleted).
type Done = (Option<PathBuf>, Option<String>);

impl Sink {
    fn record(&self, from: Ref<IShellItem>, hr: HRESULT, made: Ref<IShellItem>) {
        // Skipped items report other success codes and make nothing.
        if hr.is_ok() && (hr == S_OK || made.is_some()) {
            let from = from.as_ref().and_then(|f| name_of(f, SIGDN_FILESYSPATH)).map(PathBuf::from);
            let to = made.as_ref().and_then(|m| name_of(m, SIGDN_DESKTOPABSOLUTEPARSING));
            self.0.lock().unwrap_or_else(|e| e.into_inner()).push((from, to));
        }
    }
}

fn name_of(item: &IShellItem, kind: SIGDN) -> Option<String> {
    unsafe {
        let p = item.GetDisplayName(kind).ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as _));
        s
    }
}

type R = windows::core::Result<()>;

impl IFileOperationProgressSink_Impl for Sink_Impl {
    fn PostRenameItem(
        &self,
        _: u32,
        i: Ref<IShellItem>,
        _: &PCWSTR,
        hr: HRESULT,
        made: Ref<IShellItem>,
    ) -> R {
        self.record(i, hr, made);
        Ok(())
    }
    fn PostMoveItem(
        &self,
        _: u32,
        i: Ref<IShellItem>,
        _: Ref<IShellItem>,
        _: &PCWSTR,
        hr: HRESULT,
        made: Ref<IShellItem>,
    ) -> R {
        self.record(i, hr, made);
        Ok(())
    }
    fn PostCopyItem(
        &self,
        _: u32,
        i: Ref<IShellItem>,
        _: Ref<IShellItem>,
        _: &PCWSTR,
        hr: HRESULT,
        made: Ref<IShellItem>,
    ) -> R {
        self.record(i, hr, made);
        Ok(())
    }
    fn PostDeleteItem(&self, _: u32, i: Ref<IShellItem>, hr: HRESULT, made: Ref<IShellItem>) -> R {
        self.record(i, hr, made);
        Ok(())
    }
    fn PostNewItem(
        &self,
        _: u32,
        _: Ref<IShellItem>,
        _: &PCWSTR,
        _: &PCWSTR,
        _: u32,
        hr: HRESULT,
        made: Ref<IShellItem>,
    ) -> R {
        self.record(Ref::default(), hr, made);
        Ok(())
    }
    fn StartOperations(&self) -> R {
        Ok(())
    }
    fn FinishOperations(&self, _: HRESULT) -> R {
        Ok(())
    }
    fn PreRenameItem(&self, _: u32, _: Ref<IShellItem>, _: &PCWSTR) -> R {
        Ok(())
    }
    fn PreMoveItem(&self, _: u32, _: Ref<IShellItem>, _: Ref<IShellItem>, _: &PCWSTR) -> R {
        Ok(())
    }
    fn PreCopyItem(&self, _: u32, _: Ref<IShellItem>, _: Ref<IShellItem>, _: &PCWSTR) -> R {
        Ok(())
    }
    fn PreDeleteItem(&self, _: u32, _: Ref<IShellItem>) -> R {
        Ok(())
    }
    fn PreNewItem(&self, _: u32, _: Ref<IShellItem>, _: &PCWSTR) -> R {
        Ok(())
    }
    fn UpdateProgress(&self, _: u32, _: u32) -> R {
        Ok(())
    }
    fn ResetTimer(&self) -> R {
        Ok(())
    }
    fn PauseTimer(&self) -> R {
        Ok(())
    }
    fn ResumeTimer(&self) -> R {
        Ok(())
    }
}

fn same(a: &Path, b: &Path) -> bool {
    use std::os::windows::ffi::OsStrExt;
    let fold = |p: &Path| crate::sort::fold(&p.as_os_str().encode_wide().collect::<Vec<_>>());
    fold(a) == fold(b)
}

/// The paths an operation works on, one per item.
fn sources(op: &Op) -> Vec<&Path> {
    match op {
        Op::Delete { paths, .. } | Op::Copy { paths, .. } | Op::Move { paths, .. } => {
            paths.iter().map(PathBuf::as_path).collect()
        }
        Op::Rename { path, .. } => vec![path],
        Op::RenameMany { items } => items.iter().map(|(p, _)| p.as_path()).collect(),
        Op::NewFolder { dir } => vec![dir],
        Op::Restore { items } => items.iter().map(|(_, original)| original.as_path()).collect(),
    }
}

/// Which of `op`'s items finished, by position.
fn completed(op: &Op, done: &[Done]) -> Vec<bool> {
    match op {
        Op::NewFolder { .. } => vec![!done.is_empty()],
        // A put-back item is known by where it landed; Recycle Bin items have no file path.
        Op::Restore { .. } => sources(op)
            .into_iter()
            .map(|p| done.iter().any(|d| d.1.as_deref().is_some_and(|to| same(Path::new(to), p))))
            .collect(),
        _ => sources(op)
            .into_iter()
            .map(|p| done.iter().any(|d| d.0.as_deref().is_some_and(|f| same(f, p))))
            .collect(),
    }
}

/// `op` with only the items at the positions `keep` accepts.
fn pick(op: &Op, keep: impl Fn(usize) -> bool) -> Op {
    fn kept<T: Clone>(items: &[T], keep: &impl Fn(usize) -> bool) -> Vec<T> {
        items.iter().enumerate().filter(|(k, _)| keep(*k)).map(|(_, i)| i.clone()).collect()
    }
    match op {
        Op::Delete { paths, recycle } => Op::Delete { paths: kept(paths, &keep), recycle: *recycle },
        Op::Copy { paths, dest } => Op::Copy { paths: kept(paths, &keep), dest: dest.clone() },
        Op::Move { paths, dest } => Op::Move { paths: kept(paths, &keep), dest: dest.clone() },
        Op::RenameMany { items } => Op::RenameMany { items: kept(items, &keep) },
        Op::Restore { items } => Op::Restore { items: kept(items, &keep) },
        Op::Rename { .. } | Op::NewFolder { .. } => op.clone(),
    }
}

/// The operation that reverses the finished part of `op`, paired item by item with that part.
fn undo_of(op: &Op, done: &[Done]) -> Option<(Op, Op)> {
    match op {
        Op::Delete { recycle: false, .. } | Op::Restore { .. } => None,
        Op::NewFolder { .. } => {
            let made = done.iter().find_map(|d| d.1.clone())?;
            Some((Op::Delete { paths: vec![made.into()], recycle: true }, op.clone()))
        }
        _ => {
            let pairs: Vec<(usize, PathBuf, String)> = sources(op)
                .into_iter()
                .enumerate()
                .filter_map(|(k, p)| {
                    let to = done.iter().find(|d| d.0.as_deref().is_some_and(|f| same(f, p)))?.1.clone()?;
                    Some((k, p.to_path_buf(), to))
                })
                .collect();
            if pairs.is_empty() {
                return None;
            }
            let original = pick(op, |k| pairs.iter().any(|p| p.0 == k));
            let undo = if matches!(op, Op::Copy { .. }) {
                // Undoing a copy recycles the copies, as Explorer does.
                Op::Delete { paths: pairs.into_iter().map(|(_, _, to)| to.into()).collect(), recycle: true }
            } else {
                Op::Restore { items: pairs.into_iter().map(|(_, from, to)| (to, from)).collect() }
            };
            Some((undo, original))
        }
    }
}

/// Runs `op` and returns the item to select, what finished, and how it ended.
/// `Err`: nothing started.
fn run_inner(op: &Op, mode: Mode) -> Result<(Option<String>, Vec<Done>, Ended), String> {
    let _com = Com::init();
    let fail = |what: &str, e: windows::core::Error| format!("Couldn't {what}: {}", e.message());
    unsafe {
        let fo: IFileOperation =
            CoCreateInstance(&FileOperation, None, CLSCTX_ALL).map_err(|e| fail("start the operation", e))?;
        let mut flags = FOF_NOCONFIRMMKDIR | FOF_ALLOWUNDO;
        match mode {
            Mode::Silent => flags |= FOF_SILENT | FOF_NOERRORUI | FOF_NOCONFIRMATION,
            Mode::Interactive(owner) => {
                let _ = fo.SetOwnerWindow(HWND(owner as _));
            }
        }
        let mut select = None;
        match op {
            Op::Delete { paths, recycle } => {
                flags = if *recycle {
                    // Explorer doesn't ask before recycling (the Recycle Bin is the undo), unless
                    // Settings asks to.
                    let ask = crate::prefs::get().confirm_recycle && matches!(mode, Mode::Interactive(_));
                    let quiet = if ask { FILEOPERATION_FLAGS(0) } else { FOF_NOCONFIRMATION };
                    flags | FOFX_RECYCLEONDELETE | quiet
                } else {
                    FILEOPERATION_FLAGS(flags.0 & !FOF_ALLOWUNDO.0)
                };
                for p in paths {
                    fo.DeleteItem(&item(p)?, NO_SINK).map_err(|e| fail("delete", e))?;
                }
            }
            Op::Rename { path, name } => {
                let name = validate_name(name)?;
                fo.RenameItem(&item(path)?, &HSTRING::from(&name), NO_SINK).map_err(|e| fail("rename", e))?;
                select = Some(name);
            }
            Op::NewFolder { dir } => {
                let name = unique_name("New folder", |n| dir.join(n).exists());
                let attrs = FILE_ATTRIBUTE_DIRECTORY.0;
                fo.NewItem(&item(dir)?, attrs, &HSTRING::from(&name), PCWSTR::null(), NO_SINK)
                    .map_err(|e| fail("create the folder", e))?;
                select = Some(name);
            }
            Op::Copy { paths, dest } | Op::Move { paths, dest } => {
                // Pasting into the folder a file came from makes "name - Copy", like Explorer.
                if matches!(op, Op::Copy { .. }) && paths.iter().any(|p| p.parent() == Some(dest.as_path())) {
                    flags |= FOF_RENAMEONCOLLISION;
                }
                let dest_item = item(dest)?;
                for p in paths {
                    let r = if matches!(op, Op::Copy { .. }) {
                        fo.CopyItem(&item(p)?, &dest_item, PCWSTR::null(), NO_SINK)
                    } else {
                        fo.MoveItem(&item(p)?, &dest_item, PCWSTR::null(), NO_SINK)
                    };
                    r.map_err(|e| fail("copy", e))?;
                }
            }
            Op::RenameMany { items } => {
                for (path, name) in items {
                    let name = validate_name(name)?;
                    fo.RenameItem(&item(path)?, &HSTRING::from(&name), NO_SINK)
                        .map_err(|e| fail("rename", e))?;
                }
            }
            Op::Restore { items } => {
                for (now, original) in items {
                    let (Some(parent), Some(name)) = (original.parent(), original.file_name()) else {
                        continue;
                    };
                    fo.MoveItem(&item(Path::new(now))?, &item(parent)?, &HSTRING::from(name), NO_SINK)
                        .map_err(|e| fail("put the item back", e))?;
                }
            }
        }
        fo.SetOperationFlags(flags).map_err(|e| fail("start the operation", e))?;
        let made = std::sync::Arc::default();
        let sink: IFileOperationProgressSink = Sink(std::sync::Arc::clone(&made)).into();
        let advised = fo.Advise(&sink).map_err(|e| fail("start the operation", e))?;
        let performed = fo.PerformOperations().map_err(|e| fail("finish", e));
        let _ = fo.Unadvise(advised);
        // Whatever finished before a failure or cancel can still be undone.
        let done = std::mem::take(&mut *made.lock().unwrap_or_else(|e| e.into_inner()));
        let ended = match performed {
            Err(e) => Ended::Failed(e),
            Ok(()) if fo.GetAnyOperationsAborted().is_ok_and(|b| b.as_bool()) => Ended::Cancelled,
            Ok(()) => Ended::Completed,
        };
        Ok((select, done, ended))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn temp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("fep-ops-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        long(&d)
    }

    #[test]
    fn names_are_cleaned_or_rejected() {
        assert_eq!(validate_name("  report.txt  ").as_deref(), Ok("report.txt"));
        assert_eq!(validate_name("trailing...").as_deref(), Ok("trailing"));
        for bad in ["", "   ", "...", "a/b", r"a\b", "a:b", "a*b", "a?b", "a\"b", "a<b", "a>b", "a|b"] {
            assert!(validate_name(bad).is_err(), "{bad:?} accepted");
        }
        for reserved in ["CON", "con", "Con.txt", "NUL", "aux.log", "COM1", "lpt9.doc", "PRN"] {
            assert!(validate_name(reserved).is_err(), "{reserved:?} accepted");
        }
        assert!(validate_name("COM10").is_ok() && validate_name("console").is_ok());
        assert!(validate_name(&"x".repeat(256)).is_err());
    }

    #[test]
    fn new_names_count_up_past_existing_ones() {
        let taken = ["New folder", "New folder (2)"];
        let exists = |n: &str| taken.iter().any(|t| t.eq_ignore_ascii_case(n));
        assert_eq!(unique_name("New folder", exists), "New folder (3)");
        assert_eq!(unique_name("Other", exists), "Other");
    }

    #[test]
    fn rename_new_folder_copy_move_and_delete() {
        let d = temp("all");
        fs::write(d.join("a.txt"), "aaa").unwrap();
        fs::write(d.join("b.txt"), "b").unwrap();

        run(&Op::Rename { path: d.join("a.txt"), name: "renamed.txt".into() }, Mode::Silent).unwrap();
        assert!(d.join("renamed.txt").exists() && !d.join("a.txt").exists());

        let made = run(&Op::NewFolder { dir: d.clone() }, Mode::Silent).unwrap();
        assert_eq!(made.as_deref(), Some("New folder"));
        assert!(d.join("New folder").is_dir());
        assert_eq!(
            run(&Op::NewFolder { dir: d.clone() }, Mode::Silent).unwrap().as_deref(),
            Some("New folder (2)")
        );

        let dest = d.join("New folder");
        let both = vec![d.join("renamed.txt"), d.join("b.txt")];
        run(&Op::Copy { paths: both.clone(), dest: dest.clone() }, Mode::Silent).unwrap();
        assert_eq!(fs::read_to_string(dest.join("renamed.txt")).unwrap(), "aaa");
        assert!(d.join("b.txt").exists(), "copy keeps the source");

        run(&Op::Move { paths: vec![d.join("b.txt")], dest: d.join("New folder (2)") }, Mode::Silent)
            .unwrap();
        assert!(!d.join("b.txt").exists() && d.join("New folder (2)").join("b.txt").exists());

        run(&Op::Delete { paths: vec![d.join("renamed.txt"), dest.clone()], recycle: false }, Mode::Silent)
            .unwrap();
        assert!(!d.join("renamed.txt").exists() && !dest.exists());
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn every_recorded_operation_undoes() {
        let d = temp("undo");
        fs::write(d.join("x.txt"), "x").unwrap();
        fs::create_dir(d.join("sub")).unwrap();
        let undo = |op: Op| {
            let (_, done, _) = run_inner(&op, Mode::Silent).unwrap_or_else(|e| panic!("{op:?}: {e}"));
            // Same items, but kept out of the real Recycle Bin.
            let undo = match undo_of(&op, &done).expect("undoable").0 {
                Op::Delete { paths, .. } => Op::Delete { paths, recycle: false },
                undo => undo,
            };
            run_inner(&undo, Mode::Silent).unwrap_or_else(|e| panic!("{undo:?}: {e}"));
        };
        let names = || {
            let mut n: Vec<_> = fs::read_dir(&d).unwrap().map(|e| e.unwrap().file_name()).collect();
            n.sort();
            n
        };
        let before = names();
        undo(Op::Rename { path: d.join("x.txt"), name: "y.txt".into() });
        assert_eq!(names(), before);
        undo(Op::RenameMany { items: vec![(d.join("x.txt"), "a.txt".into()), (d.join("sub"), "b".into())] });
        assert_eq!(names(), before);
        // Windows names the copy "x - Copy.txt"; Undo must remove that one, not x.txt.
        undo(Op::Copy { paths: vec![d.join("x.txt")], dest: d.clone() });
        assert_eq!(names(), before);
        undo(Op::NewFolder { dir: d.clone() });
        assert_eq!(names(), before);
        undo(Op::Move { paths: vec![d.join("x.txt")], dest: d.join("sub") });
        assert_eq!(names(), before);
        undo(Op::Delete { paths: vec![d.join("x.txt")], recycle: true });
        assert_eq!(fs::read_to_string(d.join("x.txt")).unwrap(), "x", "restored from the Recycle Bin");
        let permanent = Op::Delete { paths: vec![d.join("x.txt")], recycle: false };
        let (_, done, _) = run_inner(&permanent, Mode::Silent).unwrap();
        assert_eq!(undo_of(&permanent, &done), None, "permanent deletes can't be undone");
        fs::remove_dir_all(d).unwrap();
    }

    /// Holds `path` open so Windows can't move it.
    fn lock(path: &Path) -> fs::File {
        use std::os::windows::fs::OpenOptionsExt;
        fs::OpenOptions::new().read(true).share_mode(0).open(path).unwrap()
    }

    #[test]
    fn a_move_that_fails_partway_can_undo_what_moved() {
        let d = temp("partial");
        fs::create_dir(d.join("dest")).unwrap();
        fs::write(d.join("a.txt"), "a").unwrap();
        fs::write(d.join("b.txt"), "b").unwrap();
        let op = Op::Move { paths: vec![d.join("a.txt"), d.join("b.txt")], dest: d.join("dest") };
        let held = lock(&d.join("b.txt"));
        let (_, done, ended) = run_inner(&op, Mode::Silent).unwrap();
        drop(held);
        assert_ne!(ended, Ended::Completed);
        assert!(d.join("dest").join("a.txt").exists() && d.join("b.txt").exists());
        assert_eq!(completed(&op, &done), [true, false]);
        let (undo, original) = undo_of(&op, &done).expect("the moved item can go back");
        assert_eq!(original, Op::Move { paths: vec![d.join("a.txt")], dest: d.join("dest") });
        let (_, done, ended) = run_inner(&undo, Mode::Silent).unwrap();
        assert_eq!(ended, Ended::Completed);
        assert_eq!(completed(&undo, &done), [true]);
        assert!(d.join("a.txt").exists() && !d.join("dest").join("a.txt").exists());
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn an_undo_that_fails_partway_splits_between_redo_and_undo() {
        let d = temp("partial-undo");
        fs::create_dir(d.join("dest")).unwrap();
        fs::write(d.join("a.txt"), "a").unwrap();
        fs::write(d.join("b.txt"), "b").unwrap();
        let op = Op::Move { paths: vec![d.join("a.txt"), d.join("b.txt")], dest: d.join("dest") };
        let (_, done, ended) = run_inner(&op, Mode::Silent).unwrap();
        assert_eq!(ended, Ended::Completed);
        let (undo, original) = undo_of(&op, &done).unwrap();
        assert_eq!(original, op);

        let held = lock(&d.join("dest").join("b.txt"));
        let (_, done, ended) = run_inner(&undo, Mode::Silent).unwrap();
        drop(held);
        assert_ne!(ended, Ended::Completed);
        let reversed = completed(&undo, &done);
        assert_eq!(reversed, [true, false]);
        assert!(d.join("a.txt").exists() && d.join("dest").join("b.txt").exists());
        // Redo moves only a.txt again; Undo still has b.txt to put back.
        assert_eq!(
            pick(&original, |k| reversed[k]),
            Op::Move { paths: vec![d.join("a.txt")], dest: d.join("dest") }
        );
        let rest = pick(&undo, |k| !reversed[k]);
        assert_eq!(
            pick(&original, |k| !reversed[k]),
            Op::Move { paths: vec![d.join("b.txt")], dest: d.join("dest") }
        );
        let (_, done, _) = run_inner(&rest, Mode::Silent).unwrap();
        assert_eq!(completed(&rest, &done), [true]);
        assert!(d.join("b.txt").exists());
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn nothing_finished_means_nothing_to_undo() {
        let op = Op::Copy { paths: vec![PathBuf::from(r"C:\x\a.txt")], dest: PathBuf::from(r"C:\y") };
        assert_eq!(undo_of(&op, &[]), None);
        assert_eq!(completed(&op, &[]), [false]);
        let done = [(Some(PathBuf::from(r"c:\X\A.TXT")), Some(r"C:\y\a.txt".to_string()))];
        assert_eq!(completed(&op, &done), [true], "paths match ignoring case");
        assert_eq!(Ended::Cancelled.status(), "Cancelled");
        assert_eq!(Ended::Cancelled.result(Some("x".into())), Ok(None));
    }

    #[test]
    fn batch_names_replace_number_and_reject_collisions() {
        let names: Vec<String> = ["IMG_1.jpg", "IMG_2.jpg", "notes.txt"].map(String::from).to_vec();
        assert_eq!(batch_names(&names, "IMG_", "Trip ").unwrap(), ["Trip 1.jpg", "Trip 2.jpg", "notes.txt"]);
        assert_eq!(
            batch_names(&names, "", "Photo #").unwrap(),
            ["Photo 1.jpg", "Photo 2.jpg", "Photo 3.txt"]
        );
        let many: Vec<String> = (0..12).map(|i| format!("f{i}")).collect();
        assert_eq!(batch_names(&many, "", "x#").unwrap()[0], "x01", "numbers are padded to the count");
        assert!(batch_names(&names, "", "same").is_err_and(|e| e.contains("same.jpg")));
        assert!(batch_names(&names, "IMG", "a:b").is_err());
    }

    #[test]
    fn copying_onto_the_same_folder_makes_a_copy() {
        let d = temp("dup");
        fs::write(d.join("x.txt"), "x").unwrap();
        run(&Op::Copy { paths: vec![d.join("x.txt")], dest: d.clone() }, Mode::Silent).unwrap();
        assert_eq!(fs::read_dir(&d).unwrap().count(), 2, "Windows names the copy \"x - Copy.txt\"");
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn failures_come_back_as_errors() {
        let d = temp("fail");
        let r = run(&Op::Rename { path: d.join("missing.txt"), name: "y.txt".into() }, Mode::Silent);
        assert!(r.is_err(), "{r:?}");
        fs::remove_dir_all(d).unwrap();
    }
}
