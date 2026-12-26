//! One run at a time for each rule. "Run now", a watcher, the schedule, an undo and an erase
//! can all want the same files; whoever holds the rule's [`Running`] is alone with them.
//! Rules on one watch folder want the same files too, so they take turns (see [`folder_lock`]).

use crate::state::AppState;
use fileflow_core::config::FolderRule;
use tauri::{AppHandle, Manager, Runtime};

/// The key that a run of this folder rule holds.
pub fn folder_lock(rule: &FolderRule) -> String {
    format!("folder:{}", rule.watch)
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
