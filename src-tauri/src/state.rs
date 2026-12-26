//! Shared app state: the live config, where it persists, recent activity, and the
//! durable run history that powers the Flow map.

use crate::rule_ids;
use fileflow_core::config::{CardRule, Config, Destination, FolderRule};
use fileflow_core::folder::Moved;
use fileflow_core::ingest::{expand, IngestReport};
use fileflow_core::util::{keep_aside, write_atomic, Stamp};
use serde::{de::DeserializeOwned, Deserialize, Deserializer, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex};

const ACTIVITY_CAP: usize = 200;
const RUN_CAP: usize = 500;
/// What a copy of a file that can't be read is called: `config.damaged-1.toml`.
const DAMAGED: &str = "damaged";

#[derive(Clone, Serialize)]
pub struct ActivityEntry {
    pub flow: String,    // "drive" | "folder" | "photos"
    pub message: String,
    pub ts: String,      // local HH:MM:SS
}

/// One completed run of one rule. Persisted as a JSONL line beside the config so the
/// Flow map can show real counts + last-run health across restarts.
#[derive(Clone, Serialize, Deserialize)]
pub struct RunRecord {
    pub ts: String,       // RFC3339 (chrono::Local)
    pub flow: String,     // "drive" | "folder" | "photos"
    pub rule_key: String, // "card:{uuid}" | "folder:{id}" — joins a run back to its rule
    pub label: String,
    pub source: String,
    pub dest: String,
    pub ok: usize,        // copied / moved / imported
    pub skipped: usize,   // ingest skips; 0 elsewhere
    pub failed: usize,
    pub status: String,   // "ok" | "partial" | "failed"
    pub detail: String,
    #[serde(default)]
    pub bytes: u64,       // bytes written (copied/moved/imported)
    #[serde(default)]
    pub duration_ms: u64,
    /// Per-file failures, `name: error`, capped (see `report::MAX_ERRORS`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub errors: Vec<String>,
}

/// Run totals for one calendar month (`YYYY-MM`), for the Stats view.
#[derive(Clone, Default, Serialize)]
pub struct MonthStats {
    pub month: String,
    pub runs: usize,
    pub failed_runs: usize,
    pub drives: usize, // drive imports
    pub files: usize,
    pub bytes: u64,
    pub duration_ms: u64,
}

/// The last folder move per rule (so it can be undone) and the files an undo put back
/// (so the watcher leaves them alone). Persisted beside the config as `undo.json`.
#[derive(Default, Serialize, Deserialize)]
pub struct UndoStore {
    pub batches: HashMap<String, Vec<Moved>>, // rule_key -> last move
    /// With what each file was when it was put back. Older versions stored only the paths: those
    /// have no stamp until a run needs it (see [`AppState::ignored`]).
    #[serde(deserialize_with = "ignored_files")]
    pub ignored: HashMap<PathBuf, Option<Stamp>>,
}

/// Looks at no file: this runs before the window opens, and a share that is gone takes long.
fn ignored_files<'de, D: Deserializer<'de>>(from: D) -> Result<HashMap<PathBuf, Option<Stamp>>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Stored {
        Paths(Vec<PathBuf>),
        Stamps(HashMap<PathBuf, Option<Stamp>>),
    }
    Ok(match Stored::deserialize(from)? {
        Stored::Paths(paths) => paths.into_iter().map(|p| (p, None)).collect(),
        Stored::Stamps(stamps) => stamps,
    })
}

/// The files of one Photos rule that are dealt with but still in the watch folder: duplicates,
/// and files that the rule leaves in place. A run doesn't offer them again; nothing else may
/// follow from this list. Persisted by rule id beside the config as `photos.json`.
#[derive(Serialize, Deserialize)]
pub struct HandledFiles {
    /// What the rule said then. With another target the list no longer counts.
    target: Destination,
    files: HashMap<PathBuf, Stamp>,
}

