//! What a flow tells the user: progress, activity log, notifications, and run records.

use crate::state::{ActivityEntry, AppState, RunRecord};
use fileflow_core::config::{CardRule, Destination, FolderRule, NotifyLevel};
use serde::Serialize;
use std::path::Path;
use std::time::Instant;
use tauri::{AppHandle, Emitter, Manager, Runtime};
use tauri_plugin_notification::NotificationExt;

/// Per-file failures kept on a run record — enough to act on, small enough to persist.
pub const MAX_ERRORS: usize = 50;

/// `name: error` lines for a run record, capped at [`MAX_ERRORS`].
pub fn error_lines<'a>(items: impl Iterator<Item = (&'a Path, &'a str)>) -> Vec<String> {
    items
        .take(MAX_ERRORS)
        .map(|(p, e)| format!("{}: {e}", p.file_name().map(|n| n.to_string_lossy()).unwrap_or_default()))
        .collect()
}

/// Per-file progress for the copy (drive) and move (folder) flows.
#[derive(Clone, Serialize)]
struct Progress {
    flow: &'static str,
    label: String,
    done: usize,
    total: usize,
}

/// Emit a `progress` event. (ponytail: one event per file; add throttling only if a
/// huge card visibly floods the UI.)
pub fn emit_progress(app: &AppHandle<impl Runtime>, flow: &'static str, label: &str, done: usize, total: usize) {
    let _ = app.emit("progress", Progress { flow, label: label.to_string(), done, total });
}

pub fn emit_activity(app: &AppHandle<impl Runtime>, flow: &str, message: &str) {
    tracing::info!(flow, "{message}");
    let entry = ActivityEntry {
        flow: flow.to_string(),
        message: message.to_string(),
        ts: chrono::Local::now().format("%H:%M:%S").to_string(),
    };
    app.state::<AppState>().push_activity(entry.clone());
    let _ = app.emit("activity", entry);
}

/// Show a system notification if the user's level allows it (`is_error` = a failure or
/// something that needs them).
pub fn notify(app: &AppHandle<impl Runtime>, is_error: bool, title: &str, body: &str) {
    let show = match app.state::<AppState>().snapshot().app.notify {
        NotifyLevel::All => true,
        NotifyLevel::Errors => is_error,
        NotifyLevel::Off => false,
    };
    if show {
        let _ = app.notification().builder().title(title).body(body).show();
    }
}

/// What a run did, in files, and the bytes it wrote.
#[derive(Clone, Copy, Default)]
pub struct Counts {
    pub ok: usize,
    pub skipped: usize,
    pub failed: usize,
    pub bytes: u64,
}

/// The key of a drive rule in the run history and the list of current runs.
pub fn card_key(uuid: &str) -> String {
    format!("card:{uuid}")
}

/// The key of a folder rule in the run history, the undo store and the list of current runs.
pub fn folder_key(rule: &FolderRule) -> String {
    format!("folder:{}", rule.watch)
}

/// The rule a run belongs to — the fields every [`RunRecord`] for one rule shares.
pub struct RunTarget {
    flow: &'static str,
    pub rule_key: String, // joins a run back to its rule in the Flow map
    pub label: String,
    source: String,
    pub dest: String,
    start: Instant,
}

impl RunTarget {
    pub fn card(rule: &CardRule) -> Self {
        RunTarget {
            flow: "drive",
            rule_key: card_key(&rule.uuid),
            label: rule.label.clone(),
            source: rule.sources.join(", "),
            dest: rule.dest.clone(),
            start: Instant::now(),
        }
    }

    pub fn folder(rule: &FolderRule) -> Self {
        let (flow, dest) = match &rule.target {
            Destination::Folder { dest, .. } => ("folder", dest.clone()),
            Destination::Photos { .. } => ("photos", "Apple Photos".to_string()),
        };
        let label = if rule.label.is_empty() { "Folder".to_string() } else { rule.label.clone() };
        RunTarget {
            flow,
            rule_key: folder_key(rule),
            label,
            source: rule.watch.clone(),
            dest,
            start: Instant::now(),
        }
    }

    /// Record a run that went through. Status: `ok` when nothing failed, `failed` when
    /// nothing got through, else `partial`. A no-op re-scan (nothing done, nothing failed)
    /// isn't recorded: it would reset the lane's "last run" time while the count stays
    /// cumulative, so a no-op re-import would read as "44 files imported · just now".
    pub fn finished(&self, app: &AppHandle<impl Runtime>, counts: Counts, errors: Vec<String>, detail: String) {
        if counts.ok == 0 && counts.failed == 0 {
            return;
        }
        let status = match (counts.ok + counts.skipped, counts.failed) {
            (_, 0) => "ok",
            (0, _) => "failed",
            _ => "partial",
        };
        self.record(app, counts, status, errors, detail);
    }

    /// Record a run that couldn't complete (destination unavailable, Photos refused).
    /// Always recorded, so the Flow map flags the rule as needing attention.
    pub fn failed(&self, app: &AppHandle<impl Runtime>, failed: usize, detail: String) {
        self.record(app, Counts { failed, ..Default::default() }, "failed", Vec::new(), detail);
    }

    /// Persist the run and emit a `run` event so an open Flow map refreshes live.
    fn record(
        &self,
        app: &AppHandle<impl Runtime>,
        counts: Counts,
        status: &str,
        errors: Vec<String>,
        detail: String,
    ) {
        let rec = RunRecord {
            ts: chrono::Local::now().to_rfc3339(),
            flow: self.flow.to_string(),
            rule_key: self.rule_key.clone(),
            label: self.label.clone(),
            source: self.source.clone(),
            dest: self.dest.clone(),
            ok: counts.ok,
            skipped: counts.skipped,
            failed: counts.failed,
            status: status.to_string(),
            detail,
            bytes: counts.bytes,
            duration_ms: self.start.elapsed().as_millis() as u64,
            errors,
        };
        app.state::<AppState>().push_run(rec.clone());
        let _ = app.emit("run", rec);
    }
}
