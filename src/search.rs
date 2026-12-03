//! Search below a folder for names containing some text. Worker threads only:
//! it reads every folder under the root.

use std::collections::VecDeque;
use std::io;
use std::path::Path;

use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;

use crate::listing::{Snapshot, list_dir};
use crate::sort::Query;

/// Enough to be useful; a search matching more than this should be narrowed.
pub const MAX_RESULTS: usize = 100_000;

/// Everything under `root` whose name contains `query` (ignoring case), as a
/// snapshot of `root` with names relative to it (`sub\file.txt`). Junctions and
/// other reparse points aren't entered, so links can't make it loop. Folders
/// that can't be read are skipped, and so are hidden and protected items that `shown`
/// (show hidden, show protected system files) leaves out, with everything below them.
/// `cancelled` is checked before each folder and file; `progress` gets the number of matches so far.
pub fn search(
    root: &Path,
    query: &str,
    (show_hidden, show_system): (bool, bool),
    cancelled: &dyn Fn() -> bool,
    progress: &mut dyn FnMut(usize),
) -> io::Result<Snapshot> {
    let q = Query::parse(query, crate::sort::now());
    let needle = q.content.as_deref().map(Needle::new);
    let mut out = Snapshot::new(root.to_path_buf());
    let mut queue = VecDeque::from([(root.to_path_buf(), Vec::<u16>::new())]);
    let mut first = true;
    while let Some((dir, prefix)) = queue.pop_front() {
        if cancelled() {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let listed = match list_dir(&dir) {
            Ok(s) => s,
            Err(e) if first => return Err(e),
            Err(_) => continue, // access denied etc.: skip that folder
        };
        first = false;
        for i in 0..listed.len() {
            if !crate::sort::visible(&listed, i, show_hidden, show_system) {
                continue;
            }
            let name = listed.name(i);
            let mut rel = prefix.clone();
            if !rel.is_empty() {
                rel.push(b'\\' as u16);
            }
            rel.extend_from_slice(name);
            let e = &listed.entries[i];
            let found = q.matches(&listed, i)
                && needle.as_ref().is_none_or(|needle| {
                    !listed.is_dir(i)
                        && e.size <= MAX_CONTENT
                        && needle.found_in(&dir.join(listed.name_os(i)), cancelled)
                });
            if cancelled() {
                return Err(io::ErrorKind::Interrupted.into());
            }
            if found {
                out.add(&rel, e.attrs, e.size, e.modified);
                if let Some(last) = out.entries.last_mut() {
                    last.created = e.created;
                }
                if out.len() >= MAX_RESULTS {
                    return Ok(out);
                }
            }
            if listed.is_dir(i) && e.attrs & FILE_ATTRIBUTE_REPARSE_POINT.0 == 0 {
                queue.push_back((dir.join(listed.name_os(i)), rel));
            }
        }
        progress(out.len());
    }
    Ok(out)
}

/// Files larger than this aren't read for `content:`.
const MAX_CONTENT: u64 = 16 << 20;

/// Read this much of a file at a time, checking for cancel between reads.
const CHUNK: usize = 1 << 20;

/// `content:` text (lowercase UTF-8) and its UTF-16LE spelling, prepared once per search.
/// Matching ignores ASCII case only, in both encodings.
struct Needle {
    utf8: Vec<u8>,
    utf16: Vec<u8>,
}

impl Needle {
    fn new(text: &[u8]) -> Needle {
        let utf16 = String::from_utf8_lossy(text).encode_utf16().flat_map(u16::to_le_bytes).collect();
        Needle { utf8: text.to_vec(), utf16 }
    }

    fn in_bytes(&self, data: &[u8]) -> bool {
        data.windows(self.utf8.len()).any(|w| w == self.utf8)
            || data.windows(self.utf16.len()).any(|w| w == self.utf16)
    }

    /// Whether the file holds the text. A file over `MAX_CONTENT`, even one that grew after it
    /// was listed, counts as not holding it.
    /// ponytail: a plain scan of each file; an index is the upgrade if searches get slow.
    fn found_in(&self, path: &Path, cancelled: &dyn Fn() -> bool) -> bool {
        use std::io::Read;
        let Ok(file) = std::fs::File::open(path) else { return false };
        let mut file = file.take(MAX_CONTENT + 1);
        // Bytes carried into the next chunk, so a match across the boundary is still found.
        let keep = self.utf8.len().max(self.utf16.len()) - 1;
        let mut window = Vec::with_capacity(CHUNK + keep);
        let mut chunk = vec![0u8; CHUNK];
        let mut total = 0u64;
        loop {
            if cancelled() {
                return false;
            }
            let n = match file.read(&mut chunk) {
                Ok(0) => return false,
                Ok(n) => n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => return false,
            };
            total += n as u64;
            if total > MAX_CONTENT {
                return false;
            }
            let start = window.len();
            window.extend_from_slice(&chunk[..n]);
            window[start..].make_ascii_lowercase();
            if self.in_bytes(&window) {
                return true;
            }
            window.drain(..window.len().saturating_sub(keep));
        }
    }
}

/// A folder's total from `folder_size`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Total {
    Exact(u64),
    /// Some folder below couldn't be read: at least this much.
    AtLeast(u64),
    /// The folder itself couldn't be read.
    Unreadable,
}

