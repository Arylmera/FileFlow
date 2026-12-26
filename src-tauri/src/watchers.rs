//! What starts the flows without the user: folder watchers, drive arrivals, and the
//! once-a-minute check for work that was held back.
//!
//! Each folder rule and the drive list have one worker thread, fed by an mpsc channel,
//! so its events run one after another. `running.rs` keeps "Run now", the schedule worker and
//! the worker of a re-bound folder from running a rule that already runs.

use crate::flows::drive::handle_volume;
use crate::flows::run_now;
use crate::report::emit_activity;
use crate::schedule::{auto_allowed, schedule_open};
use crate::state::AppState;
use crate::volume;
use fileflow_core::config::FolderRule;
use fileflow_core::folder::nested_output;
use fileflow_core::ingest;
use fileflow_core::util::OWN_FILE;
use notify::{RecursiveMode, Watcher};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;
use tauri::{AppHandle, Emitter, Manager, Runtime};

/// Kept in managed state purely to keep the watchers alive for the app's lifetime.
/// `_volumes` is `None` on Windows, where drive arrivals are polled instead of watched.
#[derive(Default)]
pub struct WatcherHandles {
    _volumes: Option<notify::RecommendedWatcher>,
    _folders: Vec<notify::RecommendedWatcher>,
    /// Per folder rule (by index): is it being watched right now?
    watched: Vec<bool>,
    /// How many times the list of rules changed. A binding that began before the last change
    /// must not say anything about the new list.
    changes: u64,
}

/// Set up the watchers and their worker threads. Call once, after [`AppState`] is managed.
///
/// Folder watchers bind to their configured paths soon after and are re-bound on every
/// `save_config` via [`rebind_in_background`], so adding/removing/re-pointing a folder rule
/// takes effect live without an app restart.
pub fn start(app: &tauri::App<impl Runtime>) -> Result<(), Box<dyn std::error::Error>> {
    let handle = app.handle().clone();

    // Drive-arrival detection feeds the same diffing worker on every platform; only
    // the poke source differs. macOS watches `/Volumes` (FSEvents); Windows has no
    // mount directory to watch, so a thread polls the drive list on a short interval.
    let (vtx, vrx) = mpsc::channel::<()>();

    #[cfg(target_os = "macos")]
    let vol_watcher = {
        let mut w = notify::recommended_watcher(move |_res| {
            let _ = vtx.send(());
        })?;
        w.watch(Path::new("/Volumes"), RecursiveMode::NonRecursive)?;
        Some(w)
    };

    #[cfg(not(target_os = "macos"))]
    let vol_watcher = {
        #[cfg(target_os = "windows")]
        std::thread::spawn(move || {
            // Exits when the receiver is dropped (app shutdown).
            while vtx.send(()).is_ok() {
                // A card inserted between polls is picked up a few seconds later, which
                // is invisible next to the copy itself.
                std::thread::sleep(Duration::from_secs(5));
            }
        });
        #[cfg(not(target_os = "windows"))]
        drop(vtx); // no drive source on this platform; the worker idles forever
        None
    };

    {
        let h = handle.clone();
        std::thread::spawn(move || volume_worker(h, vrx));
    }
    {
        let h = handle.clone();
        std::thread::spawn(move || schedule_worker(h));
    }

    app.manage(Mutex::new(WatcherHandles { _volumes: vol_watcher, ..Default::default() }));
    start_folders(&handle, |folder| folder.is_dir());
    Ok(())
}

/// Bind the first watchers without holding up the window: the system takes many seconds to give
/// up on a share that is gone. Each folder works as soon as it is found. `is_there` looks at a
/// folder (a test answers slowly for it).
pub fn start_folders<R: Runtime>(app: &AppHandle<R>, is_there: impl Fn(&Path) -> bool + Send + Sync + 'static) {
    let app = app.clone();
    std::thread::spawn(move || {
        let _turn = binding_turn();
        let handles = app.state::<Mutex<WatcherHandles>>();
        let changes = handles.lock().unwrap().changes;
        let watched = bind_folders(&app, is_there, |w| handles.lock().unwrap()._folders.push(w));
        tell_watched(&app, watched, changes);
    });
}

/// Keep and send which folders are watched, unless the rules changed since `changes` was read.
fn tell_watched(app: &AppHandle<impl Runtime>, watched: Vec<bool>, changes: u64) {
    if let Some(handles) = app.try_state::<Mutex<WatcherHandles>>() {
        let mut h = handles.lock().unwrap();
        if h.changes != changes {
            return; // the binding for the new rules waits for its turn
        }
        h.watched = watched.clone();
    }
    let _ = app.emit("watch-status", watched);
}

