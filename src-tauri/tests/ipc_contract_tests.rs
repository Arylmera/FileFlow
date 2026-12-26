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

fn read(rel: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join(rel);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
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
