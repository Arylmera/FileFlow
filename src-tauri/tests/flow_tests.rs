//! Behaviour of the flows as the app runs them: files on disk, run records, events, undo.
//!
//! Tauri's mock runtime stands in for the window, and every path is a temporary folder.
//! No test may call `watchers::start`, the volume or schedule workers, or `handle_volume`
//! (they look at the computer's real drives), and every drive rule keeps `eject = "never"`
//! or `"ask"`.

use fileflow_lib::flows::drive::{act_on_drive, finish_drive, run_card_ingest, run_key};
use fileflow_lib::flows::folder::undo_last;
use fileflow_lib::flows::photos::{files_to_import, import_files};
use fileflow_lib::flows::{run_now, start_folder_rule};
use fileflow_lib::running::{folder_lock, Running};
use fileflow_lib::schedule::auto_allowed;
use fileflow_lib::state::{AppState, RunRecord};
use fileflow_lib::watchers::{self, WatcherHandles};
use chrono::{Local, TimeZone};
use fileflow_core::config::{CardRule, Config, Destination, FolderRule};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};
use tauri::test::{mock_app, MockRuntime};
use tauri::{App, Listener, Manager};

/// A mock app on a temporary config folder, with a log of the events it emitted.
struct Bench {
    dir: tempfile::TempDir,
    app: App<MockRuntime>,
    events: Arc<Mutex<Vec<(&'static str, Value)>>>,
}

impl Bench {
    /// `config` gets the bench's root folder and returns the config as JSON. System
    /// notifications are always off.
    fn new(config: impl FnOnce(&Path) -> Value) -> Self {
        let dir = tempfile::tempdir().unwrap();
        for d in ["in", "out", "backup", "card/DCIM"] {
            std::fs::create_dir_all(dir.path().join(d)).unwrap();
        }
        let mut cfg: Config = serde_json::from_value(config(dir.path())).unwrap();
        cfg.app.notify = fileflow_core::config::NotifyLevel::Off;
        let app = mock_app();
        app.manage(AppState::new(cfg, dir.path().join("config.toml")));
        let events: Arc<Mutex<Vec<(&'static str, Value)>>> = Arc::default();
        for name in ["run", "activity", "progress", "drive-pending", "watch-status"] {
            let log = events.clone();
            app.listen_any(name, move |e| {
                log.lock().unwrap().push((name, serde_json::from_str(e.payload()).unwrap()));
            });
        }
        Bench { dir, app, events }
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.dir.path().join(rel)
    }

    fn state(&self) -> tauri::State<'_, AppState> {
        self.app.state::<AppState>()
    }

    fn events(&self, name: &str) -> Vec<Value> {
        self.events.lock().unwrap().iter().filter(|(n, _)| *n == name).map(|(_, v)| v.clone()).collect()
    }

    fn activity(&self) -> Vec<String> {
        self.events("activity").iter().map(|a| a["message"].as_str().unwrap().to_string()).collect()
    }

    fn last_run(&self) -> RunRecord {
        self.state().recent_runs(1).pop().expect("a run was recorded")
    }