type PhotosMemory = HashMap<String, HandledFiles>;

/// A drive that imported cleanly and is waiting for the user to answer an "Ask first"
/// erase/eject policy. Held in memory only: if the app quits first, the drive is simply
/// left intact — the safe outcome.
pub struct PendingDrive {
    pub rule: CardRule,
    pub volume_root: PathBuf,
    /// The verified import; its sources are exactly what an erase may delete.
    pub report: IngestReport,
}

pub struct AppState {
    pub config: Mutex<Config>,
    /// Pending drive confirmations, keyed by lowercased volume UUID.
    pub pending: Mutex<HashMap<String, PendingDrive>>,
    pub config_path: PathBuf,
    pub activity: Mutex<VecDeque<ActivityEntry>>,
    pub runs: Mutex<VecDeque<RunRecord>>,
    pub runs_path: PathBuf,
    /// When true, automatic (watcher-initiated) flows are skipped. Manual triggers ignore it.
    pub paused: AtomicBool,
    /// An automatic run was held back by the schedule/battery rule; run everything once
    /// the window opens.
    pub deferred: AtomicBool,
    pub undo: Mutex<UndoStore>,
    pub undo_path: PathBuf,
    photos: Mutex<PhotosMemory>,
    photos_path: PathBuf,
    /// Files that could not be read at the start and have no copy yet: they must not be written.
    unread: Mutex<HashSet<PathBuf>>,
    /// Why the files of an older version could not be converted at the start.
    unconverted: Option<String>,
    /// Keys of the rules that run now, and the signal that one ended (see `running.rs`).
    pub running: Mutex<HashSet<String>>,
    pub run_ended: Condvar,
}

/// What a file holds, or the default when there is none. A file that can't be read or
/// understood also gives the default, after a copy of it was put aside; `problem` then says
/// what happened, and `unread` gets the file when even the copy failed.
fn read_or_default<T: Default>(
    path: &Path,
    parse: impl Fn(&Path) -> Result<T, String>,
    problems: &mut Vec<String>,
    unread: &mut HashSet<PathBuf>,
) -> T {
    parse(path).unwrap_or_else(|e| {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        problems.push(match keep_aside(path, DAMAGED) {
            Ok(copy) => format!("{name} could not be read: {e}\n\nFileFlow kept a copy of it: {}", copy.display()),
            Err(copy_error) => {
                unread.insert(path.to_path_buf());
                format!("{name} could not be read ({e}) and not copied ({copy_error}). FileFlow will not write to it.")
            }
        });
        T::default()
    })
}

impl AppState {
    /// Load everything beside `config_path`. The list says what could not be read, for the user.
    pub fn open(config_path: PathBuf) -> (Self, Vec<String>) {
        let (mut problems, mut unread) = (Vec::new(), HashSet::new());
        let load = |p: &Path| Config::load(p).map_err(|e| e.to_string());
        let mut config = read_or_default(&config_path, load, &mut problems, &mut unread);
        let (runs_path, undo_path) = (config_path.with_file_name("runs.jsonl"), config_path.with_file_name("undo.json"));
        let mut undo = read_or_default(&undo_path, load_json, &mut problems, &mut unread);
        let photos = read_or_default(&config_path.with_file_name("photos.json"), load_json, &mut problems, &mut unread);
        let mut unconverted = None;
        if let Err(e) = rule_ids::convert(&mut config, &config_path, &runs_path, &mut undo, &undo_path) {
            problems.push(e.clone());
            unconverted = Some(e);
        }
        config.app.ensure_reachable();
        let mut state = AppState::new(config, config_path);
        state.undo = Mutex::new(undo);
        state.photos = Mutex::new(photos);
        state.unread = Mutex::new(unread);
        state.unconverted = unconverted;
        (state, problems)
    }

