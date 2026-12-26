//! Small filename predicates shared by the ingest and Photos scanners.

use regex::Regex;
use serde::{Deserialize, Serialize};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

/// How the names of the files that FileFlow makes for itself begin.
pub const OWN_FILE: &str = ".fileflow-";

/// Compiled include/exclude regex filter on a file *name* (feature: whitelist/blacklist).
///
/// A file passes when it matches `include` (or `include` is unset) AND does not match
/// `exclude`. Both patterns test the file name only (not the path). Empty pattern = unset.
///
/// Build with [`NameFilter::compile`] (fallible) at a trust boundary, or
/// [`NameFilter::compile_or_deny`] inside a scanner — a pattern that fails to compile
/// becomes a *deny-all* filter so a broken config moves nothing rather than silently
/// ignoring the filter and moving files it can't correctly judge (fail closed).
#[derive(Default)]
pub struct NameFilter {
    include: Option<Regex>,
    exclude: Option<Regex>,
    deny_all: bool,
}

impl NameFilter {
    /// Compile both patterns. Empty string = that side is unset. Errors on bad regex.
    pub fn compile(include: &str, exclude: &str) -> Result<Self, regex::Error> {
        let opt = |p: &str| -> Result<Option<Regex>, regex::Error> {
            if p.is_empty() {
                Ok(None)
            } else {
                Ok(Some(Regex::new(p)?))
            }
        };
        Ok(Self { include: opt(include)?, exclude: opt(exclude)?, deny_all: false })
    }

    /// Compile, falling back to a deny-all filter if either pattern is invalid.
    /// Scanners use this so a hand-edited bad pattern fails closed (moves nothing).
    pub fn compile_or_deny(include: &str, exclude: &str) -> Self {
        Self::compile(include, exclude).unwrap_or(Self {
            include: None,
            exclude: None,
            deny_all: true,
        })
    }

    /// True if `path`'s file name passes the filter.
    pub fn accepts(&self, path: &Path) -> bool {
        if self.deny_all {
            return false;
        }
        // No patterns set → a true no-op: accept everything, including names that
        // aren't valid UTF-8 (which only the regex test below would need to read).
        if self.include.is_none() && self.exclude.is_none() {
            return true;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            return false;
        };
        let included = self.include.as_ref().map(|re| re.is_match(name)).unwrap_or(true);
        let excluded = self.exclude.as_ref().is_some_and(|re| re.is_match(name));
        included && !excluded
    }
}

/// Validate a user-entered regex for the config trust boundary. Empty = ok (unset).
/// Returns a human-readable error so `save_config` can reject a bad pattern.
pub fn validate_regex(pattern: &str) -> Result<(), String> {
    if pattern.is_empty() {
        return Ok(());
    }
    Regex::new(pattern).map(|_| ()).map_err(|e| e.to_string())
}

/// True if `path`'s extension matches any of `extensions` (case-insensitive).
/// An empty list matches everything.
pub fn ext_matches(path: &Path, extensions: &[String]) -> bool {
    if extensions.is_empty() {
        return true;
    }
    match path.extension().and_then(|e| e.to_str()) {
        Some(ext) => extensions.iter().any(|w| w.eq_ignore_ascii_case(ext)),
        None => false,
    }
}

/// True for dotfiles (e.g. `.DS_Store`), which we never ingest.
pub fn is_hidden(path: &Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .map(|n| n.starts_with('.'))
        .unwrap_or(false)
}

/// Insert `-{n}` before the extension: `a.arw` → `a-1.arw`. Used to de-collide.
pub fn with_suffix(name: &Path, n: usize) -> PathBuf {
    let stem = name.file_stem().and_then(|s| s.to_str()).unwrap_or("");
    match name.extension().and_then(|e| e.to_str()) {
        Some(ext) => PathBuf::from(format!("{stem}-{n}.{ext}")),
        None => PathBuf::from(format!("{stem}-{n}")),
    }
}

