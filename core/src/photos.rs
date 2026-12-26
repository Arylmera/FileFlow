//! Apple Photos import via `osascript`. (PhotoKit Swift sidecar is a future upgrade, §14.)

use crate::config::AfterImport;
use crate::ingest::{canon, FailedCopy};
use crate::util::{ext_matches, is_hidden, move_file, NameFilter};
use crate::{layout, Error, Result};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
#[cfg(target_os = "macos")]
use std::process::Command;
use std::time::Duration;

/// Ignore files touched within this window — they're likely still being written.
const QUIET_FOR: Duration = Duration::from_secs(2);
/// Re-stat each candidate after this pause; a size change means it's still growing.
const SETTLE_RECHECK: Duration = Duration::from_millis(1200);

/// `Some(size)` if `p` looks idle *right now* — not touched within [`QUIET_FOR`] (a mtime
/// we can't read, or one in the future, also can't mean "written just now"). `None` if it
/// was touched recently or can't be stat'd, so we skip it this pass and retry on the next
/// watcher fire — never importing a file we can't measure.
fn quiet_len(p: &Path) -> Option<u64> {
    let m = std::fs::metadata(p).ok()?;
    match m.modified().ok().and_then(|t| t.elapsed().ok()) {
        Some(age) if age < QUIET_FOR => None,
        _ => Some(m.len()),
    }
}

/// List top-level files in an export folder that match `extensions` and pass `filter`
/// (the regex whitelist/blacklist), non-recursive.
/// Subdirectories (e.g. an `_imported` archive) are skipped by design.
///
/// A file is returned only once it looks finished: quiet for ~2s AND its size is unchanged
/// across a short re-stat. The size re-check is what makes this safe for large files
/// (>100MB) whose write can pause for >2s mid-transfer — a still-growing file is skipped
/// and picked up whole on the next watcher fire, so a half-written file is never imported.
// ponytail: mtime-quiet + size-stable; a write that stalls for the entire re-check window
// mid-file could still slip through. Add a writer marker (e.g. a `.part` rename) only if so.
pub fn scan_folder(folder: &Path, extensions: &[String], filter: &NameFilter) -> Vec<PathBuf> {
    scan_folder_deep(folder, extensions, filter, false, &[])
}

/// [`scan_folder`], optionally descending into subfolders. Hidden folders and anything
/// under `skip` (the rule's destination/archive) are never entered.
pub fn scan_folder_deep(
    folder: &Path,
    extensions: &[String],
    filter: &NameFilter,
    recursive: bool,
    skip: &[PathBuf],
) -> Vec<PathBuf> {
    // A destination that holds the whole watch folder is no reason to skip its subfolders.
    let real = canon(folder);
    let around = |s: &PathBuf| real != *s && real.starts_with(s);
    let skip: Vec<PathBuf> = skip.iter().map(|p| canon(p)).filter(|s| !around(s)).collect();
    let walker = walkdir::WalkDir::new(folder)
        .min_depth(1)
        .max_depth(if recursive { usize::MAX } else { 1 })
        .into_iter()
        .filter_entry(|e| {
            !(e.file_type().is_dir()
                && (is_hidden(e.path())
                    || std::fs::canonicalize(e.path()).is_ok_and(|c| skip.iter().any(|s| c.starts_with(s)))))
        });
    let mut candidates: Vec<(PathBuf, u64)> = Vec::new();
    for e in walker.flatten() {
        let p = e.path();
        if e.file_type().is_file() && !is_hidden(p) && ext_matches(p, extensions) && filter.accepts(p) {
            if let Some(len) = quiet_len(p) {
                candidates.push((p.to_path_buf(), len));
            }
        }
    }
    if candidates.is_empty() {
        return Vec::new();
    }
    // Let any in-flight write advance, then keep only files whose size held steady.
    std::thread::sleep(SETTLE_RECHECK);
    let mut out: Vec<PathBuf> = candidates
        .into_iter()
        .filter(|(p, len)| std::fs::metadata(p).map(|m| m.len()).ok() == Some(*len))
        .map(|(p, _)| p)
        .collect();
    out.sort();
    out
}

