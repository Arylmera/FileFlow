//! Folder rules used to be known by their watch folder, so two rules on one folder shared
//! their history and their undo. Each rule now has its own `id`. This converts the files of
//! an older version, once, and keeps a copy of each file it changes.

use crate::report::{folder_key, RunTarget};
use crate::state::UndoStore;
use fileflow_core::config::{Config, Destination, FolderRule};
use fileflow_core::folder::Moved;
use fileflow_core::ingest::expand;
use fileflow_core::util::{keep_aside, write_atomic};
use std::collections::BTreeMap;
use std::path::Path;

/// What a copy of the older file is called: `config.before-ids-1.toml`.
const COPY: &str = "before-ids";

/// Give every rule in `config` an id and move the history and undo of rules that shared a
/// folder to the rule they belong to. The config is written last: after an error or a crash
/// the next start does the rest, and a step already done changes nothing.
pub fn convert(
    config: &mut Config,
    config_path: &Path,
    runs_path: &Path,
    undo: &mut UndoStore,
    undo_path: &Path,
) -> Result<(), String> {
    // Only rules that never had an id can have shared a key.
    let mut by_watch: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    for (i, rule) in config.folders.iter().enumerate() {
        by_watch.entry(rule.watch.clone()).or_default().push(i);
    }
    by_watch.retain(|_, rules| rules.len() > 1 && rules.iter().all(|&i| config.folders[i].id.is_empty()));

    if !config.fill_ids() {
        return Ok(());
    }
    let shared: BTreeMap<String, Vec<&FolderRule>> = by_watch
        .into_iter()
        .map(|(watch, rules)| (format!("folder:{watch}"), rules.into_iter().map(|i| &config.folders[i]).collect()))
        .collect();
    let failed = |path: &Path, e: std::io::Error| format!("could not convert {}: {e}", path.display());
    convert_runs(runs_path, &shared).map_err(|e| failed(runs_path, e))?;
    convert_undo(undo, undo_path, &shared).map_err(|e| failed(undo_path, e))?;
    keep_aside(config_path, COPY).map_err(|e| failed(config_path, e))?;
    config.save(config_path).map_err(|e| format!("could not convert {}: {e}", config_path.display()))
}

/// The one rule that `fits`; none when it could be several.
fn only<'a>(rules: &[&'a FolderRule], fits: impl Fn(&FolderRule) -> bool) -> Option<&'a FolderRule> {
    let mut found = rules.iter().filter(|r| fits(r));
    found.next().filter(|_| found.next().is_none()).copied()
}

/// The new key for something the rules behind `old_key` shared. With no clear owner it goes to
/// a key of no rule, so that it never counts for, or undoes the work of, the wrong one.
fn new_key(old_key: &str, owner: Option<&FolderRule>) -> String {
    owner.map_or_else(|| format!("{old_key}#unknown"), folder_key)
}

/// Lines that are damaged or belong to another rule stay as they are, byte for byte.
fn convert_runs(path: &Path, shared: &BTreeMap<String, Vec<&FolderRule>>) -> std::io::Result<()> {
    if shared.is_empty() || !path.exists() {
        return Ok(());
    }
    let old = std::fs::read(path)?;
    let mut new = Vec::with_capacity(old.len());
    for line in old.split_inclusive(|b| *b == b'\n') {
        match convert_line(line, shared) {
            Some(converted) => {
                new.extend(converted.into_bytes());
                new.push(b'\n');
            }
            None => new.extend(line),
        }
    }
    if new == old {
        return Ok(());
    }
    keep_aside(path, COPY)?;
    write_atomic(path, &new)
}

fn convert_line(line: &[u8], shared: &BTreeMap<String, Vec<&FolderRule>>) -> Option<String> {
    let mut run: serde_json::Value = serde_json::from_slice(line).ok()?;
    let old_key = run.get("rule_key")?.as_str()?.to_string();
    let rules = shared.get(&old_key)?;
    let is = |field: &str, value: &str| run[field].as_str() == Some(value);
    let same_dest = |r: &FolderRule| is("dest", &RunTarget::folder(r).dest);
    let owner = only(rules, |r| same_dest(r) && is("label", &RunTarget::folder(r).label))
        .or_else(|| only(rules, same_dest)); // the label was changed since
    let key = new_key(&old_key, owner);
    (key != old_key).then(|| {
        run["rule_key"] = key.into();
        run.to_string()
    })
}