/// Whole-file byte comparison. Callers pre-check equal length, so this only confirms
/// that two same-sized files are truly identical. Used both to prove an existing dest
/// is a prior copy (skip path) and to verify every fresh copy before it counts.
pub fn files_equal(a: &Path, b: &Path, len: u64) -> bool {
    let (Ok(mut fa), Ok(mut fb)) = (std::fs::File::open(a), std::fs::File::open(b)) else {
        return false;
    };
    let (mut ba, mut bb) = ([0u8; 65536], [0u8; 65536]);
    let mut remaining = len;
    while remaining > 0 {
        let n = remaining.min(ba.len() as u64) as usize;
        if fa.read_exact(&mut ba[..n]).is_err() || fb.read_exact(&mut bb[..n]).is_err() {
            return false;
        }
        if ba[..n] != bb[..n] {
            return false;
        }
        remaining -= n as u64;
    }
    true
}

/// The size and date of a file at one moment, to tell later if it is still the same file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stamp {
    len: u64,
    /// Modification time in seconds since 1970.
    modified: i64,
}

impl Stamp {
    pub fn of(path: &Path) -> std::io::Result<Self> {
        std::fs::metadata(path).map(|m| Self::from(&m))
    }

    /// Is `path` still that file? The date may differ by the 2 s that FAT and exFAT round it by.
    pub fn matches(&self, path: &Path) -> bool {
        Self::of(path).is_ok_and(|now| now.len == self.len && now.modified.abs_diff(self.modified) <= 2)
    }
}

impl From<&std::fs::Metadata> for Stamp {
    fn from(m: &std::fs::Metadata) -> Self {
        Stamp { len: m.len(), modified: filetime::FileTime::from_last_modification_time(m).unix_seconds() }
    }
}

/// A new hidden name in `dir` for a file that is not finished: scans and watchers leave it alone.
fn unfinished(dir: &Path) -> PathBuf {
    static FILES: AtomicUsize = AtomicUsize::new(0);
    let n = FILES.fetch_add(1, Ordering::Relaxed);
    dir.join(format!("{OWN_FILE}part-{}-{n}", std::process::id()))
}

/// Replace the contents of `path` in one step: a crash or a full disk leaves the old file
/// whole, never a half-written one.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    // Through a link, so a config kept elsewhere stays there.
    let path = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let tmp = unfinished(path.parent().unwrap_or_else(|| Path::new(".")));
    let written = std::fs::File::create(&tmp)
        .and_then(|mut f| f.write_all(bytes).and_then(|()| f.sync_all()))
        .and_then(|()| std::fs::rename(&tmp, &path));
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    written
}

/// Copy a file to `name.{tag}-1.ext` (or -2, …) beside it, so the next write can't destroy
/// the only copy. A second call finds the copy that the first one made.
pub fn keep_aside(path: &Path, tag: &str) -> std::io::Result<PathBuf> {
    let len = std::fs::metadata(path)?.len();
    let stem = path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
    let ext = path.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
    let mut n = 1;
    loop {
        let copy = path.with_file_name(format!("{stem}.{tag}-{n}{ext}"));
        match std::fs::metadata(&copy) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                copy_verified(path, &copy, len)?;
                return Ok(copy);
            }
            Err(e) => return Err(e),
            Ok(m) if m.len() == len && files_equal(path, &copy, len) => return Ok(copy),
            Ok(_) => n += 1,
        }
    }
}

/// Copy `src` (of `len` bytes) to the free path `dest`, then verify size + every byte
/// against a fresh read of the source, preserving mtime. A copy that doesn't verify is
/// removed and reported as `InvalidData`, so it can never count as a safe copy.
///
/// The verify re-reads the *source* on purpose: a flaky card read during the copy
/// differs from the second read and is caught. A hash computed during the copy would
/// save that read but would bless corrupted bytes, so it is deliberately not used.
///
/// The file gets its real name only at the end: a copy that is cut off (no power, the disk
/// pulled out) leaves a hidden `.fileflow-part-…` file, never something that looks complete.
pub fn copy_verified(src: &Path, dest: &Path, len: u64) -> std::io::Result<()> {
    copy_verified_with(src, dest, len, |from, to| std::fs::copy(from, to))
}

