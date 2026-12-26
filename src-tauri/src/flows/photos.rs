//! Folder → Apple Photos: import what landed in a watched folder.

use crate::report::{emit_activity, error_lines, notify, Counts, RunTarget};
use crate::running::{folder_lock, Running};
use crate::state::AppState;
use fileflow_core::config::{AfterImport, AlbumMode, Destination, FolderRule};
use fileflow_core::folder;
use fileflow_core::ingest::{self, DateGroup, FailedCopy};
use fileflow_core::photos;
use fileflow_core::util::{NameFilter, Stamp};
use fileflow_core::Error;
use serde::Serialize;
use std::collections::BTreeMap;
use std::path::PathBuf;
use tauri::{AppHandle, Emitter, Manager, Runtime};

#[derive(Clone, Serialize)]
struct PhotosReady {
    index: usize,
    dates: Vec<DateGroup>,
}

/// Scan a Photos rule's watch folder through its filters.
fn photos_files(rule: &FolderRule) -> Vec<PathBuf> {
    let filter = NameFilter::compile_or_deny(&rule.include, &rule.exclude);
    photos::scan_folder_deep(
        &ingest::expand(&rule.watch),
        &rule.extensions,
        &filter,
        rule.recursive,
        &folder::skip_dirs(rule),
    )
}

/// The files that a run of `rule` offers to Photos: not those that an earlier run dealt with
/// and left where they are.
pub fn files_to_import(app: &AppHandle<impl Runtime>, rule: &FolderRule) -> Vec<PathBuf> {
    // Before the scan, which takes a while: a save meanwhile may empty the memory.
    let handled = app.state::<AppState>().handled_by_photos(rule);
    let mut files = photos_files(rule);
    let found = files.len();
    files.retain(|f| !handled.get(f).is_some_and(|stamp| stamp.matches(f)));
    if files.is_empty() && found > 0 {
        emit_activity(app, "photos", &format!("nothing new: {found} file(s) were already offered to Photos"));
    }
    files
}

/// Photos-flow entry point: prompt for names if configured, otherwise import now.
pub fn run_photos_flow(app: &AppHandle<impl Runtime>, index: usize, rule: &FolderRule) {
    let Destination::Photos { album_mode, prompt_name, .. } = &rule.target else {
        return;
    };
    let files = files_to_import(app, rule);
    if files.is_empty() {
        return;
    }
    // By-date album with a name prompt → hand the dates to the UI naming form.
    if *album_mode == AlbumMode::Template && *prompt_name {
        let dates = ingest::date_groups(&files);
        if dates.is_empty() {
            return;
        }
        let _ = app.emit("photos-ready", PhotosReady { index, dates });
        crate::show_main(app);
        return;
    }
    import_files(app, rule, &files, &BTreeMap::new(), photos::run_osascript);
}

/// Start the import of the watched folder at `index` with a date→name map (the confirmed
/// naming form), unless the rule already runs.
pub fn start_named_import<R: Runtime>(
    app: &AppHandle<R>,
    index: usize,
    names: BTreeMap<String, String>,
) -> Result<(), String> {
    let rule = app.state::<AppState>().snapshot().folders.get(index).cloned().ok_or("this rule no longer exists")?;
    let running = Running::now(app, folder_lock(&rule))?;
    let app = app.clone();
    std::thread::spawn(move || {
        let _running = running;
        let files = files_to_import(&app, &rule);
        if !files.is_empty() {
            import_files(&app, &rule, &files, &names, photos::run_osascript);
        }
    });
    Ok(())
}

