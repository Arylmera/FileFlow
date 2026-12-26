//! `src/api.ts` repeats by hand the config types and the command names of the Rust side.
//! These tests read both and fail when a field, a choice or a command exists on one side only.

use fileflow_core::config::{
    AfterImport, AlbumMode, AppSettings, CleanupPolicy, Config, EjectPolicy, NameMode, NotifyLevel, RawJpeg,
};
use fileflow_lib::state::{MonthStats, RunRecord};
use serde::de::DeserializeOwned;
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::path::Path;

type Names = BTreeSet<String>;

/// The line endings are the ones of the checkout (CRLF on some Windows machines), so read them as LF.
fn read(rel: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join(rel);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display())).replace("\r\n", "\n")
}

/// The text of `source` between `start` and the next `end`.
fn between<'a>(source: &'a str, start: &str, end: &str) -> &'a str {
    let from = source.find(start).unwrap_or_else(|| panic!("no `{start}`")) + start.len();
    let len = source[from..].find(end).unwrap_or_else(|| panic!("no `{end}` after `{start}`"));
    &source[from..from + len]
}

/// Field names of a TypeScript interface in `src/api.ts` (one field per line).
fn ts_fields(name: &str) -> Names {
    let api = read("src/api.ts");
    between(&api, &format!("export interface {name} {{"), "\n}")
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with("//"))
        .map(|l| l.split(':').next().unwrap().trim_end_matches('?').to_string())
        .collect()
}

fn keys(value: impl serde::Serialize) -> Names {
    serde_json::to_value(value).unwrap().as_object().unwrap().keys().cloned().collect()
}

#[test]
fn config_types_have_the_same_fields() {
    let config: Config = serde_json::from_value(json!({
        "card": [{ "uuid": "", "sources": [], "dest": "", "routes": [{}] }],
        "folder": [{ "watch": "", "kind": "folder" }, { "watch": "", "kind": "photos" }],
    }))
    .unwrap();
    assert_eq!(ts_fields("Config"), keys(&config));
    assert_eq!(ts_fields("CardRule"), keys(&config.cards[0]));
    assert_eq!(ts_fields("Route"), keys(&config.cards[0].routes[0]));
    assert_eq!(ts_fields("AppSettings"), keys(AppSettings::default()));
    // The TypeScript rule holds the fields of both kinds.
    let both = keys(&config.folders[0]).union(&keys(&config.folders[1])).cloned().collect::<Names>();
    assert_eq!(ts_fields("FolderRule"), both);
}

#[test]
fn history_types_have_the_same_fields() {
    let run: RunRecord = serde_json::from_value(json!({
        "ts": "", "flow": "", "rule_key": "", "label": "", "source": "", "dest": "", "ok": 0, "skipped": 0,
        "failed": 0, "status": "", "detail": "", "errors": ["kept only when not empty"],
    }))
    .unwrap();
    assert_eq!(ts_fields("RunRecord"), keys(run));
    assert_eq!(ts_fields("MonthStats"), keys(MonthStats::default()));
}

/// The values serde accepts for `T`, read from its "unknown variant" message.
fn rust_choices<T: DeserializeOwned>() -> Names {
    let error = serde_json::from_value::<T>(Value::from("?")).err().expect("`?` is no choice").to_string();
    // unknown variant `?`, expected one of `a`, `b`, `c`   (or: expected `a` or `b`)
    error.split('`').skip(1).step_by(2).skip(1).map(str::to_string).collect()
}

fn ts_choices(name: &str) -> Names {
    let api = read("src/api.ts");
    between(&api, &format!("export type {name} = "), ";").split('"').skip(1).step_by(2).map(str::to_string).collect()
}

#[test]
fn choices_are_the_same() {
    assert_eq!(ts_choices("NameMode"), rust_choices::<NameMode>());
    assert_eq!(ts_choices("CleanupPolicy"), rust_choices::<CleanupPolicy>());
    assert_eq!(ts_choices("EjectPolicy"), rust_choices::<EjectPolicy>());
    assert_eq!(ts_choices("AfterImport"), rust_choices::<AfterImport>());
    assert_eq!(ts_choices("AlbumMode"), rust_choices::<AlbumMode>());
    assert_eq!(ts_choices("RawJpeg"), rust_choices::<RawJpeg>());
    assert_eq!(ts_choices("NotifyLevel"), rust_choices::<NotifyLevel>());
}

#[test]
fn every_command_is_registered_and_used() {
    let registered: Names = between(&read("src-tauri/src/lib.rs"), "generate_handler![", "]")
        .split(',')
        .map(|c| c.trim().trim_start_matches("commands::").to_string())
        .filter(|c| !c.is_empty())
        .collect();
    let api = read("src/api.ts");
    // invoke<void>("name", …) and load<X[]>("name", …)
    let called: Names = api
        .split("(\"")
        .skip(1)
        .zip(api.split("(\""))
        .filter(|(_, before)| before.ends_with('>'))
        .map(|(after, _)| after.split('"').next().unwrap().to_string())
        .collect();
    assert!(called.len() > 10, "found the calls: {called:?}");
    assert_eq!(called, registered);
}