    /// Before a write: a file that could not be read must have its copy first.
    fn may_write(&self, path: &Path) -> Result<(), String> {
        let mut unread = self.unread.lock().unwrap();
        if unread.contains(path) {
            keep_aside(path, DAMAGED).map_err(|e| format!("{} can't be read or copied ({e}), so it is left as it is", path.display()))?;
            unread.remove(path);
        }
        Ok(())
    }

    /// Write `config` to disk and use it from now on.
    pub fn save_config(&self, mut config: Config) -> Result<(), String> {
        // A config with ids counts as converted, so the next start would not do the rest.
        if let Some(e) = &self.unconverted {
            return Err(format!(
                "{e}. Start FileFlow again, then change your rules. If this comes back and the file is runs.jsonl or \
                 undo.json, close FileFlow and move that file to another folder: it holds only the history or the last undo."
            ));
        }
        config.fill_ids();
        self.may_write(&self.config_path)?;
        config.save(&self.config_path).map_err(|e| e.to_string())?;
        *self.config.lock().unwrap() = config.clone();
        self.forget_photos(&config); // last: a run that ends now goes by the new config
        Ok(())
    }

    pub fn new(mut config: Config, config_path: PathBuf) -> Self {
        config.fill_ids();
        // runs.jsonl sits beside config.toml; seed memory from it so history survives restarts.
        let runs_path = config_path.with_file_name("runs.jsonl");
        let runs = load_runs(&runs_path);
        let undo_path = runs_path.with_file_name("undo.json");
        let undo = load_json(&undo_path).unwrap_or_default();
        let photos_path = runs_path.with_file_name("photos.json");
        let photos = load_json(&photos_path).unwrap_or_default();
        AppState {
            config: Mutex::new(config),
            pending: Mutex::new(HashMap::new()),
            config_path,
            activity: Mutex::new(VecDeque::new()),
            runs: Mutex::new(runs),
            runs_path,
            paused: AtomicBool::new(false),
            deferred: AtomicBool::new(false),
            undo: Mutex::new(undo),
            undo_path,
            photos: Mutex::new(photos),
            photos_path,
            unread: Mutex::default(),
            unconverted: None,
            running: Mutex::default(),
            run_ended: Condvar::new(),
        }
    }

    fn save_undo(&self, store: &UndoStore) {
        let _ = self.save_json(&self.undo_path, store); // logged
    }

    fn save_json(&self, path: &Path, value: &impl Serialize) -> Result<(), String> {
        serde_json::to_vec(value)
            .map_err(|e| e.to_string())
            .and_then(|bytes| self.may_write(path).map(|()| bytes))
            .and_then(|bytes| write_atomic(path, &bytes).map_err(|e| e.to_string()))
            .inspect_err(|e| tracing::warn!("could not save {}: {e}", path.display()))
    }

    /// The files that `rule`, as it is now, has already dealt with and left in place.
    pub fn handled_by_photos(&self, rule: &FolderRule) -> HashMap<PathBuf, Stamp> {
        let photos = self.photos.lock().unwrap();
        photos.get(&rule.id).filter(|h| h.target == rule.target).map(|h| h.files.clone()).unwrap_or_default()
    }

    /// Add to what [`Self::handled_by_photos`] returns. Files that are gone are dropped, but not
    /// when the whole watch folder is: a share that is away comes back. When the user changed
    /// the rule during its run, nothing is added.
    pub fn remember_photos(&self, rule: &FolderRule, files: Vec<(PathBuf, Stamp)>) -> Result<(), String> {
        if files.is_empty() {
            return Ok(());
        }
        let mut gone: Vec<PathBuf> = self.handled_by_photos(rule).into_keys().collect();
        gone.retain(|f| matches!(f.try_exists(), Ok(false)));
        if !expand(&rule.watch).is_dir() {
            gone.clear();
        }
        let mut photos = self.photos.lock().unwrap();
        if !self.snapshot().folders.iter().any(|r| r.id == rule.id && r.target == rule.target) {
            return Ok(());
        }
        let handled = photos
            .entry(rule.id.clone())
            .or_insert_with(|| HandledFiles { target: rule.target.clone(), files: HashMap::new() });
        if handled.target != rule.target {
            *handled = HandledFiles { target: rule.target.clone(), files: HashMap::new() };
        }
        handled.files.retain(|f, _| !gone.contains(f));
        handled.files.extend(files);
        self.save_json(&self.photos_path, &*photos)
    }

