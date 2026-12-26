//! Drive → folder: copy and verify a recognised drive, then erase and eject it as the
//! rule says.

use crate::report::{card_key, emit_activity, emit_progress, error_lines, notify, Counts, RunTarget};
use crate::running::Running;
use crate::schedule::auto_allowed;
use crate::state::{AppState, PendingDrive};
use crate::volume;
use fileflow_core::config::{CardRule, CleanupPolicy, EjectPolicy};
use fileflow_core::ingest::{self, DateGroup, FailedCopy, IngestReport};
use serde::Serialize;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tauri::{AppHandle, Emitter, Manager, Runtime};

#[derive(Clone, Serialize)]
struct CardReady {
    uuid: String,
    label: String,
    volume_root: PathBuf,
    dates: Vec<DateGroup>,
}

pub fn handle_volume(app: &AppHandle<impl Runtime>, volume_root: &Path) {
    let Some(uuid) = volume::volume_uuid(volume_root) else {
        return;
    };
    let rule = || app.state::<AppState>().snapshot().card(&uuid).cloned();
    if rule().is_none() {
        return; // unknown volume — ignore silently
    }
    let running = Running::wait(app, run_key(&uuid));
    // Only now: during the wait the rule or the drive at that place may have changed.
    let Some(rule) = rule().filter(|_| volume::is_volume(volume_root, &uuid)) else { return };
    if !auto_allowed(app) {
        return;
    }

    // Pre-flight the destination before reading anything off the card.
    let dest = match ingest::resolve_dest(&rule, volume_root) {
        Ok(d) => d,
        Err(e) => {
            notify(app, true, "FileFlow — destination unavailable", &e.to_string());
            emit_activity(app, "drive", &format!("{}: {e}", rule.label));
            RunTarget::card(&rule).failed(app, 0, e.to_string());
            return;
        }
    };

    // Settle: a card's source folder can appear slightly after the mount event.
    let mut found = false;
    for _ in 0..5 {
        found = ingest::has_dated_files(&rule, volume_root);
        if found {
            break;
        }
        std::thread::sleep(Duration::from_secs(1));
    }
    if !found {
        // Distinguish "empty card" from "macOS blocked us reading the card".
        // (Full Disk Access is a macOS-only concept; Windows reads cards directly.)
        #[cfg(target_os = "macos")]
        if fda_blocked(volume_root) {
            notify(
                app,
                true,
                "FileFlow — Full Disk Access needed",
                "Grant access in System Settings ▸ Privacy & Security ▸ Full Disk Access, then reconnect the drive.",
            );
            emit_activity(app, "drive", "blocked: needs Full Disk Access");
        }
        return;
    }

    if rule.prompt_name {
        // Naming is the UI's job: hand it the dates and bring the window forward.
        let _ = app.emit(
            "card-ready",
            CardReady {
                uuid,
                label: rule.label.clone(),
                volume_root: volume_root.to_path_buf(),
                dates: ingest::scan_dates(&rule, volume_root),
            },
        );
        crate::show_main(app);
        return;
    }

    run_card_ingest(app, &rule, volume_root, &BTreeMap::new(), &dest, &running);
}

/// The key that a run of this drive's rule holds. Two spellings of one ID are one drive.
pub fn run_key(uuid: &str) -> String {
    card_key(&uuid.to_lowercase())
}

/// Heuristic: a `PermissionDenied` reading the card root or its DCIM folder means
/// macOS is withholding Full Disk Access, not that the card is empty.
#[cfg(target_os = "macos")]
fn fda_blocked(volume_root: &Path) -> bool {
    [volume_root.to_path_buf(), volume_root.join("DCIM")]
        .iter()
        .any(|p| {
            std::fs::read_dir(p)
                .err()
                .map(|e| e.kind() == std::io::ErrorKind::PermissionDenied)
                .unwrap_or(false)
        })
}

