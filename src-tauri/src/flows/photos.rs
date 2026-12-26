//! Folder → Apple Photos: import what landed in a watched folder.

use crate::report::{emit_activity, folder_key, notify, Counts, RunTarget};
use crate::running::Running;
use crate::state::AppState;
use fileflow_core::config::{AlbumMode, Destination, FolderRule};
use fileflow_core::folder;
use fileflow_core::ingest::{self, DateGroup};
use fileflow_core::photos;
use fileflow_core::util::NameFilter;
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

/// Photos-flow entry point: prompt for names if configured, otherwise import now.
pub fn run_photos_flow(app: &AppHandle<impl Runtime>, index: usize, rule: &FolderRule) {
    let Destination::Photos { album_mode, prompt_name, .. } = &rule.target else {
        return;
    };
    let files = photos_files(rule);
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
    do_photos_import(app, rule, &files, &BTreeMap::new());
}

/// Start the import of the watched folder at `index` with a date→name map (the confirmed
/// naming form), unless the rule already runs.
pub fn start_named_import<R: Runtime>(
    app: &AppHandle<R>,
    index: usize,
    names: BTreeMap<String, String>,
) -> Result<(), String> {
    let rule = app.state::<AppState>().snapshot().folders.get(index).cloned().ok_or("this rule no longer exists")?;
    let running = Running::now(app, folder_key(&rule))?;
    let app = app.clone();
    std::thread::spawn(move || {
        let _running = running;
        let files = photos_files(&rule);
        if !files.is_empty() {
            do_photos_import(&app, &rule, &files, &names);
        }
    });
    Ok(())
}

fn do_photos_import(
    app: &AppHandle<impl Runtime>,
    rule: &FolderRule,
    files: &[PathBuf],
    names: &BTreeMap<String, String>,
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
    match photos::import_to_photos(files, &target, *skip_duplicates) {
        Ok(rep) => {
            let msg = format!("imported {} file(s) → {}", rep.imported, rep.album);
            notify(app, false, "FileFlow — Photos", &msg);
            emit_activity(app, "photos", &msg);
            let bytes = files.iter().filter_map(|f| std::fs::metadata(f).ok()).map(|m| m.len()).sum();
            run.finished(app, Counts { ok: rep.imported, bytes, ..Default::default() }, Vec::new(), msg);
            let archive = ingest::expand(archive_folder);
            if let Err(e) = photos::after_import(files, *after_import, &archive) {
                emit_activity(app, "photos", &format!("after-import error: {e}"));
            }
        }
        Err(fileflow_core::Error::PhotosNotAuthorized) => {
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