    /// A rule that is gone, or does something else with its files now, starts afresh.
    fn forget_photos(&self, config: &Config) {
        let mut photos = self.photos.lock().unwrap();
        let before = photos.len();
        photos.retain(|id, h| config.folders.iter().any(|r| r.id == *id && r.target == h.target));
        if photos.len() != before {
            let _ = self.save_json(&self.photos_path, &*photos); // logged
        }
    }

    /// Remember a rule's latest move as the one "Undo" reverts (replacing the previous).
    pub fn set_undo(&self, rule_key: &str, moves: Vec<Moved>) {
        let mut u = self.undo.lock().unwrap();
        u.batches.insert(rule_key.to_string(), moves);
        self.save_undo(&u);
    }

    /// A rule's last move. It stays in the store until [`Self::finish_undo`].
    pub fn last_move(&self, rule_key: &str) -> Option<Vec<Moved>> {
        self.undo.lock().unwrap().batches.get(rule_key).cloned()
    }

    /// After an undo: keep only what could not be put back, so it can be tried again.
    pub fn finish_undo(&self, rule_key: &str, left: Vec<Moved>) {
        let mut u = self.undo.lock().unwrap();
        if left.is_empty() {
            u.batches.remove(rule_key);
        } else {
            u.batches.insert(rule_key.to_string(), left);
        }
        self.save_undo(&u);
    }

    pub fn undo_keys(&self) -> Vec<String> {
        self.undo.lock().unwrap().batches.keys().cloned().collect()
    }

    /// Files that a run of `rule` must leave alone (an undo put them back). One from an older
    /// version counts as put back the way it is now; it is dropped when it is gone, but not when
    /// its folder is too: a share that is away comes back. The run looks at no file of another rule,
    /// which can be on such a share.
    pub fn ignored(&self, rule: &FolderRule) -> HashMap<PathBuf, Stamp> {
        let watch = expand(&rule.watch);
        let known = self.undo.lock().unwrap().ignored.clone();
        let unknown = known.iter().filter(|(p, s)| s.is_none() && p.starts_with(&watch));
        let unknown: Vec<_> = unknown.map(|(p, _)| p.clone()).collect();
        if unknown.is_empty() {
            return known.into_iter().filter_map(|(p, s)| Some((p, s?))).collect();
        }
        let now: Vec<_> = unknown.into_iter().map(|p| (Stamp::of(&p).ok(), p.parent().is_some_and(Path::is_dir), p)).collect();
        let mut u = self.undo.lock().unwrap();
        for (stamp, folder_is_there, path) in now {
            if u.ignored.get(&path) != Some(&None) {
                continue; // an undo put it back meanwhile
            }
            if stamp.is_none() && folder_is_there {
                u.ignored.remove(&path);
            } else {
                u.ignored.insert(path, stamp);
            }
        }
        self.save_undo(&u);
        u.ignored.iter().filter_map(|(p, s)| Some((p.clone(), (*s)?))).collect()
    }

    /// Add files to the ignore set. Entries for files that have since gone or changed (the
    /// user moved, deleted or replaced them) are pruned first — before, not after, so paths an undo
    /// is *about* to restore can be registered ahead of the files arriving.
    pub fn add_ignored(&self, paths: impl IntoIterator<Item = (PathBuf, Stamp)>) {
        let mut u = self.undo.lock().unwrap();
        u.ignored.retain(|p, stamp| stamp.is_none_or(|s| s.matches(p)));
        u.ignored.extend(paths.into_iter().map(|(p, stamp)| (p, Some(stamp))));
        self.save_undo(&u);
    }