/// Copy + verify, then cleanup/eject per policy. Public so `run_ingest_now` can call it
/// once the UI has collected per-date names. The caller proves that it alone runs the rule.
pub fn run_card_ingest<R: Runtime>(
    app: &AppHandle<R>,
    rule: &CardRule,
    volume_root: &Path,
    names: &BTreeMap<String, String>,
    dest: &Path,
    running: &Running<R>,
) {
    debug_assert!(running.is_for(&run_key(&rule.uuid)));
    let run = RunTarget::card(rule);
    let (plan, backup_plan) = ingest::plan_with_backup(rule, volume_root, names, dest);
    // Nothing is copied unless everything fits — a half-copied card is worse than none.
    if let Err(e) = ingest::check_space(&[plan.as_slice(), backup_plan.as_slice()].concat()) {
        notify(app, true, &format!("FileFlow — {}", rule.label), &e.to_string());
        emit_activity(app, "drive", &format!("{}: {e}", rule.label));
        run.failed(app, plan.len(), e.to_string());
        return;
    }
    let mut report = ingest::run_ingest(&plan, |done, total| {
        emit_progress(app, "drive", &rule.label, done, total)
    });
    if !backup_plan.is_empty() {
        let label = format!("{} (backup)", rule.label);
        let b = ingest::run_ingest(&backup_plan, |done, total| emit_progress(app, "drive", &label, done, total));
        // A backup failure counts like any other: it blocks the erase (all-or-nothing
        // now means "verified in *both* places").
        report.failed.extend(b.failed);
        report.bytes += b.bytes;
    }
    let (c, s, f) = (report.copied.len(), report.skipped.len(), report.failed.len());
    let backup = if backup_plan.is_empty() { String::new() } else { format!(" + {}", rule.backup_dest) };
    let summary = format!("{c} copied, {s} skipped, {f} failed → {}{backup}", rule.dest);
    notify(app, f > 0, &format!("FileFlow — {}", rule.label), &summary);
    emit_activity(app, "drive", &summary);
    let errors = error_lines(report.failed.iter().map(|x| (x.src.as_path(), x.error.as_str())));
    let counts = Counts { ok: c, skipped: s, failed: f, bytes: report.bytes };
    run.finished(app, counts, errors, summary);

    if !report.is_clean() {
        // All-or-nothing: any failure aborts both cleanup and eject. Card untouched.
        return;
    }

    if rule.cleanup == CleanupPolicy::Always {
        erase_drive(app, &report);
    }

    let ask_erase = rule.cleanup == CleanupPolicy::Ask;
    let ask_eject = rule.eject == EjectPolicy::Ask;
    if ask_erase || ask_eject {
        // Park the verified import and ask; `finish_drive` acts on the answer.
        let pending = PendingDrive { rule: rule.clone(), volume_root: volume_root.to_path_buf(), report };
        ask(app, pending, ask_erase, String::new());
        return;
    }

    if rule.eject == EjectPolicy::Always {
        let _ = eject_drive(app, volume_root); // it told the user already
    }
}

/// Event payload: a drive imported cleanly and its rule says "ask first" to erase and/or eject.
#[derive(Clone, Serialize)]
struct DrivePending {
    uuid: String,
    label: String,
    files: usize, // sources an erase would remove (copied + already present)
    ask_erase: bool,
    ask_eject: bool,
    problem: String, // why the question is asked again; blank the first time
}

/// Park a verified import and ask the user what to do with the drive.
fn ask(app: &AppHandle<impl Runtime>, p: PendingDrive, ask_erase: bool, problem: String) {
    let question = DrivePending {
        uuid: p.rule.uuid.clone(),
        label: p.rule.label.clone(),
        files: p.report.deletable_sources().count(),
        ask_erase,
        ask_eject: p.rule.eject == EjectPolicy::Ask,
        problem,
    };
    app.state::<AppState>().pending.lock().unwrap().insert(p.rule.uuid.to_lowercase(), p);
    let _ = app.emit("drive-pending", question);
    crate::show_main(app);
}

/// Apply the user's answer to a pending drive. Validates synchronously (so the UI can
/// report a problem), then erases/ejects on a worker thread.
///
/// Answers only count for the questions the rule asked: `erase` is ignored unless the
/// rule's cleanup is "ask", and an "always" eject still happens whatever `eject` says.
/// Before touching the volume we re-check its UUID, so a different drive remounted at
/// the same path can never be erased with another card's file list.
pub fn finish_drive(app: &AppHandle<impl Runtime>, uuid: &str, erase: bool, eject: bool) -> Result<(), String> {
    let st = app.state::<AppState>();
    let key = uuid.to_lowercase();
    const NONE: &str = "this drive has no pending import";
    let (answers, volume_root) = {
        let pending = st.pending.lock().unwrap();
        let p = pending.get(&key).ok_or(NONE)?;
        (effective_answers(&p.rule, erase, eject), p.volume_root.clone())
    };
    let (erase, eject) = answers;
    // Only an answer that can be carried out uses up the question: after an error the user
    // can connect the drive and answer again.
    if (erase || eject) && !volume::is_volume(&volume_root, uuid) {
        return Err("The drive is no longer connected, so nothing was erased or ejected.".into());
    }
    let running = if erase || eject { Some(Running::now(app, run_key(uuid))?) } else { None };
    let p = st.pending.lock().unwrap().remove(&key).ok_or(NONE)?;
    if !erase && !eject {
        emit_activity(app, "drive", &format!("{}: files kept on the drive", p.rule.label));
        return Ok(());
    }
    let app = app.clone();
    std::thread::spawn(move || {
        let _running = running;
        act_on_drive(&app, p, erase, eject);
    });
    Ok(())
}