/// Total bytes of every file below `dir`, hidden ones included, as Explorer's Properties counts.
/// Junctions aren't entered and unreadable folders are skipped. `None`: cancelled.
pub fn folder_size(dir: &Path, cancelled: &dyn Fn() -> bool) -> Option<Total> {
    let mut queue = vec![dir.to_path_buf()];
    let (mut total, mut complete, mut root) = (0, true, true);
    while let Some(dir) = queue.pop() {
        if cancelled() {
            return None;
        }
        let Ok(listed) = list_dir(&dir) else {
            if root {
                return Some(Total::Unreadable);
            }
            complete = false;
            continue;
        };
        root = false;
        for (i, e) in listed.entries.iter().enumerate() {
            if !listed.is_dir(i) {
                total += e.size;
            } else if e.attrs & FILE_ATTRIBUTE_REPARSE_POINT.0 == 0 {
                queue.push(dir.join(listed.name_os(i)));
            }
        }
    }
    Some(if complete { Total::Exact(total) } else { Total::AtLeast(total) })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::windows::ffi::OsStrExt;
    use std::path::PathBuf;

    fn temp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("fep-search-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn found(s: &Snapshot) -> Vec<String> {
        let mut v: Vec<String> = (0..s.len()).map(|i| s.name_string(i)).collect();
        v.sort();
        v
    }

    fn run(root: &Path, q: &str, hidden: bool) -> std::io::Result<Snapshot> {
        search(root, q, (hidden, false), &|| false, &mut |_| {})
    }

    #[test]
    fn protected_folders_stay_closed_unless_shown() {
        let d = temp("protected");
        let sys = d.join("sys");
        fs::create_dir(&sys).unwrap();
        fs::write(sys.join("match.txt"), "").unwrap();
        let ok = std::process::Command::new("attrib").args(["+h", "+s"]).arg(&sys).output().unwrap();
        assert!(ok.status.success());
        let names = |shown| found(&search(&d, "match", shown, &|| false, &mut |_| {}).unwrap());
        assert!(names((false, false)).is_empty());
        assert!(names((true, false)).is_empty(), "hidden shown, protected still left out");
        assert_eq!(names((true, true)), [r"sys\match.txt"]);
        let _ = std::process::Command::new("attrib").args(["-h", "-s"]).arg(&sys).output();
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn content_matches_across_a_chunk_boundary_and_stops_on_cancel() {
        let d = temp("chunks");
        let mut data = vec![b'.'; CHUNK - 3];
        data.extend_from_slice(b"NEEDLE");
        fs::write(d.join("edge.txt"), &data).unwrap();
        let needle = Needle::new(b"needle");
        assert!(needle.found_in(&d.join("edge.txt"), &|| false));
        assert!(!needle.found_in(&d.join("edge.txt"), &|| true), "cancelled before the first read");
        let wide: Vec<u8> = "x"
            .repeat(CHUNK / 2 - 1)
            .encode_utf16()
            .chain("Needle".encode_utf16())
            .flat_map(u16::to_le_bytes)
            .collect();
        fs::write(d.join("wide.txt"), wide).unwrap();
        assert!(needle.found_in(&d.join("wide.txt"), &|| false));
        assert!(matches!(
            search(&d, "content:needle", (false, false), &|| true, &mut |_| {}),
            Err(e) if e.kind() == io::ErrorKind::Interrupted
        ));
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn finds_matches_in_subfolders_as_relative_names() {
        let d = temp("nested");
        fs::create_dir_all(d.join("a").join("b")).unwrap();
        fs::create_dir_all(d.join("reports")).unwrap();
        fs::write(d.join("a").join("b").join("report1.txt"), "").unwrap();
        fs::write(d.join("Report2.txt"), "").unwrap();
        fs::write(d.join("a").join("other.txt"), "").unwrap();
        let s = run(&d, "REPORT", false).unwrap();
        assert_eq!(found(&s), ["Report2.txt", r"a\b\report1.txt", "reports"]);
        let i = (0..s.len()).find(|&i| s.name_string(i) == "reports").unwrap();
        assert!(s.is_dir(i));
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn content_search_reads_utf8_and_utf16_files() {
        let d = temp("content");
        fs::write(d.join("a.txt"), "Invoice TOTAL: 42").unwrap();
        let utf16: Vec<u8> = "\u{feff}grand total".encode_utf16().flat_map(u16::to_le_bytes).collect();
        fs::write(d.join("b.txt"), utf16).unwrap();
        fs::write(d.join("c.txt"), "nothing here").unwrap();
        fs::create_dir(d.join("total folder")).unwrap();
        assert_eq!(found(&run(&d, "content:total", false).unwrap()), ["a.txt", "b.txt"]);
        assert_eq!(found(&run(&d, "b content:total", false).unwrap()), ["b.txt"]);
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn content_and_folders_are_read_under_their_exact_names() {
        use std::os::windows::ffi::OsStringExt;
        let d = temp("exact");
        let lone = std::ffi::OsString::from_wide(&[0xD800, b'x' as u16]);
        fs::create_dir(d.join(&lone)).unwrap();
        fs::write(d.join(&lone).join("in.txt"), "needle").unwrap();
        fs::create_dir(d.join("\u{FFFD}x")).unwrap();
        fs::write(d.join("\u{FFFD}x").join("in.txt"), "y".repeat(100)).unwrap();
        assert_eq!(run(&d, "content:needle", false).unwrap().len(), 1);
        assert_eq!(folder_size(&d, &|| false), Some(Total::Exact(106)));
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn folder_size_adds_up_nested_files_once() {
        let d = temp("size");
        fs::create_dir_all(d.join("a").join("b")).unwrap();
        fs::write(d.join("one.txt"), "x".repeat(10)).unwrap();
        fs::write(d.join("a").join("b").join("two.txt"), "x".repeat(32)).unwrap();
        let link = d.join("a").join("loop");
        let ok = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .arg(&link)
            .arg(&d)
            .output()
            .unwrap();
        assert!(ok.status.success());
        assert_eq!(
            folder_size(&d, &|| false),
            Some(Total::Exact(42)),
            "the junction back to the root isn't counted"
        );
        assert_eq!(folder_size(&d, &|| true), None);
        fs::remove_dir(&link).unwrap();
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn folder_size_tells_empty_from_unreadable() {
        let d = temp("denied");
        fs::create_dir_all(d.join("empty")).unwrap();
        fs::create_dir_all(d.join("part").join("locked")).unwrap();
        fs::write(d.join("part").join("x.txt"), "x".repeat(5)).unwrap();
        let deny = |p: &Path, on: bool| {
            let args = if on { ["/deny", "*S-1-1-0:(RD)"] } else { ["/remove:d", "*S-1-1-0"] };
            let ok = std::process::Command::new("icacls").arg(p).args(args).output().unwrap();
            assert!(ok.status.success(), "{}", String::from_utf8_lossy(&ok.stdout));
        };
        deny(&d.join("part").join("locked"), true);
        assert_eq!(folder_size(&d.join("empty"), &|| false), Some(Total::Exact(0)));
        assert_eq!(folder_size(&d.join("part"), &|| false), Some(Total::AtLeast(5)));
        assert_eq!(folder_size(&d.join("part").join("locked"), &|| false), Some(Total::Unreadable));
        deny(&d.join("part").join("locked"), false);
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn does_not_follow_junctions() {
        let d = temp("loop");
        fs::write(d.join("target.txt"), "").unwrap();
        let link = d.join("loop");
        let ok = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .arg(&link)
            .arg(&d)
            .output()
            .unwrap();
        assert!(ok.status.success(), "{}", String::from_utf8_lossy(&ok.stdout));
        assert_eq!(found(&run(&d, "target", false).unwrap()), ["target.txt"]);
        fs::remove_dir(&link).unwrap();
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn hidden_items_are_skipped_unless_shown() {
        let d = temp("hidden");
        let h = d.join("secret match.txt");
        fs::write(&h, "").unwrap();
        let wide: Vec<u16> = h.as_os_str().encode_wide().chain([0]).collect();
        unsafe {
            windows::Win32::Storage::FileSystem::SetFileAttributesW(
                windows::core::PCWSTR(wide.as_ptr()),
                windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_HIDDEN,
            )
        }
        .unwrap();
        assert!(run(&d, "match", false).unwrap().is_empty());
        assert_eq!(run(&d, "match", true).unwrap().len(), 1);
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn cancelling_stops_the_search() {
        let d = temp("cancel");
        fs::create_dir_all(d.join("x")).unwrap();
        let err = search(&d, "x", (false, false), &|| true, &mut |_| {}).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::Interrupted);
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn missing_root_is_an_error() {
        let d = temp("missing");
        assert_eq!(run(&d.join("nope"), "x", false).unwrap_err().kind(), std::io::ErrorKind::NotFound);
        fs::remove_dir_all(d).unwrap();
    }
}