/// Wait until the bytes are on the disk, not only in memory: the source may be deleted next.
fn flush(file: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    let synced = sync(&std::fs::File::open(file)?);
    #[cfg(not(unix))]
    let synced = {
        // Windows flushes only a file that is open for writing, and a copy is read-only when
        // its source is (a locked photo).
        let rights = std::fs::metadata(file)?.permissions();
        let locked = rights.readonly();
        if locked {
            let mut writable = rights.clone();
            #[allow(clippy::permissions_set_readonly_false)] // that lint is about Unix
            writable.set_readonly(false);
            std::fs::set_permissions(file, writable)?;
        }
        let synced = std::fs::File::options().write(true).open(file).and_then(|f| f.sync_all());
        if locked {
            std::fs::set_permissions(file, rights)?;
        }
        synced
    };
    match synced {
        Err(e) if cannot_flush(&e) => Ok(()), // the copy did verify, as before
        done => done,
    }
}

#[cfg(unix)]
fn sync(file: &std::fs::File) -> std::io::Result<()> {
    let synced = file.sync_all();
    // On macOS that asks the disk itself. A share that refuses may still know the plain request.
    #[cfg(target_os = "macos")]
    if synced.as_ref().is_err_and(cannot_flush) {
        use std::os::fd::AsRawFd;
        // SAFETY: the descriptor belongs to `file`, which is open during the call.
        return if unsafe { libc::fsync(file.as_raw_fd()) } == 0 { Ok(()) } else { Err(std::io::Error::last_os_error()) };
    }
    synced
}

/// Rename a finished copy to `dest`, and wait until that is on the disk too: else a power cut
/// could leave the copy under its hidden name after the source is deleted.
#[cfg(unix)]
fn give_name(part: &Path, dest: &Path) -> std::io::Result<()> {
    std::fs::rename(part, dest)?;
    // The name is an entry of the folder. One that can be written but not read can't be asked.
    let Ok(folder) = std::fs::File::open(dest.parent().unwrap_or_else(|| Path::new("."))) else { return Ok(()) };
    match sync(&folder) {
        Err(e) if cannot_flush(&e) => Ok(()),
        done => done,
    }
}

#[cfg(windows)]
fn give_name(part: &Path, dest: &Path) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{MoveFileExW, MOVEFILE_WRITE_THROUGH};
    // The full `\\?\` form of the folder: the call takes no long path in another form.
    let folder = dest.parent().unwrap_or_else(|| Path::new("."));
    let folder = std::fs::canonicalize(folder).unwrap_or_else(|_| folder.to_path_buf());
    let wide = |p: &Path| -> Vec<u16> {
        folder.join(p.file_name().unwrap_or_default()).as_os_str().encode_wide().chain(Some(0)).collect()
    };
    let (from, to) = (wide(part), wide(dest));
    // SAFETY: both are NUL-terminated and live during the call. Without MOVEFILE_REPLACE_EXISTING
    // it never replaces a file.
    if unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), MOVEFILE_WRITE_THROUGH) } != 0 {
        return Ok(());
    }
    match std::io::Error::last_os_error() {
        e if cannot_flush(&e) => std::fs::rename(part, dest),
        e => Err(e),
    }
}

/// Some shares have no flush, and say so. That is no fault of the copy.
fn cannot_flush(e: &std::io::Error) -> bool {
    #[cfg(target_os = "macos")]
    const CODES: &[i32] = &[45, 102, 22, 25]; // ENOTSUP, EOPNOTSUPP, EINVAL, ENOTTY
    #[cfg(all(unix, not(target_os = "macos")))]
    const CODES: &[i32] = &[95, 22, 25]; // EOPNOTSUPP, EINVAL, ENOTTY
    #[cfg(windows)]
    const CODES: &[i32] = &[1, 50]; // ERROR_INVALID_FUNCTION, ERROR_NOT_SUPPORTED
    e.raw_os_error().map_or(e.kind() == std::io::ErrorKind::Unsupported, |code| CODES.contains(&code))
}

fn copy_verified_with(
    src: &Path,
    dest: &Path,
    len: u64,
    copy: impl FnOnce(&Path, &Path) -> std::io::Result<u64>,
) -> std::io::Result<()> {
    let part = unfinished(dest.parent().unwrap_or_else(|| Path::new(".")));
    let done = copy(src, &part).and_then(|_| {
        if !(std::fs::metadata(&part).is_ok_and(|m| m.len() == len) && files_equal(src, &part, len)) {
            let text = "copy did not verify (size or content mismatch)";
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, text));
        }
        // std::fs::copy does not keep mtime. Best-effort: a failure here isn't fatal.
        if let Ok(meta) = std::fs::metadata(src) {
            let mt = filetime::FileTime::from_last_modification_time(&meta);
            let _ = filetime::set_file_mtime(&part, mt);
        }
        flush(&part)?;
        // A rename replaces what holds the name, and the copy may have taken minutes.
        match std::fs::symlink_metadata(dest) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => give_name(&part, dest),
            Err(e) => Err(e),
            Ok(_) => Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, "another file took this name")),
        }
    });
    if done.is_err() {
        let _ = std::fs::remove_file(&part);
    }
    done
}