/// Erase and/or eject a drive as the user answered. When that fails, ask again: the answer was
/// not carried out. A drive that could not be erased is not ejected, so it can be tried again.
pub fn act_on_drive(app: &AppHandle<impl Runtime>, mut p: PendingDrive, erase: bool, eject: bool) {
    if erase {
        let kept = erase_drive(app, &p.report);
        // A file that changed since its copy stays for good; asking again would not help.
        let again = |f: &&FailedCopy| f.src.exists() && p.report.stamps.get(&f.src).is_some_and(|s| s.matches(&f.src));
        let again: Vec<_> = kept.iter().filter(again).collect();
        if let Some(first) = again.first() {
            let problem = format!("{} file(s) could not be erased: {}", again.len(), first.error);
            let left = |src: &PathBuf| again.iter().any(|f| f.src == *src);
            p.report.copied.retain(left);
            p.report.skipped.retain(left);
            ask(app, p, true, problem);
            return;
        }
        p.report.copied.clear();
        p.report.skipped.clear();
    }
    if eject {
        if let Err(e) = eject_drive(app, &p.volume_root) {
            if p.rule.eject == EjectPolicy::Ask {
                let ask_erase = p.rule.cleanup == CleanupPolicy::Ask && p.report.deletable_sources().next().is_some();
                ask(app, p, ask_erase, e);
            }
        }
    }
}

/// What to actually do with a pending drive: the user's answer only counts where the rule
/// asked. Erase needs cleanup = "ask" (an "always" erase already ran; "never" never does);
/// eject follows the policy unless it is "ask".
fn effective_answers(rule: &CardRule, erase: bool, eject: bool) -> (bool, bool) {
    let erase = erase && rule.cleanup == CleanupPolicy::Ask;
    let eject = match rule.eject {
        EjectPolicy::Always => true,
        EjectPolicy::Ask => eject,
        EjectPolicy::Never => false,
    };
    (erase, eject)
}

/// Delete an import's verified sources from the drive (`ingest::cleanup` re-checks the
/// all-or-nothing gate itself) and log the outcome. Returns the files that are still there.
fn erase_drive(app: &AppHandle<impl Runtime>, report: &IngestReport) -> Vec<FailedCopy> {
    match ingest::cleanup(report) {
        Ok(c) => {
            emit_activity(app, "drive", &format!("erased {} file(s) from the drive", c.deleted.len()));
            if !c.failed.is_empty() {
                emit_activity(app, "drive", &format!("{} file(s) could not be erased from the drive", c.failed.len()));
            }
            c.failed
        }
        Err(e) => {
            emit_activity(app, "drive", &format!("erase skipped: {e}"));
            Vec::new()
        }
    }
}

fn eject_drive(app: &AppHandle<impl Runtime>, volume_root: &Path) -> Result<(), String> {
    match ingest::eject(volume_root, EjectPolicy::Always) {
        Ok(_) => {
            emit_activity(app, "drive", "drive ejected");
            let name = volume_root.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
            notify(app, false, "FileFlow — safe to remove", &format!("{name} is ejected — you can unplug it."));
            Ok(())
        }
        Err(e) => {
            notify(app, true, "FileFlow — eject failed", &e.to_string());
            Err(e.to_string())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::effective_answers;
    use fileflow_core::config::{CardRule, CleanupPolicy, EjectPolicy};

    fn rule(cleanup: CleanupPolicy, eject: EjectPolicy) -> CardRule {
        let mut r: CardRule = serde_json::from_value(serde_json::json!({
            "uuid": "U", "sources": ["DCIM"], "dest": "/tmp"
        }))
        .unwrap();
        r.cleanup = cleanup;
        r.eject = eject;
        r
    }

    #[test]
    fn answers_only_count_where_the_rule_asked() {
        use CleanupPolicy as C;
        use EjectPolicy as E;
        // Asked both: the answer decides.
        assert_eq!(effective_answers(&rule(C::Ask, E::Ask), true, false), (true, false));
        assert_eq!(effective_answers(&rule(C::Ask, E::Ask), false, true), (false, true));
        // Erase is never honoured unless asked — "never" stays never, "always" already ran.
        assert_eq!(effective_answers(&rule(C::Never, E::Ask), true, true), (false, true));
        assert_eq!(effective_answers(&rule(C::Always, E::Ask), true, false), (false, false));
        // A fixed eject policy wins over the answer.
        assert_eq!(effective_answers(&rule(C::Ask, E::Always), false, false), (false, true));
        assert_eq!(effective_answers(&rule(C::Ask, E::Never), true, true), (true, false));
    }
}