fn convert_undo(
    undo: &mut UndoStore,
    path: &Path,
    shared: &BTreeMap<String, Vec<&FolderRule>>,
) -> std::io::Result<()> {
    let moved_by = |r: &FolderRule, moves: &[Moved]| match &r.target {
        Destination::Folder { dest, .. } => moves.iter().all(|m| m.dest.starts_with(expand(dest))),
        Destination::Photos { .. } => false,
    };
    let mut changed = false;
    for (old_key, rules) in shared {
        let Some(moves) = undo.batches.get(old_key) else { continue };
        let key = new_key(old_key, only(rules, |r| moved_by(r, moves)));
        if key != *old_key {
            let moves = undo.batches.remove(old_key).unwrap_or_default();
            undo.batches.insert(key, moves);
            changed = true;
        }
    }
    if !changed {
        return Ok(());
    }
    keep_aside(path, COPY)?;
    write_atomic(path, &serde_json::to_vec(undo)?)
}

#[cfg(test)]
mod tests {
    use crate::state::{AppState, RunRecord};
    use fileflow_core::config::Config;
    use serde_json::json;
    use std::path::Path;

    const CONFIG: &str = r#"# my notes
[[folder]]
label = "Photos"
watch = "/in"
kind = "folder"
dest = "/photos"

[[folder]]
label = "Documents"
watch = "/in"
kind = "folder"
dest = "/docs"

[[folder]]
label = "Alone"
watch = "/other"
kind = "folder"
dest = "/docs"
"#;

    fn run(key: &str, label: &str, dest: &str) -> String {
        json!({ "ts": "2026-01-02T03:04:05+00:00", "flow": "folder", "rule_key": key, "label": label, "source": "",
                "dest": dest, "ok": 1, "skipped": 0, "failed": 0, "status": "ok", "detail": "", "future": 7 })
        .to_string()
    }

    /// The files of an older version, with a damaged line in the history.
    fn older(dir: &Path) -> String {
        let runs = [
            run("folder:/in", "Photos", "/photos"),
            run("folder:/in", "Documents", "/docs"),
            "{\"ts\":\"cut off".to_string(),
            run("folder:/in", "An older name", "/docs"),
            run("folder:/in", "Gone", "/gone"),
            run("folder:/other", "Alone", "/docs"),
        ]
        .join("\n");
        std::fs::write(dir.join("config.toml"), CONFIG).unwrap();
        std::fs::write(dir.join("runs.jsonl"), &runs).unwrap();
        let undo = json!({ "batches": { "folder:/in": [{ "src": "/in/a", "dest": "/docs/2026/a" }] }, "ignored": [] });
        std::fs::write(dir.join("undo.json"), undo.to_string()).unwrap();
        runs
    }

