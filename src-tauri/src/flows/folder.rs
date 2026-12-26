//! Folder → folder: move what landed in a watched folder, and undo the last move.

use crate::report::{emit_activity, emit_progress, error_lines, folder_key, notify, Counts, RunTarget};
use crate::running::{folder_lock, Running};
use crate::state::AppState;
use fileflow_core::config::FolderRule;
use fileflow_core::folder::{self, Moved};
use fileflow_core::util::Stamp;
use std::collections::HashSet;
use std::path::Path;
use tauri::{AppHandle, Manager, Runtime};

/// Move the watched folder's contents into its dated destination.
pub fn run_folder_move(app: &AppHandle<impl Runtime>, rule: &FolderRule) {
    let run = RunTarget::folder(rule);
    let ignored = app.state::<AppState>().ignored(rule);
    match folder::run_folder_move(rule, &ignored, |done, total| emit_progress(app, "folder", &run.label, done, total)) {
        Ok(report) => {
            let (moved, failed) = (report.moved.len(), report.failed.len());
            if moved == 0 && failed == 0 {
                return;
            }
            let msg = format!("{}: moved {moved} file(s), {failed} failed → {}", run.label, run.dest);
            notify(app, failed > 0, "FileFlow — Folder move", &msg);
            emit_activity(app, "folder", &msg);
            if moved > 0 {
                app.state::<AppState>().set_undo(&run.rule_key, report.moved.clone());
            }
            let errors = error_lines(report.failed.iter().map(|f| (f.src.as_path(), f.error.as_str())));
            let counts = Counts { ok: moved, skipped: 0, failed, bytes: report.bytes };
            run.finished(app, counts, errors, msg);
        }
        Err(e) => {
            notify(app, true, "FileFlow — destination unavailable", &e.to_string());
            emit_activity(app, "folder", &format!("{}: {e}", run.label));
            run.failed(app, 0, e.to_string());
        }
    }
}

/// Revert a folder rule's last move: files go back to the watch folder and are added to
/// the ignore set first, so the watcher doesn't immediately move them out again.
pub fn undo_last(app: &AppHandle<impl Runtime>, rule_key: &str) -> Result<String, String> {
    let st = app.state::<AppState>();
    let rule = st.snapshot().folders.into_iter().find(|r| folder_key(r) == rule_key);
    let _running = Running::now(app, rule.as_ref().map_or_else(|| rule_key.to_string(), folder_lock))?;
    let moves = st.last_move(rule_key).ok_or("there is no move to undo for this rule")?;
    // What each file is now is what it will be once it is back: a move keeps size and date.
    st.add_ignored(moves.iter().filter_map(|m| Some((m.src.clone(), Stamp::of(&m.dest).ok()?))));
    let rep = folder::undo_moves(&moves);
    st.add_ignored(rep.moved.iter().filter_map(|m| Some((m.dest.clone(), Stamp::of(&m.dest).ok()?)))); // de-collided names, if any
    // A file that failed stays undoable (its disk may be away), unless it is gone for good.
    let gone = |m: &Moved| !m.dest.exists() && m.dest.parent().is_some_and(Path::is_dir);
    let failed: HashSet<_> = rep.failed.iter().map(|f| &f.src).collect();
    st.finish_undo(rule_key, moves.into_iter().filter(|m| failed.contains(&m.dest) && !gone(m)).collect());
    let msg = format!("undo: put back {} file(s), {} could not be", rep.moved.len(), rep.failed.len());
    emit_activity(app, "folder", &msg);
    Ok(msg)
}