/// One binding at a time, each from the config of its own moment: the last has the last word.
fn binding_turn() -> MutexGuard<'static, ()> {
    static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());
    ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner())
}

/// Per folder rule (by index), whether its watch folder is currently being watched.
/// `false` = the folder didn't exist at the last (re)bind — e.g. a share not mounted. Empty
/// until the folders were looked at.
pub fn folder_watch_status(app: &AppHandle<impl Runtime>) -> Vec<bool> {
    app.try_state::<Mutex<WatcherHandles>>()
        .map(|h| h.lock().unwrap().watched.clone())
        .unwrap_or_default()
}

/// Once a minute: if work was held back and it's now allowed, run every drive rule for
/// the drives still connected and every folder rule. Re-runs are idempotent (already
/// copied files are skipped), so running "everything" is the simple, safe catch-up.
fn schedule_worker(app: AppHandle<impl Runtime>) {
    loop {
        std::thread::sleep(Duration::from_secs(60));
        let st = app.state::<AppState>();
        if !st.deferred.load(Ordering::Relaxed) || st.is_paused() || !schedule_open(&st.snapshot().app) {
            continue;
        }
        st.deferred.store(false, Ordering::Relaxed);
        emit_activity(&app, "schedule", "running held-back work");
        for v in volume::mounted_volumes() {
            handle_volume(&app, &v);
        }
        for i in 0..st.snapshot().folders.len() {
            run_now(&app, i);
        }
    }
}

/// True for an event that FileFlow caused: the check of a destination writes a file and
/// removes it, and a move writes into the destination. Taken for new work, each check would
/// cause the next one, for ever.
fn is_own_work(event: &notify::Result<notify::Event>, own: &[PathBuf]) -> bool {
    let Ok(event) = event else { return false };
    let named_ours = |p: &Path| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with(OWN_FILE));
    !event.need_rescan()
        && !event.paths.is_empty()
        && event.paths.iter().all(|p| named_ours(p) || own.iter().any(|dir| p.starts_with(dir)))
}

/// Watch the folder of each rule that has one, and hand each watcher to `ready` as soon as it
/// works. The folders are looked at side by side, so one that is slow holds up no other. Returns
/// for each rule whether it is watched; the others are tried again on the next mount change.
fn bind_folders(
    app: &AppHandle<impl Runtime>,
    is_there: impl Fn(&Path) -> bool + Sync,
    mut ready: impl FnMut(notify::RecommendedWatcher),
) -> Vec<bool> {
    let folders = app.state::<AppState>().snapshot().folders;
    let mut watched = vec![false; folders.len()];
    std::thread::scope(|threads| {
        let (tx, bound) = mpsc::channel();
        for (i, rule) in folders.into_iter().enumerate() {
            let (app, tx, is_there) = (app.clone(), tx.clone(), &is_there);
            threads.spawn(move || {
                let folder = ingest::expand(&rule.watch);
                if is_there(&folder) {
                    if let Some(w) = watch_folder(app, rule, &folder) {
                        let _ = tx.send((i, w));
                    }
                }
            });
        }
        drop(tx);
        for (i, w) in bound {
            watched[i] = true;
            ready(w);
        }
    });
    watched
}

/// A watcher on `folder` and the worker that it feeds. Dropping the watcher closes the worker's
/// channel, so the worker exits: that is how [`rebind_folders`] tears down the old set.
fn watch_folder(app: AppHandle<impl Runtime>, rule: FolderRule, folder: &Path) -> Option<notify::RecommendedWatcher> {
    let (ftx, frx) = mpsc::channel::<()>();
    let own = nested_output(&rule);
    let mut w = notify::recommended_watcher(move |event| {
        if !is_own_work(&event, &own) {
            let _ = ftx.send(());
        }
    })
    .inspect_err(|e| tracing::warn!("folder watcher create failed for {}: {e}", rule.watch))
    .ok()?;
    let mode = if rule.recursive { RecursiveMode::Recursive } else { RecursiveMode::NonRecursive };
    w.watch(folder, mode).inspect_err(|e| tracing::warn!("folder watch failed for {}: {e}", rule.watch)).ok()?;
    std::thread::spawn(move || folder_worker(app, rule.id, frx));
    Some(w)
}

/// [`rebind_folders`] for a caller that can't wait: each folder is looked at, and the system
/// takes many seconds to give up on a share that is gone. The old watchers work until then.
pub fn rebind_in_background(app: &AppHandle<impl Runtime>) {
    if let Some(handles) = app.try_state::<Mutex<WatcherHandles>>() {
        let mut h = handles.lock().unwrap();
        h.watched.clear(); // it follows the old list
        h.changes += 1;
    }
    let _ = app.emit("watch-status", Vec::<bool>::new());
    let app = app.clone();
    std::thread::spawn(move || rebind_folders(&app));
}