    fn files(dir: &Path) -> Vec<(String, Vec<u8>)> {
        let mut all: Vec<_> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap())
            .map(|e| (e.file_name().into_string().unwrap(), std::fs::read(e.path()).unwrap()))
            .collect();
        all.sort();
        all
    }

    fn run_keys(runs: &[RunRecord]) -> Vec<&str> {
        runs.iter().rev().map(|r| r.rule_key.as_str()).collect()
    }

    #[test]
    fn rules_that_shared_a_folder_get_their_own_history_and_undo() {
        let dir = tempfile::tempdir().unwrap();
        let runs = older(dir.path());
        let (state, problems) = AppState::open(dir.path().join("config.toml"));
        assert!(problems.is_empty(), "{problems:?}");

        let ids: Vec<_> = state.snapshot().folders.iter().map(|f| f.id.clone()).collect();
        assert_eq!(ids, ["/in", "/in#2", "/other"]);
        let keys = ["folder:/in", "folder:/in#2", "folder:/in#2", "folder:/in#unknown", "folder:/other"];
        assert_eq!(run_keys(&state.recent_runs(99)), keys);
        assert_eq!(state.undo_keys(), ["folder:/in#2"], "the undo belongs to the rule that moved the file");

        // The damaged line, the unknown field and a copy of each old file are still there.
        let read = |name: &str| std::fs::read_to_string(dir.path().join(name)).unwrap();
        assert!(read("runs.jsonl").contains("{\"ts\":\"cut off\n"));
        assert_eq!(read("runs.jsonl").matches("\"future\":7").count(), 5);
        assert_eq!(read("config.before-ids-1.toml"), CONFIG);
        assert_eq!(read("runs.before-ids-1.jsonl"), runs);
        assert!(read("undo.before-ids-1.json").contains("\"folder:/in\""));

        // A second start changes nothing, also when the first one stopped before the config.
        let done = files(dir.path());
        AppState::open(dir.path().join("config.toml"));
        assert_eq!(files(dir.path()), done);
        std::fs::write(dir.path().join("config.toml"), CONFIG).unwrap();
        AppState::open(dir.path().join("config.toml"));
        assert_eq!(files(dir.path()), done);
    }

    #[test]
    fn a_damaged_file_is_not_converted_and_not_lost() {
        // Damaged rules: nobody knows who owns the history, so it stays as it is.
        let dir = tempfile::tempdir().unwrap();
        let runs = older(dir.path());
        std::fs::write(dir.path().join("config.toml"), "[[folder]").unwrap();
        let (_, problems) = AppState::open(dir.path().join("config.toml"));
        assert_eq!(problems.len(), 1);
        assert_eq!(std::fs::read_to_string(dir.path().join("runs.jsonl")).unwrap(), runs);
        assert_eq!(std::fs::read(dir.path().join("config.damaged-1.toml")).unwrap(), b"[[folder]");

        // Damaged undo: the rest is converted.
        let dir = tempfile::tempdir().unwrap();
        older(dir.path());
        std::fs::write(dir.path().join("undo.json"), "{").unwrap();
        let (state, problems) = AppState::open(dir.path().join("config.toml"));
        assert_eq!(problems.len(), 1);
        assert_eq!(state.recent_runs(99)[2].rule_key, "folder:/in#2");
        assert_eq!(std::fs::read(dir.path().join("undo.damaged-1.json")).unwrap(), b"{");
    }

    #[test]
    fn a_step_that_fails_is_reported_and_done_at_the_next_start() {
        let dir = tempfile::tempdir().unwrap();
        let runs = older(dir.path());
        // A folder in the place of the history: it can't be read.
        std::fs::remove_file(dir.path().join("runs.jsonl")).unwrap();
        std::fs::create_dir(dir.path().join("runs.jsonl")).unwrap();
        let (state, problems) = AppState::open(dir.path().join("config.toml"));
        assert!(problems[0].starts_with("could not convert "), "{problems:?}");
        assert_eq!(state.snapshot().folders[1].id, "/in#2", "the rules work all the same");
        // A save would write the ids, and then the next start would leave out the rest.
        assert!(state.save_config(state.snapshot()).unwrap_err().starts_with("could not convert "));
        assert_eq!(std::fs::read_to_string(dir.path().join("config.toml")).unwrap(), CONFIG);

        // What the message advises: without the file, a start does the rest and a save works.
        std::fs::remove_dir(dir.path().join("runs.jsonl")).unwrap();
        let (state, problems) = AppState::open(dir.path().join("config.toml"));
        assert!(problems.is_empty() && state.save_config(state.snapshot()).is_ok());

        // And with the file that can be read again.
        std::fs::write(dir.path().join("config.toml"), CONFIG).unwrap();
        older(dir.path());
        std::fs::write(dir.path().join("runs.jsonl"), runs).unwrap();
        let (state, problems) = AppState::open(dir.path().join("config.toml"));
        assert!(problems.is_empty());
        assert_eq!(state.recent_runs(99)[2].rule_key, "folder:/in#2");
    }

    #[test]
    fn rules_with_an_id_keep_it_and_every_rule_gets_its_own() {
        let mut c: Config = serde_json::from_value(json!({ "folder": [
            { "watch": "/a", "kind": "folder" },
            { "id": "/a", "watch": "/b", "kind": "folder" },
            { "id": "/a", "watch": "/c", "kind": "folder" },
            { "watch": "/a", "kind": "folder" },
        ]}))
        .unwrap();
        assert!(c.fill_ids());
        let ids: Vec<_> = c.folders.iter().map(|f| f.id.as_str()).collect();
        assert_eq!(ids, ["/a#2", "/a", "/c", "/a#3"]);
        assert!(!c.fill_ids(), "a second time changes nothing");
    }
}
