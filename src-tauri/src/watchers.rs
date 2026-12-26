//! What starts the flows without the user: folder watchers, drive arrivals, and the
//! once-a-minute check for work that was held back.
//!
//! Each folder rule and the drive list have one worker thread, fed by an mpsc channel,
//! so its events run one after another. "Run now", the schedule worker and a re-bind in the
//! middle of a run (see `rebind_folders`) are outside that: they can overlap a run.

use crate::flows::drive::handle_volume;
use crate::flows::run_now;
use crate::report::emit_activity;
use crate::schedule::{auto_allowed, schedule_open};
use crate::state::AppState;
use crate::volume;
use fileflow_core::ingest;
use notify::{RecursiveMode, Watcher};
#[cfg(target_os = "macos")]
use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::Mutex;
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
}

/// Set up the watchers and their worker threads. Call once, after [`AppState`] is managed.
///
/// Folder watchers bind to their configured paths here and are re-bound on every
/// `save_config` via [`rebind_folders`], so adding/removing/re-pointing a folder rule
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

    let (folders, watched) = build_folder_watchers(&handle);
    app.manage(Mutex::new(WatcherHandles { _volumes: vol_watcher, _folders: folders, watched }));
    Ok(())
}

/// Per folder rule (by index), whether its watch folder is currently being watched.
/// `false` = the folder didn't exist at the last (re)bind — e.g. a share not mounted.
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

/// Build one folder watcher + worker per configured rule whose watch path exists.
/// Dropping a returned watcher closes its worker's channel, so the worker exits —
/// which is how [`rebind_folders`] tears down the old set.
fn build_folder_watchers(app: &AppHandle<impl Runtime>) -> (Vec<notify::RecommendedWatcher>, Vec<bool>) {
    let mut watchers = Vec::new();
    let folders = app.state::<AppState>().snapshot().folders;
    let mut watched = vec![false; folders.len()];
    for (i, rule) in folders.iter().enumerate() {
        let folder = ingest::expand(&rule.watch);
        if !folder.is_dir() {
            continue; // re-tried on the next mount change (see volume_worker)
        }
        let (ftx, frx) = mpsc::channel::<()>();
        let mut w = match notify::recommended_watcher(move |_res| {
            let _ = ftx.send(());
        }) {
            Ok(w) => w,
            Err(e) => {
                tracing::warn!("folder watcher create failed for {}: {e}", rule.watch);
                continue;
            }
        };
        let mode = if rule.recursive { RecursiveMode::Recursive } else { RecursiveMode::NonRecursive };
        if let Err(e) = w.watch(&folder, mode) {
            tracing::warn!("folder watch failed for {}: {e}", rule.watch);
            continue;
        }
        let h = app.clone();
        std::thread::spawn(move || folder_worker(h, i, frx));
        watchers.push(w);
        watched[i] = true;
    }
    (watchers, watched)
}

/// Re-bind folder watchers from the current config (call after `save_config`). Replacing
/// the stored handles drops the old watchers, which stops their workers; new workers pick
/// up the updated rule list. ponytail: a poke arriving mid-swap could double-run a rule,
/// but a re-move just finds nothing — harmless, so no cross-thread coordination.
pub fn rebind_folders(app: &AppHandle<impl Runtime>) {
    let (fresh, watched) = build_folder_watchers(app);
    if let Some(handles) = app.try_state::<Mutex<WatcherHandles>>() {
        let mut h = handles.lock().unwrap();
        h._folders = fresh;
        h.watched = watched;
    }
    let _ = app.emit("watch-status", folder_watch_status(app));
}

/// Diff `/Volumes` on each poke; newly-mounted volumes are handled once.
fn volume_worker(app: AppHandle<impl Runtime>, rx: mpsc::Receiver<()>) {
    let mut seen = volume::mounted_volumes(); // seed: ignore already-mounted volumes
    while rx.recv().is_ok() {
        while rx.try_recv().is_ok() {} // coalesce an FSEvents burst
        std::thread::sleep(Duration::from_millis(1500)); // let the mount settle
        let now = volume::mounted_volumes();
        if now != seen {
            // A mount/unmount can bring a watched folder (NAS share, external drive)
            // into or out of existence — rebind so it's picked up without a restart.
            rebind_folders(&app);
        }
        for v in now.difference(&seen).cloned().collect::<Vec<_>>() {
            handle_volume(&app, &v);
        }
        seen = now;
    }
}

/// Handle the folder rule at `index` after 3s of quiet (a Lightroom/Finder write burst).
fn folder_worker(app: AppHandle<impl Runtime>, index: usize, rx: mpsc::Receiver<()>) {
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
        run_now(&app, index);
    }
}