/// Field names of a Rust struct, read from its source: the event payloads are private.
fn rust_fields(file: &str, name: &str) -> Names {
    let source = read(file);
    let body = between(&source, &format!("struct {name} {{"), "\n}");
    assert!(!body.contains("#["), "{name}: an attribute may rename a field, compare the JSON instead");
    body.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with("//"))
        .map(|l| l.trim_start_matches("pub ").split(':').next().unwrap().to_string())
        .collect()
}

#[test]
fn event_payloads_have_the_same_fields() {
    for (name, file) in [
        ("MountedCard", "src-tauri/src/commands.rs"),
        ("ActivityEntry", "src-tauri/src/state.rs"),
        ("Progress", "src-tauri/src/report.rs"),
        ("CardReady", "src-tauri/src/flows/drive.rs"),
        ("DrivePending", "src-tauri/src/flows/drive.rs"),
        ("PhotosReady", "src-tauri/src/flows/photos.rs"),
        ("DateGroup", "core/src/ingest.rs"),
    ] {
        assert_eq!(ts_fields(name), rust_fields(file, name), "{name}");
    }
}

/// The first string argument of each call that `is_call` accepts, in every file of `dir`.
fn event_names(dir: &str, is_call: fn(&str) -> bool) -> Names {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join(dir);
    let mut names = Names::new();
    for file in walk(&root) {
        let source = read(file.to_str().unwrap());
        for (at, _) in source.match_indices('(') {
            let argument = source[at + 1..].trim_start();
            if is_call(&source[..at]) && argument.starts_with('"') {
                names.insert(argument.split('"').nth(1).unwrap().to_string());
            }
        }
    }
    names
}

fn walk(dir: &Path) -> Vec<std::path::PathBuf> {
    let mut files = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap().flatten() {
        let path = entry.path();
        if path.is_dir() {
            files.extend(walk(&path));
        } else if path.extension().is_some_and(|e| e == "rs" || e == "ts" || e == "tsx") {
            files.push(path);
        }
    }
    files
}

#[test]
fn every_event_is_emitted_and_heard() {
    let emitted = event_names("src-tauri/src", |before| before.ends_with(".emit"));
    // listen("name", …) and listen<Payload>("name", …)
    let heard = event_names("src", |before| {
        before.rsplit_once("listen").is_some_and(|(_, ty)| ty.is_empty() || (ty.starts_with('<') && ty.ends_with('>')))
    });
    assert!(emitted.contains("drive-pending"), "found the events: {emitted:?}");
    assert_eq!(heard, emitted);
}

/// The app has no console, so a program it starts would open one that flashes.
#[test]
fn powershell_never_shows_a_window() {
    let mut found = 0;
    for file in ["core/src/ingest.rs", "src-tauri/src/volume.rs"] {
        for call in read(file).split("Command::new(\"powershell\")").skip(1) {
            let chain = call.split(';').next().unwrap();
            assert!(chain.contains(".creation_flags(CREATE_NO_WINDOW)"), "{file}: {chain}");
            found += 1;
        }
    }
    assert_eq!(found, 2);
}

/// A plain command runs on the main thread, and the window stands still until it is done.
#[test]
fn slow_commands_run_off_the_main_thread() {
    let source = read("src-tauri/src/commands.rs");
    for name in SLOW {
        let before = source.split(&format!("\npub fn {name}(")).next().unwrap();
        assert_eq!(before.lines().last(), Some("#[tauri::command(async)]"), "{name}");
    }
}

/// They ask the system about the drives, read many files, or wait for a share.
const SLOW: [&str; 7] =
    ["undo_last", "list_mounted_cards", "prepare_ingest", "run_ingest_now", "finish_drive", "eject_now", "dest_writable"];

/// What the window may load and run: only what is in the app, and only its own commands.
#[test]
fn the_window_loads_nothing_from_outside() {
    let conf: Value = serde_json::from_str(&read("src-tauri/tauri.conf.json")).unwrap();
    let csp = conf["app"]["security"]["csp"].as_str().expect("a content security policy");
    assert!(csp.starts_with("default-src 'none';"), "{csp}");
    for rule in csp.split(';').skip(1) {
        for source in rule.split_whitespace().skip(1) {
            assert!(["'self'", "'none'", "ipc:", "http://ipc.localhost"].contains(&source), "{source} in {rule}");
        }
    }
}

/// Save itself must stay on the main thread (it changes the Dock and the tray), so the slow
/// look at the watch folders has its own.
#[test]
fn save_leaves_the_watch_folders_to_another_thread() {
    let save = between(&read("src-tauri/src/commands.rs"), "pub fn save_config(", "\n}").to_string();
    assert!(save.contains("watchers::rebind_in_background(") && !save.contains("rebind_folders("), "{save}");
    let rebind = between(&read("src-tauri/src/watchers.rs"), "pub fn rebind_in_background(", "\n}").to_string();
    assert!(rebind.contains("thread::spawn(move || rebind_folders("), "{rebind}");
}