    /// Month-by-month totals over the *whole* run history file (not just the capped
    /// in-memory window), newest month first.
    pub fn stats(&self) -> Vec<MonthStats> {
        let Ok(file) = std::fs::File::open(&self.runs_path) else {
            return Vec::new();
        };
        let mut months: BTreeMap<String, MonthStats> = BTreeMap::new();
        for r in std::io::BufReader::new(file)
            .lines()
            .map_while(Result::ok)
            .filter_map(|l| serde_json::from_str::<RunRecord>(&l).ok())
        {
            let month = r.ts.get(..7).unwrap_or("").to_string();
            let m = months.entry(month.clone()).or_insert_with(|| MonthStats { month, ..Default::default() });
            m.runs += 1;
            m.failed_runs += usize::from(r.status == "failed");
            m.drives += usize::from(r.flow == "drive");
            m.files += r.ok;
            m.bytes += r.bytes;
            m.duration_ms += r.duration_ms;
        }
        months.into_values().rev().collect()
    }

    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::Relaxed)
    }

    pub fn set_paused(&self, paused: bool) {
        self.paused.store(paused, Ordering::Relaxed);
    }

    /// Snapshot the current config (clone) so callers don't hold the lock across work.
    pub fn snapshot(&self) -> Config {
        self.config.lock().unwrap().clone()
    }

    pub fn push_activity(&self, entry: ActivityEntry) {
        let mut a = self.activity.lock().unwrap();
        a.push_back(entry);
        while a.len() > ACTIVITY_CAP {
            a.pop_front();
        }
    }

    /// Most-recent-first, capped at `limit`.
    pub fn recent_activity(&self, limit: usize) -> Vec<ActivityEntry> {
        let a = self.activity.lock().unwrap();
        a.iter().rev().take(limit).cloned().collect()
    }

    /// Record a completed run: append one JSONL line and keep the capped in-memory copy.
    /// A file-append failure is logged, not fatal — the in-memory copy still updates.
    pub fn push_run(&self, rec: RunRecord) {
        if let Ok(line) = serde_json::to_string(&rec) {
            match std::fs::OpenOptions::new().create(true).append(true).open(&self.runs_path) {
                Ok(mut f) => {
                    let _ = writeln!(f, "{line}");
                }
                Err(e) => tracing::warn!("could not append run history: {e}"),
            }
        }
        let mut runs = self.runs.lock().unwrap();
        runs.push_back(rec);
        while runs.len() > RUN_CAP {
            runs.pop_front();
        }
    }

    /// Most-recent-first, capped at `limit`.
    pub fn recent_runs(&self, limit: usize) -> Vec<RunRecord> {
        let r = self.runs.lock().unwrap();
        r.iter().rev().take(limit).cloned().collect()
    }
}

/// Read `undo.json` or `photos.json`; a missing file is an empty store.
fn load_json<T: Default + DeserializeOwned>(path: &Path) -> Result<T, String> {
    match std::fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| e.to_string()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(T::default()),
        Err(e) => Err(e.to_string()),
    }
}