/// What Photos did with each file. Only `imported` is safe to delete or archive.
#[derive(Debug, Default)]
pub struct PhotosReport {
    /// Photos returned a new item for the file.
    pub imported: Vec<PathBuf>,
    /// Photos returned nothing for the file: a duplicate that it left out, or no answer.
    pub unconfirmed: Vec<PathBuf>,
    /// The ones of `unconfirmed` for which Photos did answer. When it looks for duplicates,
    /// these are the duplicates.
    pub left_out: Vec<PathBuf>,
    pub failed: Vec<(PathBuf, String)>,
    pub album: String,
}

/// Escape a string for embedding in an AppleScript double-quoted literal.
fn escape(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

/// Build the AppleScript that imports `files` into Photos, one file per `import`, so each
/// answer belongs to one file. It returns a line per file: `n ok`, `n none` when Photos
/// gave no item, or `n error <code> <text>` (see [`read_answers`]).
///
/// Photos' `skip check duplicates` skips the *check*: `true` imports everything, so it is the
/// opposite of our `skip_duplicates`. `album: None` imports into the library only (no album);
/// `Some(name)` ensures that album exists and imports into it.
pub fn build_import_script(files: &[PathBuf], album: Option<&str>, skip_duplicates: bool) -> String {
    let file_list = files
        .iter()
        .map(|p| format!("POSIX file \"{}\"", escape(&p.to_string_lossy())))
        .collect::<Vec<_>>()
        .join(", ");
    let (prepare, into) = match album.map(escape) {
        Some(album) => (
            format!(
                r#"
  if not (exists album "{album}") then
    make new album named "{album}"
  end if
  set theAlbum to album "{album}""#
            ),
            " into theAlbum",
        ),
        None => (String::new(), ""),
    };
    format!(
        r#"set theFiles to {{{file_list}}}
set theAnswers to ""
tell application "Photos"{prepare}
  repeat with n from 1 to count of theFiles
    try
      set theItems to {{}}
      with timeout of {IMPORT_SECONDS} seconds
        set theItems to import {{item n of theFiles}}{into} skip check duplicates {skip}
      end timeout
      if (count of theItems) > 0 then
        set theAnswers to theAnswers & n & " ok" & linefeed
      else
        set theAnswers to theAnswers & n & " none" & linefeed
      end if
    on error errorText number errorCode
      if errorCode is {NOT_AUTHORIZED} then error errorText number errorCode
      set theAnswers to theAnswers & n & " error " & errorCode & " " & errorText & linefeed
    end try
  end repeat
end tell
return theAnswers"#,
        skip = !skip_duplicates,
    )
}

/// How long Photos may take for one file. AppleScript itself gives up after 2 minutes, which a
/// long video, or a question that Photos asks about a duplicate, can take.
const IMPORT_SECONDS: u32 = 1800;
/// AppleScript's error when the user did not let FileFlow control Photos.
const NOT_AUTHORIZED: i32 = -1743;
/// AppleScript's errors when a command gives no result at all: no item, and no failure.
const NO_RESULT: [&str; 2] = ["-2753", "-2763"];

/// Sort `files` into `report` by the answers of the script. A file without a clear `ok` is
/// never counted as imported.
fn read_answers(files: &[PathBuf], answers: &str, report: &mut PhotosReport) {
    let by_number: BTreeMap<usize, &str> = answers
        .lines()
        .filter_map(|l| l.trim().split_once(' '))
        .filter_map(|(n, answer)| Some((n.parse().ok()?, answer)))
        .collect();
    for (i, file) in files.iter().enumerate() {
        let answer = by_number.get(&(i + 1)).copied().unwrap_or("");
        match answer.strip_prefix("error ") {
            _ if answer == "ok" => report.imported.push(file.clone()),
            Some(e) if !NO_RESULT.iter().any(|code| e.starts_with(code)) => {
                report.failed.push((file.clone(), e.to_string()));
            }
            no_result => {
                report.unconfirmed.push(file.clone());
                if no_result.is_some() || answer == "none" {
                    report.left_out.push(file.clone());
                }
            }
        }
    }
}

/// Where imported files should land in Photos.
pub enum AlbumTarget {
    /// The library only — no album.
    Library,
    /// One fixed album.
    Fixed(String),
    /// Album name(s) rendered from a date template, grouped by each file's capture date.
    /// `names` maps `YYYY-MM-DD` → the `{name}` token (empty when not prompted).
    Template {
        template: String,
        names: BTreeMap<String, String>,
    },
}

/// Group files by the album name a date template renders for each file's capture date.
/// Mirrors the card folder rules: {year}/{date}, with {name} from the `names` map.
pub fn album_groups(
    files: &[PathBuf],
    template: &str,
    names: &BTreeMap<String, String>,
) -> BTreeMap<String, Vec<PathBuf>> {
    let mut groups: BTreeMap<String, Vec<PathBuf>> = BTreeMap::new();
    for f in files {
        let album = match layout::capture_of(f) {
            Some(cap) => {
                let name = names.get(&cap.date).cloned().unwrap_or_default();
                layout::render_cap(template, &cap, &name)
            }
            None => template.to_string(),
        };
        let album = if album.is_empty() { "Imported".to_string() } else { album };
        groups.entry(album).or_default().push(f.clone());
    }
    groups
}

/// Run a script and return what it prints. Apple Photos only exists on macOS; elsewhere an
/// import fails loudly so a Photos rule can never silently strand files.
#[cfg(not(target_os = "macos"))]
pub fn run_osascript(_script: &str) -> Result<String> {
    Err(Error::PhotosUnsupported)
}

#[cfg(target_os = "macos")]
pub fn run_osascript(script: &str) -> Result<String> {
    let out = Command::new("osascript").arg("-e").arg(script).output()?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        if stderr.contains(&NOT_AUTHORIZED.to_string()) || stderr.to_lowercase().contains("not authorized") {
            return Err(Error::PhotosNotAuthorized);
        }
        return Err(Error::Osascript(stderr.trim().to_string()));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Import `files` into Photos per `target`, creating albums as needed. `run` runs a script
/// and returns its answer ([`run_osascript`]; the tests play Photos themselves).
///
/// An album that fails takes only its own files with it: the report keeps what the others
/// imported. It is an error only when no file got an answer.
pub fn import_to_photos(
    files: &[PathBuf],
    target: &AlbumTarget,
    skip_duplicates: bool,
    mut run: impl FnMut(&str) -> Result<String>,
) -> Result<PhotosReport> {
    let mut report = PhotosReport::default();
    if files.is_empty() {
        return Ok(report);
    }
    let mut error = None;
    let mut import = |files: &[PathBuf], album: Option<&str>| {
        // Without the permission no album can work: don't ask Photos again for each one.
        let answers = match &error {
            Some(e @ Error::PhotosNotAuthorized) => Err(e.to_string()),
            _ => run(&build_import_script(files, album, skip_duplicates)).map_err(|e| {
                let text = e.to_string();
                error = Some(e);
                text
            }),
        };
        match answers {
            Ok(answers) => read_answers(files, &answers, &mut report),
            Err(e) => report.failed.extend(files.iter().map(|f| (f.clone(), e.clone()))),
        }
    };
    let album = match target {
        AlbumTarget::Library => {
            import(files, None);
            "library".to_string()
        }
        AlbumTarget::Fixed(name) => {
            import(files, Some(name));
            name.clone()
        }
        AlbumTarget::Template { template, names } => {
            let groups = album_groups(files, template, names);
            let albums: Vec<String> = groups.keys().cloned().collect();
            for (album, group) in &groups {
                import(group, Some(album));
            }
            format!("{} album(s): {}", albums.len(), albums.join(", "))
        }
    };
    report.album = album;
    match error {
        Some(e) if report.imported.is_empty() && report.unconfirmed.is_empty() => Err(e),
        _ => Ok(report),
    }
}

/// Apply the post-import policy to source files. Give it only files that Photos confirmed
/// ([`PhotosReport::imported`]). A file that can't be moved or deleted doesn't stop the
/// others; the list says which ones stayed, and why.
pub fn after_import(files: &[PathBuf], action: AfterImport, archive_dir: &Path) -> Vec<FailedCopy> {
    let handle = |f: &PathBuf| match (action, f.file_name()) {
        (AfterImport::Delete, _) => std::fs::remove_file(f),
        (AfterImport::Archive, Some(name)) => move_file(f, &archive_dir.join(name)).map(drop),
        (AfterImport::Leave | AfterImport::Archive, _) => Ok(()),
    };
    files
        .iter()
        .filter_map(|f| Some(FailedCopy { src: f.clone(), error: handle(f).err()?.to_string() }))
        .collect()
}