/// Move `src` to `dest`, creating parent dirs, and return where the file now lives.
///
/// Never overwrites: if `dest` holds a *different* file the first free `name-N.ext`
/// is used; if it holds byte-identical content the move is already done, so only the
/// source is removed. Across filesystems (NAS, another drive) the file is copied,
/// verified byte-for-byte, and only then removed from the source.
// ponytail: free-name check then rename is not atomic; a writer racing into the same
// name in that window could still be replaced. Use renamex_np(RENAME_EXCL) if it bites.
pub fn move_file(src: &Path, dest: &Path) -> std::io::Result<PathBuf> {
    let parent = dest.parent().unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent)?;
    let len = std::fs::metadata(src)?.len();
    let base = PathBuf::from(dest.file_name().unwrap_or_default());
    let mut k = 0usize;
    let target = loop {
        let cand = if k == 0 { dest.to_path_buf() } else { parent.join(with_suffix(&base, k)) };
        match std::fs::metadata(&cand) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => break cand,
            Err(e) => return Err(e),
            Ok(_) if same_file(src, &cand) => return Ok(cand), // already where it belongs
            Ok(m) if m.len() == len && files_equal(src, &cand, len) => {
                std::fs::remove_file(src)?; // identical copy already there
                return Ok(cand);
            }
            Ok(_) => k += 1, // a different file holds this name
        }
    };
    if std::fs::rename(src, &target).is_ok() {
        return Ok(target);
    }
    copy_verified(src, &target, len)?;
    std::fs::remove_file(src)?;
    Ok(target)
}