    fn ingest(&self, rule: &CardRule) {
        let h = self.app.handle();
        let running = Running::now(h, run_key(&rule.uuid)).unwrap();
        run_card_ingest(h, rule, &self.path("card"), &BTreeMap::new(), &self.path("out"), &running);
    }
}

/// Wait for the work of another thread; the check after it says what is missing.
fn wait_for(done: impl Fn() -> bool) {
    let limit = Instant::now() + Duration::from_secs(40);
    while !done() && Instant::now() < limit {
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Write a file dated 2026-06-20 (old enough for the "still being written" check).
fn put(path: &Path, bytes: &[u8]) {
    std::fs::write(path, bytes).unwrap();
    // Local noon: the folders carry the local date, so UTC would fail far to the east.
    let noon: SystemTime = Local.with_ymd_and_hms(2026, 6, 20, 12, 0, 0).unwrap().into();
    std::fs::File::options().write(true).open(path).unwrap().set_modified(noon).unwrap();
}

fn folder_config(root: &Path) -> Value {
    json!({ "folder": [{ "label": "Sorter", "watch": root.join("in"), "kind": "folder",
                         "dest": root.join("out"), "layout": "{year}/{date}" }] })
}

fn card_rule(root: &Path, extra: Value) -> CardRule {
    let mut rule = json!({ "uuid": "CARD-1", "label": "Sony", "sources": ["DCIM"], "layout": "{date}",
                           "dest": root.join("out"), "cleanup": "never", "eject": "never" });
    rule.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
    serde_json::from_value(rule).unwrap()
}

#[test]
fn folder_rule_moves_records_and_undoes() {
    let b = Bench::new(folder_config);
    put(&b.path("in/a.txt"), b"aaaa");
    let key = format!("folder:{}", b.path("in").display());

    run_now(b.app.handle(), 0);
    assert!(b.path("out/2026/2026-06-20/a.txt").is_file());
    assert!(!b.path("in/a.txt").exists());

    let run = b.last_run();
    assert_eq!((run.flow.as_str(), run.status.as_str(), run.label.as_str()), ("folder", "ok", "Sorter"));
    assert_eq!((run.ok, run.skipped, run.failed, run.bytes), (1, 0, 0, 4));
    assert_eq!(run.rule_key, key);
    assert_eq!(run.source, b.path("in").display().to_string());
    assert_eq!(run.dest, b.path("out").display().to_string());
    assert_eq!(run.detail, format!("Sorter: moved 1 file(s), 0 failed → {}", run.dest));
    assert_eq!(b.activity(), vec![run.detail.clone()]);
    assert_eq!(b.events("run"), vec![serde_json::to_value(&run).unwrap()]);
    let ticks: Vec<_> = b.events("progress").iter().map(|p| (p["done"].clone(), p["total"].clone())).collect();
    assert_eq!(ticks, vec![(json!(0), json!(1)), (json!(1), json!(1))]);

    // Undo puts the file back once, and the next run leaves it alone.
    assert_eq!(b.state().undo_keys(), vec![key.clone()]);
    assert_eq!(undo_last(b.app.handle(), &key).unwrap(), "undo: put back 1 file(s), 0 could not be");
    assert!(b.path("in/a.txt").is_file());
    assert!(undo_last(b.app.handle(), &key).is_err());
    run_now(b.app.handle(), 0);
    assert!(b.path("in/a.txt").is_file(), "a file put back by an undo is ignored");
    assert_eq!(b.state().recent_runs(10).len(), 1, "a run that finds nothing is not recorded");

    // A new file that takes over the name is handled, whether its size or only its date differs.
    put(&b.path("in/a.txt"), b"a new file");
    run_now(b.app.handle(), 0);
    assert!(!b.path("in/a.txt").exists());
    undo_last(b.app.handle(), &key).unwrap();
    let later = SystemTime::now() - Duration::from_secs(3600);
    std::fs::File::options().write(true).open(b.path("in/a.txt")).unwrap().set_modified(later).unwrap();
    run_now(b.app.handle(), 0);
    assert!(!b.path("in/a.txt").exists());
}

#[test]
fn an_undo_that_fails_can_be_done_again() {
    let b = Bench::new(folder_config);
    for name in ["a.txt", "b.txt", "c.txt"] {
        put(&b.path("in").join(name), name.as_bytes());
    }
    let (h, key) = (b.app.handle(), format!("folder:{}", b.path("in").display()));
    run_now(h, 0);

    // The disk is away: nothing comes back, and everything can still be undone.
    std::fs::rename(b.path("out"), b.path("away")).unwrap();
    assert_eq!(undo_last(h, &key).unwrap(), "undo: put back 0 file(s), 3 could not be");
    std::fs::rename(b.path("away"), b.path("out")).unwrap();

    // One file was deleted for good: the others come back, and nothing is left to undo.
    std::fs::remove_file(b.path("out/2026/2026-06-20/b.txt")).unwrap();
    assert_eq!(undo_last(h, &key).unwrap(), "undo: put back 2 file(s), 1 could not be");
    assert!(b.path("in/a.txt").is_file() && b.path("in/c.txt").is_file());
    assert!(undo_last(h, &key).is_err());
}

#[test]
fn folder_rule_with_no_destination_records_a_failed_run() {
    let b = Bench::new(folder_config);
    std::fs::remove_dir(b.path("out")).unwrap();
    put(&b.path("in/a.txt"), b"a");
    run_now(b.app.handle(), 0);
    let run = b.last_run();
    assert_eq!((run.status.as_str(), run.ok, run.failed), ("failed", 0, 0));
    assert!(run.detail.starts_with("destination unavailable or not writable"), "{}", run.detail);
    assert_eq!(b.activity(), vec![format!("Sorter: {}", run.detail)]);
    assert!(b.path("in/a.txt").is_file());
    assert!(!b.path("out").exists(), "the destination root is never created");
    run_now(b.app.handle(), 7); // no such rule: nothing happens
    assert_eq!(b.state().recent_runs(10).len(), 1);
}

#[test]
fn drive_import_copies_then_skips_what_is_already_there() {
    let b = Bench::new(|_| json!({}));
    let rule = card_rule(b.dir.path(), json!({}));
    put(&b.path("card/DCIM/a.arw"), b"raw");
    b.ingest(&rule);
    assert_eq!(std::fs::read(b.path("out/2026-06-20/a.arw")).unwrap(), b"raw");
    let run = b.last_run();
    assert_eq!((run.flow.as_str(), run.status.as_str(), run.rule_key.as_str()), ("drive", "ok", "card:CARD-1"));
    assert_eq!((run.ok, run.skipped, run.failed, run.bytes), (1, 0, 0, 3));
    assert_eq!(run.source, "DCIM");

    b.ingest(&rule);
    assert_eq!(b.state().recent_runs(10).len(), 1, "an all-skipped import is not recorded");
    let last = b.activity().pop().unwrap();
    assert!(last.starts_with("0 copied, 1 skipped, 0 failed → "), "{last}");
    assert!(b.path("card/DCIM/a.arw").is_file(), "cleanup = never keeps the drive");
}

#[test]
fn drive_is_erased_only_when_both_copies_verified() {
    let b = Bench::new(|_| json!({}));
    put(&b.path("card/DCIM/a.arw"), b"raw");
    let extra = json!({ "cleanup": "always", "backup_dest": b.path("backup") });
    let rule = card_rule(b.dir.path(), extra);

    // A file where the backup's dated folder must go: the backup copy fails.
    std::fs::write(b.path("backup/2026-06-20"), b"in the way").unwrap();
    b.ingest(&rule);
    let run = b.last_run();
    assert_eq!((run.status.as_str(), run.ok, run.failed, run.errors.len()), ("partial", 1, 1, 1));
    assert!(run.errors[0].starts_with("a.arw: "), "{}", run.errors[0]);
    assert!(b.path("card/DCIM/a.arw").is_file(), "one failed copy keeps the whole drive");

    std::fs::remove_file(b.path("backup/2026-06-20")).unwrap();
    b.ingest(&rule);
    assert!(b.path("backup/2026-06-20/a.arw").is_file());
    assert!(!b.path("card/DCIM/a.arw").exists());
    assert_eq!(b.activity().pop().unwrap(), "erased 1 file(s) from the drive");
}

#[test]
fn ask_first_waits_for_an_answer_and_keeps_the_files() {
    let b = Bench::new(|_| json!({}));
    put(&b.path("card/DCIM/a.arw"), b"raw");
    let rule = card_rule(b.dir.path(), json!({ "cleanup": "ask", "eject": "ask" }));
    let h = b.app.handle();

    b.ingest(&rule);
    assert_eq!(
        b.events("drive-pending"),
        vec![json!({ "uuid": "CARD-1", "label": "Sony", "files": 1, "ask_erase": true, "ask_eject": true, "problem": "" })]
    );
    assert!(b.path("card/DCIM/a.arw").is_file());

    // "Keep": found whatever the case of the id, and answered once.
    assert_eq!(finish_drive(h, "card-1", false, false), Ok(()));
    assert_eq!(b.activity().pop().unwrap(), "Sony: files kept on the drive");
    assert!(finish_drive(h, "CARD-1", true, true).is_err(), "no pending import is left");

    // "Erase", but the volume at that path is not that drive: nothing is touched.
    b.ingest(&rule);
    let err = finish_drive(h, "CARD-1", true, false).unwrap_err();
    assert_eq!(err, "The drive is no longer connected, so nothing was erased or ejected.");
    assert_eq!(finish_drive(h, "CARD-1", false, false), Ok(()), "the question still stands");
    assert!(b.path("card/DCIM/a.arw").is_file());
}

#[test]
fn automatic_runs_respect_pause_and_remember_held_back_work() {
    let b = Bench::new(|_| json!({}));
    let (h, st) = (b.app.handle(), b.state());
    assert!(auto_allowed(h));
    st.set_paused(true);
    assert!(!auto_allowed(h));
    assert!(!st.deferred.load(Ordering::Relaxed), "paused work is dropped, not held back");
    st.set_paused(false);

    // A one-minute window twelve hours from now is closed for the whole test.
    use chrono::Timelike;
    let now = chrono::Local::now();
    let other_half = (now.hour() + 12) % 24;
    {
        let mut cfg = st.config.lock().unwrap();
        cfg.app.run_from = format!("{other_half:02}:00");
        cfg.app.run_until = format!("{other_half:02}:01");
    }
    assert!(!auto_allowed(h));
    assert!(!auto_allowed(h));
    assert!(st.deferred.load(Ordering::Relaxed));
    let held = "held back until the run window opens / power is connected";
    assert_eq!(b.activity(), vec![held.to_string()], "said once");
}

/// End to end, with a real file watcher.
#[test]
fn a_file_dropped_in_a_watched_folder_is_moved() {
    let b = Bench::new(|root| {
        let mut cfg = folder_config(root);
        let missing = json!({ "watch": root.join("missing"), "kind": "folder", "dest": root.join("out") });
        cfg["folder"].as_array_mut().unwrap().push(missing);
        cfg
    });
    let h = b.app.handle();
    h.manage(Mutex::new(WatcherHandles::default()));
    watchers::rebind_folders(h);
    assert_eq!(watchers::folder_watch_status(h), vec![true, false]);
    assert_eq!(b.events("watch-status"), vec![json!([true, false])]);

    std::fs::write(b.path("in/new.txt"), b"new").unwrap();
    wait_for(|| !b.state().recent_runs(1).is_empty());
    assert_eq!(b.last_run().ok, 1);
    assert!(!b.path("in/new.txt").exists());
}

#[test]
fn a_save_does_not_wait_for_the_folders() {
    let b = Bench::new(folder_config);
    let h = b.app.handle();
    h.manage(Mutex::new(WatcherHandles::default()));
    watchers::rebind_folders(h);

    // The rule moves to the second place, and a rule with no folder takes the first.
    let mut cfg = b.state().snapshot();
    let mut missing = cfg.folders[0].clone();
    (missing.id, missing.watch) = ("missing".into(), b.path("missing").display().to_string());
    cfg.folders.insert(0, missing);
    b.state().save_config(cfg).unwrap();

    // Until the new watchers are there, the old one runs its own rule, not the first one.
    std::fs::write(b.path("in/old.txt"), b"old").unwrap();
    wait_for(|| !b.state().recent_runs(1).is_empty());
    assert_eq!((b.last_run().ok, b.path("in/old.txt").exists()), (1, false));

    watchers::rebind_in_background(h);
    wait_for(|| b.events("watch-status").len() == 3);
    assert_eq!(b.events("watch-status")[1..], [json!([]), json!([false, true])]);
    assert_eq!(watchers::folder_watch_status(h), vec![false, true]);
}

#[test]
fn the_start_does_not_wait_for_a_folder_that_gives_no_answer() {
    let b = Bench::new(|root| {
        let mut cfg = folder_config(root);
        let mut gone = cfg["folder"][0].clone();
        gone["watch"] = json!(root.join("gone"));
        cfg["folder"].as_array_mut().unwrap().insert(0, gone);
        cfg
    });
    let h = b.app.handle();
    h.manage(Mutex::new(WatcherHandles::default()));
    let (give_up, answer) = std::sync::mpsc::channel::<()>();
    let answer = Mutex::new(answer);
    let start = Instant::now();
    watchers::start_folders(h, move |folder| {
        if folder.ends_with("gone") {
            let _ = answer.lock().unwrap().recv_timeout(Duration::from_secs(30));
        }
        folder.is_dir()
    });
    assert!(start.elapsed() < Duration::from_secs(10), "the start waited for the folder");

    // Meanwhile the other rule works, and nothing is said about a folder not looked at yet.
    std::thread::sleep(Duration::from_secs(1));
    std::fs::write(b.path("in/new.txt"), b"new").unwrap();
    wait_for(|| b.path("out").read_dir().unwrap().next().is_some());
    assert!(!b.path("in/new.txt").exists());
    assert_eq!((watchers::folder_watch_status(h), b.events("watch-status").len()), (vec![], 0));

    give_up.send(()).unwrap();
    wait_for(|| !b.events("watch-status").is_empty());
    assert_eq!(b.events("watch-status"), [json!([false, true])], "the folder that is gone shows as gone");
    assert_eq!(watchers::folder_watch_status(h), [false, true]);
}

#[test]
fn a_start_that_ends_after_a_save_says_nothing_about_the_new_rules() {
    let b = Bench::new(folder_config);
    let h = b.app.handle();
    h.manage(Mutex::new(WatcherHandles::default()));
    let (give_up, answer) = std::sync::mpsc::channel::<()>();
    let answer = Mutex::new(answer);
    let (looks, looking) = std::sync::mpsc::channel::<()>();
    watchers::start_folders(h, move |_| {
        looks.send(()).unwrap();
        answer.lock().unwrap().recv_timeout(Duration::from_secs(30)).is_err()
    });
    looking.recv_timeout(Duration::from_secs(60)).expect("the start looks at the folder"); // after other tests' turn

    // The start still waits for the only folder when a second rule is saved.
    let mut cfg = b.state().snapshot();
    let mut second = cfg.folders[0].clone();
    (second.id, second.watch) = ("second".into(), b.path("backup").display().to_string());
    cfg.folders.push(second);
    b.state().save_config(cfg).unwrap();
    watchers::rebind_in_background(h);
    give_up.send(()).unwrap();
    wait_for(|| b.events("watch-status").contains(&json!([true, true])));
    assert_eq!(b.events("watch-status"), [json!([]), json!([true, true])]);
}

#[test]
fn a_rule_runs_once_at_a_time() {
    let b = Bench::new(folder_config);
    put(&b.path("in/a.txt"), b"a");
    let (h, key) = (b.app.handle(), format!("folder:{}", b.path("in").display()));
    let running = Running::now(h, folder_lock(&b.state().snapshot().folders[0])).unwrap();

    // The user gets an answer; nothing starts, and the undo has to wait as well.
    let busy = "A rule is already working on these files. Try again when it is done.";
    assert_eq!(start_folder_rule(h, 0).unwrap_err(), busy);
    b.state().set_undo(&key, vec![]);
    assert_eq!(undo_last(h, &key).unwrap_err(), busy);

    // A watcher waits, then handles the files that the first run may have missed.
    let watcher = std::thread::spawn({
        let h = h.clone();
        move || run_now(&h, 0)
    });
    std::thread::sleep(Duration::from_millis(1800)); // longer than a whole run needs
    assert!(b.path("in/a.txt").is_file() && !watcher.is_finished());
    drop(running);
    watcher.join().unwrap();
    assert!(!b.path("in/a.txt").exists());
    assert_eq!(b.state().recent_runs(10).len(), 1);

    // An erase needs the drive alone too, and a rule is free again after a panic.
    let _import = Running::now(h, run_key("CARD-1")).unwrap();
    assert!(Running::now(h, run_key("card-1")).is_err());
    let h2 = h.clone();
    let died = std::thread::spawn(move || {
        let _running = Running::now(&h2, "other".into()).unwrap();
        panic!("a run dies");
    });
    assert!(died.join().is_err());
    assert!(Running::now(h, "other".into()).is_ok());
}

/// The check of a destination writes a file and removes it. In a destination inside the watch
/// folder the watcher sees that, and must not take it for new work.
#[test]
fn a_destination_inside_the_watch_folder_does_not_wake_the_rule_for_ever() {
    use notify::{RecursiveMode, Watcher};
    for recursive in [false, true] {
        let b = Bench::new(|root| {
            std::fs::create_dir(root.join("in/sorted")).unwrap();
            json!({ "folder": [{ "label": "Sorter", "watch": root.join("in"), "kind": "folder",
                                 "recursive": recursive, "dest": root.join("in/sorted"), "layout": "" }] })
        });
        let checks = Arc::new(Mutex::new(0));
        let count = checks.clone();
        let mut spy = notify::recommended_watcher(move |e: notify::Result<notify::Event>| {
            if e.is_ok_and(|e| e.kind.is_create() && e.paths[0].to_string_lossy().contains("write-test")) {
                *count.lock().unwrap() += 1;
            }
        })
        .unwrap();
        spy.watch(&b.path("in/sorted"), RecursiveMode::NonRecursive).unwrap();
        let h = b.app.handle();
        h.manage(Mutex::new(WatcherHandles::default()));
        watchers::rebind_folders(h);

        std::fs::write(b.path("in/new.txt"), b"new").unwrap();
        let limit = Instant::now() + Duration::from_secs(40);
        while b.state().recent_runs(1).is_empty() && Instant::now() < limit {
            std::thread::sleep(Duration::from_millis(100));
        }
        assert!(b.path("in/sorted/new.txt").is_file());
        // The file that left may cause one more look. After that, nothing.
        std::thread::sleep(Duration::from_secs(6));
        assert!(*checks.lock().unwrap() > 0, "the spy sees the checks");
        *checks.lock().unwrap() = 0;
        std::thread::sleep(Duration::from_secs(10));
        assert_eq!(*checks.lock().unwrap(), 0, "recursive = {recursive}");
    }
}

/// The same with what the filter of a watcher can't see: the output folder of another rule on
/// that folder, and a destination that did not exist when the watcher started.
#[test]
fn an_empty_watch_folder_costs_no_check_of_the_destination() {
    let b = Bench::new(folder_config);
    assert_eq!(b.state().snapshot().folders.len(), 1);
    let before = std::fs::metadata(b.path("out")).unwrap().modified().unwrap();
    std::thread::sleep(Duration::from_millis(50));
    run_now(b.app.handle(), 0);
    assert_eq!(std::fs::metadata(b.path("out")).unwrap().modified().unwrap(), before, "nothing was written");

    // A destination that is away is still reported, with or without files.
    std::fs::remove_dir(b.path("out")).unwrap();
    run_now(b.app.handle(), 0);
    assert_eq!(b.last_run().status, "failed");
}

/// A Photos rule on the bench's `in` folder, and its three files.
fn photos_bench(extra: Value) -> (Bench, FolderRule, Vec<PathBuf>) {
    let b = Bench::new(|_| json!({}));
    let mut rule = json!({ "label": "Exports", "watch": b.path("in"), "kind": "photos",
                           "archive_folder": b.path("out") });
    rule.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
    let files: Vec<_> = ["a.jpg", "b.jpg", "c.jpg"].iter().map(|n| b.path("in").join(n)).collect();
    for f in &files {
        put(f, b"photo");
    }
    (b, serde_json::from_value(rule).unwrap(), files)
}

#[test]
fn only_files_that_photos_confirmed_leave_the_watch_folder() {
    for action in ["delete", "archive", "leave"] {
        let (b, rule, files) = photos_bench(json!({ "after_import": action }));
        import_files(b.app.handle(), &rule, &files, &BTreeMap::new(), |_| {
            Ok("1 ok\n2 none\n3 error -43 gone\n".into())
        });
        assert_eq!(files[0].exists(), action == "leave", "{action}");
        assert_eq!(b.path("out/a.jpg").exists(), action == "archive");
        assert!(files[1].is_file() && files[2].is_file(), "{action}: in doubt, the file stays");
        let run = b.last_run();
        assert_eq!((run.status.as_str(), run.ok, run.skipped, run.failed), ("partial", 1, 1, 1));
        assert_eq!((run.bytes, run.errors.clone()), (5, vec!["c.jpg: -43 gone".to_string()]));
    }
}

/// A saved Photos rule after a run in which Photos took a.jpg, left out b.jpg, refused c.jpg
/// and said nothing about d.jpg.
fn after_a_photos_run(extra: Value) -> Bench {
    let b = Bench::new(|root| {
        let mut rule = json!({ "label": "Exports", "watch": root.join("in"), "kind": "photos" });
        rule.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        json!({ "folder": [rule] })
    });
    for name in ["a.jpg", "b.jpg", "c.jpg", "d.jpg"] {
        put(&b.path("in").join(name), b"photo");
    }
    let rule = &b.state().snapshot().folders[0];
    let files = files_to_import(b.app.handle(), rule);
    assert_eq!(files.len(), 4);
    import_files(b.app.handle(), rule, &files, &BTreeMap::new(), |_| Ok("1 ok\n2 none\n3 error -43 gone\n".into()));
    b
}

/// The names of the files that the next run offers to Photos.
fn offered(app: &App<MockRuntime>) -> Vec<String> {
    let files = files_to_import(app.handle(), &app.state::<AppState>().snapshot().folders[0]);
    files.iter().map(|f| f.file_name().unwrap().to_string_lossy().into_owned()).collect()
}

#[test]
fn photos_gets_a_duplicate_or_a_file_left_in_place_only_once() {
    let b = after_a_photos_run(json!({ "after_import": "leave" }));
    assert_eq!(offered(&b.app), ["c.jpg", "d.jpg"], "a failed file and one without an answer come back");
    assert!(b.path("in/a.jpg").is_file() && b.path("in/b.jpg").is_file());

    // A file that changed is a new one.
    put(&b.path("in/a.jpg"), b"a newer export");
    assert_eq!(offered(&b.app), ["a.jpg", "c.jpg", "d.jpg"]);

    // Only a save that changes what the rule does with its files offers them again.
    let mut cfg = b.state().snapshot();
    cfg.folders[0].label = "Other name".into();
    b.state().save_config(cfg.clone()).unwrap();
    assert_eq!(offered(&b.app), ["a.jpg", "c.jpg", "d.jpg"]);
    let before = cfg.folders[0].target.clone();
    let Destination::Photos { photos_album, .. } = &mut cfg.folders[0].target else { unreachable!() };
    *photos_album = "Other".into();
    b.state().save_config(cfg.clone()).unwrap();
    assert_eq!(offered(&b.app).len(), 4);
    cfg.folders[0].target = before;
    b.state().save_config(cfg).unwrap();
    assert_eq!(offered(&b.app).len(), 4, "also when the rule is as it was");
}

#[test]
fn what_photos_left_out_is_remembered_only_as_a_duplicate() {
    // Photos was not asked to look for duplicates, so "none" is no decision about the file.
    let b = after_a_photos_run(json!({ "after_import": "leave", "skip_duplicates": false }));
    assert_eq!(offered(&b.app), ["b.jpg", "c.jpg", "d.jpg"]);

    // With another action, an imported file that is still there is not one that was left.
    let b = after_a_photos_run(json!({ "after_import": "archive", "archive_folder": concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml/no") }));
    assert_eq!(offered(&b.app), ["a.jpg", "c.jpg", "d.jpg"]);
}

/// Save the bench's Photos rule with this album.
fn save_album(state: &AppState, name: &str) {
    let mut cfg = state.snapshot();
    let Destination::Photos { photos_album, .. } = &mut cfg.folders[0].target else { unreachable!() };
    *photos_album = name.into();
    state.save_config(cfg).unwrap();
}

#[test]
fn a_rule_that_is_changed_during_its_run_keeps_the_memory_right() {
    // During the scan: this run still goes by the old rule, and so by what that one remembers.
    let b = after_a_photos_run(json!({ "after_import": "leave" }));
    let old = b.state().snapshot().folders[0].clone();
    let h = b.app.handle().clone();
    let scan = std::thread::spawn(move || files_to_import(&h, &old));
    std::thread::sleep(Duration::from_millis(500)); // a scan takes 1.2 s
    save_album(&b.state(), "Other");
    let files = scan.join().unwrap();
    assert_eq!(files, [b.path("in/c.jpg"), b.path("in/d.jpg")]);

    // During the import: its result is about a rule that is no more, also when that one returns.
    let rule = b.state().snapshot().folders[0].clone();
    let files = files_to_import(b.app.handle(), &rule);
    import_files(b.app.handle(), &rule, &files, &BTreeMap::new(), |_| {
        save_album(&b.state(), "Third");
        Ok("1 ok\n2 ok\n3 ok\n4 ok\n".into())
    });
    save_album(&b.state(), "Other");
    assert_eq!(offered(&b.app).len(), 4);
}

#[test]
fn the_user_hears_which_files_photos_does_not_get_again() {
    let b = after_a_photos_run(json!({ "after_import": "leave" }));
    let told = |text: &str| b.activity().iter().any(|a| a.contains(text));
    assert!(told("b.jpg: left out by Photos, not offered again until it changes"), "{:?}", b.activity());
    assert!(!told("could not be saved"));

    // A folder in the place of the file: it can't be written.
    std::fs::remove_file(b.path("photos.json")).unwrap();
    std::fs::create_dir(b.path("photos.json")).unwrap();
    let rule = b.state().snapshot().folders[0].clone();
    import_files(b.app.handle(), &rule, &[b.path("in/c.jpg")], &BTreeMap::new(), |_| Ok("1 none\n".into()));
    assert!(told("could not be saved"), "{:?}", b.activity());
}

#[test]
fn a_restart_remembers_what_photos_got() {
    let b = after_a_photos_run(json!({ "after_import": "leave" }));
    b.state().save_config(b.state().snapshot()).unwrap();
    let restart = || {
        let (app, (state, problems)) = (mock_app(), AppState::open(b.path("config.toml")));
        app.manage(state);
        (app, problems)
    };
    let (app, problems) = restart();
    assert_eq!((offered(&app), problems.len()), (vec!["c.jpg".to_string(), "d.jpg".to_string()], 0));

    // A damaged memory costs no file: they are all offered again, and a copy is kept.
    std::fs::write(b.path("photos.json"), b"{ damaged").unwrap();
    let (app, problems) = restart();
    assert_eq!((offered(&app).len(), problems.len()), (4, 1));
    assert_eq!(std::fs::read(b.path("photos.damaged-1.json")).unwrap(), b"{ damaged");
}

#[test]
fn a_file_that_changes_during_the_import_is_kept() {
    let (b, rule, files) = photos_bench(json!({ "after_import": "delete" }));
    import_files(b.app.handle(), &rule, &files, &BTreeMap::new(), |_| {
        std::fs::write(&files[0], b"a newer export").unwrap();
        Ok("1 ok\n2 ok\n3 ok\n".into())
    });
    assert_eq!(std::fs::read(&files[0]).unwrap(), b"a newer export");
    let run = b.last_run();
    assert_eq!((run.failed, run.errors.len()), (0, 1), "{:?}", run.errors);
    assert!(run.errors[0].ends_with("changed during the import") && run.detail.contains("1 imported but not cleaned up"));
    assert!(!files[1].exists() && !files[2].exists());
}

#[test]
fn two_rules_on_one_folder_take_turns_and_undo_their_own_move() {
    let b = Bench::new(|root| {
        std::fs::create_dir(root.join("text")).unwrap();
        let rule = |ext: &str, dest: &str| {
            json!({ "label": ext, "watch": root.join("in"), "kind": "folder", "extensions": [ext],
                    "dest": root.join(dest), "layout": "" })
        };
        json!({ "folder": [rule("jpg", "out"), rule("txt", "text")] })
    });
    let h = b.app.handle();
    put(&b.path("in/a.jpg"), b"a");
    put(&b.path("in/b.txt"), b"b");
    run_now(h, 0);
    run_now(h, 1);
    let key = |i: usize| format!("folder:{}", b.state().snapshot().folders[i].id);
    assert_eq!(b.last_run().rule_key, key(1));

    // A run of the first rule also holds back the second: they want the same files.
    let running = Running::now(h, folder_lock(&b.state().snapshot().folders[0])).unwrap();
    assert!(start_folder_rule(h, 1).is_err() && undo_last(h, &key(1)).is_err());
    drop(running);

    undo_last(h, &key(0)).unwrap();
    assert!(b.path("in/a.jpg").is_file());
    assert!(b.path("text/b.txt").is_file() && !b.path("in/b.txt").exists());
    assert_eq!(b.state().undo_keys(), [key(1)]);
}

/// Make a file impossible to delete until the returned guard is dropped.
#[cfg(windows)]
fn lock(file: &Path) -> impl Drop {
    use std::os::windows::fs::OpenOptionsExt;
    struct Lock(Option<std::fs::File>);
    impl Drop for Lock {
        fn drop(&mut self) {
            self.0.take();
        }
    }
    Lock(Some(std::fs::OpenOptions::new().read(true).share_mode(1).open(file).unwrap()))
}

#[cfg(unix)]
fn lock(file: &Path) -> impl Drop {
    use std::os::unix::fs::PermissionsExt;
    struct Lock(PathBuf);
    impl Drop for Lock {
        fn drop(&mut self) {
            std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
    }
    let dir = file.parent().unwrap().to_path_buf();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o555)).unwrap();
    Lock(dir)
}

#[test]
fn an_erase_that_fails_is_asked_again() {
    let b = Bench::new(|_| json!({}));
    put(&b.path("card/DCIM/a.arw"), b"raw");
    std::fs::create_dir(b.path("card/DCIM/locked")).unwrap();
    put(&b.path("card/DCIM/locked/b.arw"), b"raw");
    let rule = card_rule(b.dir.path(), json!({ "cleanup": "ask", "sources": ["DCIM", "DCIM/locked"] }));
    b.ingest(&rule);
    let h = b.app.handle();
    let answer = || {
        let pending = b.state().pending.lock().unwrap().remove("card-1").expect("the question stands");
        act_on_drive(h, pending, true, false);
    };

    let locked = lock(&b.path("card/DCIM/locked/b.arw"));
    answer();
    assert!(!b.path("card/DCIM/a.arw").exists() && b.path("card/DCIM/locked/b.arw").is_file());
    let again = b.events("drive-pending").pop().unwrap();
    assert_eq!((&again["files"], &again["ask_erase"]), (&json!(1), &json!(true)));
    assert!(again["problem"].as_str().unwrap().starts_with("1 file(s) could not be erased: "), "{again}");

    drop(locked);
    answer();
    assert!(!b.path("card/DCIM/locked/b.arw").exists());
    assert!(b.state().pending.lock().unwrap().is_empty());
    assert_eq!(b.events("drive-pending").len(), 2, "all is done: no third question");
}