/// Read `runs.jsonl`, skipping any unparseable line, keeping the most recent `RUN_CAP`.
/// A missing file is the normal first-run case and yields an empty history.
fn load_runs(path: &Path) -> VecDeque<RunRecord> {
    let Ok(file) = std::fs::File::open(path) else {
        return VecDeque::new();
    };
    let mut runs: VecDeque<RunRecord> = std::io::BufReader::new(file)
        .lines()
        .map_while(Result::ok)
        .filter_map(|l| serde_json::from_str(&l).ok())
        .collect();
    while runs.len() > RUN_CAP {
        runs.pop_front();
    }
    runs
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec(i: usize) -> RunRecord {
        RunRecord {
            ts: format!("2026-06-22T10:00:{i:02}+02:00"),
            flow: "folder".into(),
            rule_key: format!("folder:/w/{i}"),
            label: format!("rule {i}"),
            source: "~/in".into(),
            dest: "~/out".into(),
            ok: i,
            skipped: 0,
            failed: 0,
            status: "ok".into(),
            detail: "moved".into(),
            bytes: 10,
            duration_ms: 5,
            errors: vec![],
        }
    }

    #[test]
    fn runs_round_trip_through_jsonl_and_cap() {
        let dir = tempfile::tempdir().unwrap();
        let cfg_path = dir.path().join("config.toml");
        let state = AppState::new(Config::default(), cfg_path);

        // Append more than the cap; memory keeps the last RUN_CAP.
        let total = RUN_CAP + 50;
        for i in 0..total {
            state.push_run(rec(i));
        }
        assert_eq!(state.runs.lock().unwrap().len(), RUN_CAP);
        let recent = state.recent_runs(3);
        assert_eq!(recent[0].ok, total - 1, "most-recent first");

        // Reload from disk: same cap, oldest dropped (the file holds all lines, loader caps).
        let reloaded = load_runs(&state.runs_path);
        assert_eq!(reloaded.len(), RUN_CAP);
        assert_eq!(reloaded.back().unwrap().ok, total - 1);
        assert_eq!(reloaded.front().unwrap().ok, total - RUN_CAP);

        // Stats read the whole file, not the capped window.
        let stats = state.stats();
        assert_eq!(stats.len(), 1);
        assert_eq!(stats[0].month, "2026-06");
        assert_eq!(stats[0].runs, total);
        assert_eq!(stats[0].bytes, 10 * total as u64);
    }

    fn watching(folder: &Path) -> FolderRule {
        serde_json::from_value(serde_json::json!({ "watch": folder, "kind": "folder" })).unwrap()
    }

    #[test]
    fn undo_store_persists_and_prunes_ignored() {
        let dir = tempfile::tempdir().unwrap();
        let cfg_path = dir.path().join("config.toml");
        let kept = dir.path().join("kept.jpg");
        std::fs::write(&kept, b"x").unwrap();
        let state = AppState::new(Config::default(), cfg_path.clone());
        state.set_undo("folder:/w", vec![Moved { src: "/a".into(), dest: "/b".into() }]);
        let stamp = Stamp::of(&kept).unwrap();
        state.add_ignored([(kept.clone(), stamp), (dir.path().join("gone.jpg"), stamp)]);

        let reloaded = AppState::new(Config::default(), cfg_path);
        assert_eq!(reloaded.undo_keys(), vec!["folder:/w".to_string()]);
        let anywhere = watching(dir.path());
        assert_eq!(reloaded.ignored(&anywhere).len(), 2, "persisted, incl. a not-yet-restored path");
        reloaded.add_ignored([]);
        assert_eq!(reloaded.ignored(&anywhere), HashMap::from([(kept.clone(), stamp)]), "vanished paths pruned on the next add");
        let batch = reloaded.last_move("folder:/w").unwrap();
        reloaded.finish_undo("folder:/w", batch.clone());
        assert_eq!(reloaded.last_move("folder:/w"), Some(batch), "what is left can be tried again");
        reloaded.finish_undo("folder:/w", vec![]);
        assert!(reloaded.last_move("folder:/w").is_none(), "a complete undo is one-shot");
    }

    #[test]
    fn the_ignored_files_of_an_older_version_are_still_ignored() {
        let dir = tempfile::tempdir().unwrap();
        let kept = dir.path().join("kept.jpg");
        std::fs::write(&kept, b"x").unwrap();
        let old = serde_json::json!({ "batches": {}, "ignored": [kept, dir.path().join("gone.jpg")] });
        std::fs::write(dir.path().join("undo.json"), old.to_string()).unwrap();
        let (state, problems) = AppState::open(dir.path().join("config.toml"));
        assert!(problems.is_empty(), "{problems:?}");
        // The start looks at none of them: they can be on a share that gives no answer.
        assert!(state.undo.lock().unwrap().ignored.values().all(Option::is_none));
        assert_eq!(state.undo.lock().unwrap().ignored.len(), 2);
        // Nor does the run of a rule on another folder.
        assert!(state.ignored(&watching(&dir.path().join("other"))).is_empty());
        assert_eq!(state.undo.lock().unwrap().ignored.len(), 2);
        assert_eq!(state.ignored(&watching(dir.path())), HashMap::from([(kept.clone(), Stamp::of(&kept).unwrap())]));
    }

    #[test]
    fn an_ignored_file_on_a_share_that_is_away_stays_ignored() {
        let dir = tempfile::tempdir().unwrap();
        let (share, away) = (dir.path().join("share"), dir.path().join("away"));
        std::fs::create_dir(&away).unwrap();
        std::fs::write(away.join("kept.jpg"), b"x").unwrap();
        let kept = share.join("kept.jpg");
        let old = serde_json::json!({ "batches": {}, "ignored": [kept] });
        std::fs::write(dir.path().join("undo.json"), old.to_string()).unwrap();
        let (state, _) = AppState::open(dir.path().join("config.toml"));
        assert!(state.ignored(&watching(&share)).is_empty());
        state.add_ignored([]); // writes the file
        std::fs::rename(&away, &share).unwrap();
        let (state, _) = AppState::open(dir.path().join("config.toml"));
        assert_eq!(state.ignored(&watching(&share)).into_keys().collect::<Vec<_>>(), [kept]);
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<_> =
            std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        names.sort();
        names
    }

    #[test]
    fn a_damaged_file_is_kept_aside_before_anything_overwrites_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "[[card]]\nuuid = \"half a ru").unwrap();
        std::fs::write(dir.path().join("undo.json"), "{\"batches\":").unwrap();

        // Two starts in a row make one copy, not two.
        AppState::open(path.clone());
        let (state, problems) = AppState::open(path.clone());
        assert_eq!(problems.len(), 2, "{problems:?}");
        assert!(problems[0].starts_with("config.toml could not be read: "), "{}", problems[0]);
        assert!(state.snapshot().cards.is_empty());
        let all = ["config.damaged-1.toml", "config.toml", "undo.damaged-1.json", "undo.json"];
        assert_eq!(names(dir.path()), all);

        state.save_config(Config::default()).unwrap();
        state.set_undo("folder:/w", vec![]);
        let copy = std::fs::read_to_string(dir.path().join("config.damaged-1.toml")).unwrap();
        assert_eq!(copy, "[[card]]\nuuid = \"half a ru");
        assert_eq!(std::fs::read_to_string(dir.path().join("undo.damaged-1.json")).unwrap(), "{\"batches\":");
        assert!(AppState::open(path).1.is_empty(), "both files are good again");
        assert_eq!(names(dir.path()), all, "no temporary file stays");
    }

    #[test]
    fn a_file_that_cannot_even_be_copied_is_never_written() {
        // A folder in the place of the file: reading it and copying it both fail.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::create_dir(&path).unwrap();
        let (state, problems) = AppState::open(path.clone());
        assert!(problems[0].ends_with("FileFlow will not write to it."), "{problems:?}");
        assert!(state.save_config(Config::default()).unwrap_err().ends_with("so it is left as it is"));
        assert!(path.is_dir());
    }

    #[test]
    fn a_missing_file_is_the_first_start_and_no_problem() {
        let dir = tempfile::tempdir().unwrap();
        assert!(AppState::open(dir.path().join("config.toml")).1.is_empty());
        assert!(names(dir.path()).is_empty());
    }
}
