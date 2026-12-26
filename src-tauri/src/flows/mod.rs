//! What each kind of rule does when it runs. The watchers and the IPC commands start
//! these; none of them knows what triggered it.

pub mod drive;
pub mod folder;
pub mod photos;

use crate::state::AppState;
use fileflow_core::config::Destination;
use tauri::{AppHandle, Manager, Runtime};

/// Run the folder rule at `index`, dispatching on its destination kind. Public for
/// the manual "Run now" trigger; a Photos rule with name-prompting surfaces the UI form.
pub fn run_now(app: &AppHandle<impl Runtime>, index: usize) {
    let Some(rule) = app.state::<AppState>().snapshot().folders.get(index).cloned() else {
        return;
    };
    match rule.target {
        Destination::Folder { .. } => folder::run_folder_move(app, &rule),
        Destination::Photos { .. } => photos::run_photos_flow(app, index, &rule),
    }
}