/// Import `files`, then delete or archive the ones that Photos confirmed. A file that is in
/// doubt stays where it is. `run` runs a script in Photos (the tests answer for it).
pub fn import_files(
    app: &AppHandle<impl Runtime>,
    rule: &FolderRule,
    files: &[PathBuf],
    names: &BTreeMap<String, String>,
    run_script: impl FnMut(&str) -> Result<String, Error>,
) {
    let Destination::Photos {
        album_mode,
        photos_album,
        skip_duplicates,
        after_import,
        archive_folder,
        ..
    } = &rule.target
    else {
        return;
    };
    let target = match album_mode {
        AlbumMode::Library => photos::AlbumTarget::Library,
        AlbumMode::Fixed => photos::AlbumTarget::Fixed(photos_album.clone()),
        AlbumMode::Template => photos::AlbumTarget::Template {
            template: photos_album.clone(),
            names: names.clone(),
        },
    };
    let run = RunTarget::folder(rule);
    // What each file is now: one that changes during the import is not the one Photos took.
    let before: Vec<_> = files.iter().filter_map(|f| Some((f, Stamp::of(f).ok()?))).collect();
    match photos::import_to_photos(files, &target, *skip_duplicates, run_script) {
        Ok(rep) => {
            let (ok, skipped, failed) = (rep.imported.len(), rep.unconfirmed.len(), rep.failed.len());
            let mut msg = format!("imported {ok} file(s) → {}", rep.album);
            if skipped > 0 {
                msg += &format!(", {skipped} not confirmed by Photos and left in place");
            }
            if failed > 0 {
                msg += &format!(", {failed} failed");
            }
            // Not to be offered again: the duplicates, and the files that the rule leaves in place.
            let left_out = rep.left_out.iter().filter(|_| *skip_duplicates);
            let left = rep.imported.iter().filter(|_| *after_import == AfterImport::Leave);
            let stamp_of = |f: &PathBuf| before.iter().find(|(b, _)| *b == f).map(|(_, stamp)| (f.clone(), *stamp));
            let remembered = left_out.clone().chain(left).filter_map(stamp_of).collect();
            if let Err(e) = app.state::<AppState>().remember_photos(rule, remembered) {
                emit_activity(app, "photos", &format!("the list of handled files could not be saved: {e}"));
            }
            let text = "left out by Photos, not offered again until it changes";
            for line in error_lines(left_out.map(|f| (f.as_path(), text))) {
                emit_activity(app, "photos", &line);
            }
            let bytes = rep.imported.iter().filter_map(|f| std::fs::metadata(f).ok()).map(|m| m.len()).sum();
            let archive = ingest::expand(archive_folder);
            let same = |f: &PathBuf| before.iter().any(|(b, stamp)| *b == f && stamp.matches(f));
            let (safe, changed): (Vec<PathBuf>, Vec<PathBuf>) = rep.imported.iter().cloned().partition(same);
            let mut kept = photos::after_import(&safe, *after_import, &archive);
            if *after_import != AfterImport::Leave {
                let error = "changed during the import";
                kept.extend(changed.into_iter().map(|src| FailedCopy { src, error: error.into() }));
            }
            if !kept.is_empty() {
                msg += &format!(", {} imported but not cleaned up", kept.len());
            }
            notify(app, failed > 0 || !kept.is_empty(), "FileFlow — Photos", &msg);
            emit_activity(app, "photos", &msg);
            let kept: Vec<_> = kept.iter().map(|f| (f.src.as_path(), format!("imported, but not cleaned up: {}", f.error))).collect();
            for line in error_lines(kept.iter().map(|(f, e)| (*f, e.as_str()))) {
                emit_activity(app, "photos", &line);
            }
            let failures = rep.failed.iter().map(|(f, e)| (f.as_path(), e.as_str()));
            let errors = error_lines(failures.chain(kept.iter().map(|(f, e)| (*f, e.as_str()))));
            run.finished(app, Counts { ok, skipped, failed, bytes }, errors, msg);
        }
        Err(Error::PhotosNotAuthorized) => {
            notify(
                app,
                true,
                "FileFlow — Photos not authorized",
                "Grant access in System Settings ▸ Privacy & Security ▸ Automation.",
            );
            emit_activity(app, "photos", "not authorized (Automation)");
            run.failed(app, files.len(), "Photos not authorized (Automation)".into());
        }
        Err(e) => {
            notify(app, true, "FileFlow — Photos import failed", &e.to_string());
            emit_activity(app, "photos", &format!("error: {e}"));
            run.failed(app, files.len(), e.to_string());
        }
    }
}
