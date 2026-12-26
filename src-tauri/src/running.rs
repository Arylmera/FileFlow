//! One run at a time for each rule. "Run now", a watcher, the schedule, an undo and an erase
//! can all want the same files; whoever holds the rule's [`Running`] is alone with them.
//! Rules on one watch folder want the same files too, so they take turns (see [`folder_lock`]).

use crate::state::AppState;
use fileflow_core::config::FolderRule;
use fileflow_core::ingest::expand;
use std::path::PathBuf;
use tauri::{AppHandle, Manager, Runtime};

/// The key that a run of this folder rule holds: one for each folder, however it is typed
/// (`~`, a slash at the end, capitals). Only the text is compared, because a look at a share
/// that is gone takes many seconds; two paths joined by a link still count as two folders.
pub fn folder_lock(rule: &FolderRule) -> String {
    let path: PathBuf = expand(&rule.watch).components().collect();
    format!("folder:{}", path.to_string_lossy().to_lowercase())
}

/// The right to run one rule. It ends when this is dropped, also after a panic.
pub struct Running<R: Runtime> {
    app: AppHandle<R>,
    key: String,
}

impl<R: Runtime> Running<R> {
    /// For automatic work: wait for the current run, because it may have missed the files
    /// that caused this one.
    pub fn wait(app: &AppHandle<R>, key: String) -> Self {
        let st = app.state::<AppState>();
        let mut keys = st.running.lock().unwrap();
        while keys.contains(&key) {
            keys = st.run_ended.wait(keys).unwrap();
        }
        keys.insert(key.clone());
        Running { app: app.clone(), key }
    }

    /// For a request of the user: refuse when the rule already runs.
    pub fn now(app: &AppHandle<R>, key: String) -> Result<Self, String> {
        if !app.state::<AppState>().running.lock().unwrap().insert(key.clone()) {
            return Err("A rule is already working on these files. Try again when it is done.".into());
        }
        Ok(Running { app: app.clone(), key })
    }

    /// Whether this is the right to run the rule with that key.
    pub fn is_for(&self, key: &str) -> bool {
        self.key == key
    }
}

impl<R: Runtime> Drop for Running<R> {
    fn drop(&mut self) {
        let st = self.app.state::<AppState>();
        st.running.lock().unwrap_or_else(|e| e.into_inner()).remove(&self.key);
        st.run_ended.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::folder_lock;

    #[test]
    fn one_folder_has_one_key_however_it_is_typed() {
        let key = |watch: &str| folder_lock(&serde_json::from_value(serde_json::json!({ "watch": watch, "kind": "folder" })).unwrap());
        let home = fileflow_core::ingest::expand("~/In").display().to_string();
        assert_eq!(key("~/In"), key(&home));
        assert_eq!(key("~/In"), key("~/In/"));
        assert_eq!(key("~/In"), key("~/in"));
        assert_ne!(key("~/In"), key("~/In2"));
        #[cfg(windows)]
        assert_eq!(key("C:/a/b"), key("C:\\a\\b"));
    }
}