pub(crate) fn same_file(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

/// Which disk holds `path`: paths with the same answer share their free space. `None` when it
/// can't be told.
#[cfg(unix)]
pub fn disk_of(path: &Path) -> Option<String> {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(path).ok().map(|m| m.dev().to_string())
}

#[cfg(windows)]
pub fn disk_of(path: &Path) -> Option<String> {
    use std::os::windows::ffi::OsStrExt;
    let real = std::fs::canonicalize(path).ok()?; // through links and junctions
    let wide: Vec<u16> = real.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut root = vec![0u16; wide.len() + 1];
    // SAFETY: `wide` is NUL-terminated and `root` has the length that is passed.
    let ok = unsafe {
        windows_sys::Win32::Storage::FileSystem::GetVolumePathNameW(wide.as_ptr(), root.as_mut_ptr(), root.len() as u32)
    };
    let len = root.iter().position(|c| *c == 0)?;
    (ok != 0).then(|| String::from_utf16_lossy(&root[..len]).to_lowercase())
}

/// Bytes free for the current user on the filesystem holding `path`, or `None` when
/// it can't be measured (callers then skip the space check rather than block a run).
#[cfg(unix)]
pub fn available_space(path: &Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;
    let c = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut s: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: `c` is a valid NUL-terminated path and `s` a writable statvfs.
    if unsafe { libc::statvfs(c.as_ptr(), &mut s) } != 0 {
        return None;
    }
    #[allow(clippy::unnecessary_cast)] // field widths differ between macOS and Linux
    Some(s.f_bavail as u64 * s.f_frsize as u64)
}

#[cfg(windows)]
pub fn available_space(path: &Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut free = 0u64;
    // SAFETY: `wide` is NUL-terminated; the two unused out-params may be null.
    let ok = unsafe {
        windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW(
            wide.as_ptr(),
            &mut free,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    (ok != 0).then_some(free)
}

/// `1.4 GB`-style size for messages.
pub fn fmt_bytes(n: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = n as f64;
    let mut u = 0;
    while v >= 1000.0 && u < UNITS.len() - 1 {
        v /= 1000.0;
        u += 1;
    }
    if u == 0 { format!("{n} B") } else { format!("{v:.1} {}", UNITS[u]) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(dir: &Path) -> Vec<String> {
        std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect()
    }

    #[test]
    fn a_copy_gets_its_name_in_a_deep_folder_and_never_replaces_a_file() {
        let dir = tempfile::tempdir().unwrap();
        // Longer than the 260 characters that old Windows calls take.
        let deep = std::fs::canonicalize(dir.path()).unwrap().join("d".repeat(120)).join("e".repeat(120));
        std::fs::create_dir_all(&deep).unwrap();
        let (part, dest) = (deep.join(".fileflow-part-1"), deep.join("a.arw"));
        std::fs::write(&part, b"photo").unwrap();
        give_name(&part, &dest).unwrap();
        assert_eq!((names(&deep), std::fs::read(&dest).unwrap()), (vec!["a.arw".to_string()], b"photo".to_vec()));

        #[cfg(windows)]
        {
            std::fs::write(&part, b"other").unwrap();
            assert_eq!(give_name(&part, &dest).unwrap_err().kind(), std::io::ErrorKind::AlreadyExists);
            assert_eq!(std::fs::read(&dest).unwrap(), b"photo");
        }
    }

    #[test]
    fn a_share_without_a_flush_is_no_error_and_a_broken_disk_is() {
        let fine = |code: i32| cannot_flush(&std::io::Error::from_raw_os_error(code));
        #[cfg(windows)]
        let (no_flush, broken) = ([1, 50], [5, 112, 1117]); // access denied, disk full, I/O error
        #[cfg(target_os = "macos")]
        let (no_flush, broken) = ([45, 102, 22, 25], [13, 28, 5]);
        #[cfg(all(unix, not(target_os = "macos")))]
        let (no_flush, broken) = ([95, 22, 25], [13, 28, 5]);
        assert!(no_flush.into_iter().all(fine));
        assert!(!broken.into_iter().any(fine));
    }

    #[test]
    fn a_copy_that_is_cut_off_never_has_the_real_name() {
        let (from, to) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let (src, dest) = (from.path().join("a.arw"), to.path().join("a.arw"));
        std::fs::write(&src, b"0123456789").unwrap();
        let half = |to: &Path| std::fs::write(to, b"01234");

        // The power goes out halfway: nothing after that point runs.
        let cut = std::panic::catch_unwind(|| {
            copy_verified_with(&src, &dest, 10, |_, to| {
                half(to)?;
                panic!("no power")
            })
        });
        assert!(cut.is_err());
        let left = names(to.path());
        assert_eq!(left.len(), 1);
        assert!(left[0].starts_with(OWN_FILE) && is_hidden(&to.path().join(&left[0])), "{left:?}");
        std::fs::remove_file(to.path().join(&left[0])).unwrap();

        // An error, a bad copy and a name that was taken meanwhile leave nothing behind.
        let full = |_: &Path, to: &Path| half(to).and(Err(std::io::Error::other("disk full")));
        assert!(copy_verified_with(&src, &dest, 10, full).is_err());
        assert!(copy_verified_with(&src, &dest, 10, |_, to| half(to).map(|()| 5)).is_err());
        assert!(names(to.path()).is_empty());
        let taken = |from: &Path, to: &Path| std::fs::write(&dest, b"other").and_then(|()| std::fs::copy(from, to));
        let error = copy_verified_with(&src, &dest, 10, taken).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!((names(to.path()).len(), std::fs::read(&dest).unwrap()), (1, b"other".to_vec()));

        std::fs::remove_file(&dest).unwrap();
        copy_verified(&src, &dest, 10).unwrap();
        assert_eq!(names(to.path()), ["a.arw"]);

        // A locked photo is copied too, and stays locked.
        let mut locked = std::fs::metadata(&src).unwrap().permissions();
        let unlocked = locked.clone();
        locked.set_readonly(true);
        std::fs::set_permissions(&src, locked).unwrap();
        let second = to.path().join("b.arw");
        copy_verified(&src, &second, 10).unwrap();
        assert!(std::fs::metadata(&second).unwrap().permissions().readonly());
        for file in [&src, &second] {
            std::fs::set_permissions(file, unlocked.clone()).unwrap(); // or the folder can't be removed
        }
    }
}