/// Re-bind folder watchers from the current config. Replacing the stored handles drops the old
/// watchers, which stops their workers.
pub fn rebind_folders(app: &AppHandle<impl Runtime>) {
    let _turn = binding_turn();
    let handles = app.try_state::<Mutex<WatcherHandles>>();
    let changes = handles.as_ref().map_or(0, |h| h.lock().unwrap().changes);
    let mut fresh = Vec::new();
    let watched = bind_folders(app, |folder| folder.is_dir(), |w| fresh.push(w));
    if let Some(handles) = handles {
        handles.lock().unwrap()._folders = fresh;
    }
    tell_watched(app, watched, changes);
}

/// List the drives on each poke, and tell the window and the worker when they changed. Apart
/// from the worker, which is busy for as long as an import takes.
fn volume_lister(
    app: AppHandle<impl Runtime>,
    pokes: mpsc::Receiver<()>,
    mut seen: HashSet<PathBuf>,
    changes: mpsc::Sender<HashSet<PathBuf>>,
) {
    while pokes.recv().is_ok() {
        while pokes.try_recv().is_ok() {} // coalesce an FSEvents burst
        std::thread::sleep(Duration::from_millis(1500)); // let the mount settle
        let now = volume::mounted_volumes();
        if now != seen {
            let _ = app.emit("drives-changed", ());
            let _ = changes.send(now.clone());
            seen = now;
        }
    }
}

/// Handle each newly-mounted volume once, one import after the other.
fn volume_worker(app: AppHandle<impl Runtime>, pokes: mpsc::Receiver<()>) {
    let mut seen = volume::mounted_volumes(); // seed: ignore already-mounted volumes
    let (tx, changes) = mpsc::channel();
    {
        let (app, seen) = (app.clone(), seen.clone());
        std::thread::spawn(move || volume_lister(app, pokes, seen, tx));
    }
    while let Ok(mut now) = changes.recv() {
        while let Ok(later) = changes.try_recv() {
            now = later;
        }
        // A mount/unmount can bring a watched folder (NAS share, external drive)
        // into or out of existence — rebind so it's picked up without a restart. Apart, as a
        // share that is gone would hold up the import of the drive.
        let h = app.clone();
        std::thread::spawn(move || rebind_folders(&h));
        for v in now.difference(&seen).cloned().collect::<Vec<_>>() {
            handle_volume(&app, &v);
        }
        seen = now;
    }
}

/// Handle the folder rule with this ID after 3s of quiet (a Lightroom/Finder write burst). Not
/// by its place in the list: until the new watchers are ready, the old ones see a new list.
fn folder_worker(app: AppHandle<impl Runtime>, id: String, rx: mpsc::Receiver<()>) {
    loop {
        if rx.recv().is_err() {
            break;
        }
        loop {
            match rx.recv_timeout(Duration::from_secs(3)) {
                Ok(()) => continue,
                Err(RecvTimeoutError::Timeout) => break,
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
        if !auto_allowed(&app) {
            continue;
        }
        let index = app.state::<AppState>().snapshot().folders.iter().position(|r| r.id == id);
        if let Some(index) = index {
            run_now(&app, index);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::is_own_work;
    use notify::event::{Event, EventKind, Flag};
    use std::path::PathBuf;

    #[test]
    fn only_events_that_are_all_ours_are_ignored() {
        let own = [PathBuf::from("/in/sorted")];
        let event = |paths: &[&str]| {
            Ok(paths.iter().fold(Event::new(EventKind::Any), |e, p| e.add_path(PathBuf::from(p))))
        };
        assert!(is_own_work(&event(&["/in/sorted"]), &own));
        assert!(is_own_work(&event(&["/in/sorted/2026/a.jpg", "/in/.fileflow-write-test-1-0"]), &own));
        assert!(!is_own_work(&event(&["/in/sorted-by-hand"]), &own));
        assert!(!is_own_work(&event(&["/in/sorted/a.jpg", "/in/a.jpg"]), &own));
        assert!(!is_own_work(&event(&[]), &own), "an event that names nothing may be anything");
        let missed = event(&["/in/sorted"]).map(|e: Event| e.set_flag(Flag::Rescan));
        assert!(!is_own_work(&missed, &own), "events were lost");
        assert!(!is_own_work(&Err(notify::Error::generic("overflow")), &own));
    }
}
