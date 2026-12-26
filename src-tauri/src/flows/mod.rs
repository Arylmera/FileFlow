//! What each kind of rule does when it runs. The watchers and the IPC commands start
//! these; none of them knows what triggered it.

pub mod drive;
pub mod folder;
pub mod photos;

use crate::state::AppState;
use crate::running::{folder_lock, Running};
use fileflow_core::config::{Destination, FolderRule};
use tauri::{AppHandle, Manager, Runtime};

fn folder_rule(app: &AppHandle<impl Runtime>, index: usize) -> Option<FolderRule> {
    app.state::<AppState>().snapshot().folders.get(index).cloned()
}

/// Run the folder rule at `index` for a watcher or the schedule, after its current run.
pub fn run_now(app: &AppHandle<impl Runtime>, index: usize) {
    let Some(rule) = folder_rule(app, index) else { return };
    let running = Running::wait(app, folder_lock(&rule));
    run_folder_rule(app, &rule, &running);
}

/// Start the folder rule at `index` for the user ("Run now"), unless it already runs.
pub fn start_folder_rule<R: Runtime>(app: &AppHandle<R>, index: usize) -> Result<(), String> {
    let rule = folder_rule(app, index).ok_or("this rule no longer exists")?;
    let running = Running::now(app, folder_lock(&rule))?;
    let app = app.clone();
    std::thread::spawn(move || run_folder_rule(&app, &rule, &running));
    Ok(())
}

/// Dispatch on the destination kind; a Photos rule with name-prompting surfaces the UI form.
fn run_folder_rule<R: Runtime>(app: &AppHandle<R>, rule: &FolderRule, running: &Running<R>) {
    // Find it again: the rules may have changed during the wait.
    let mut rules = app.state::<AppState>().snapshot().folders.into_iter().enumerate();
    let Some((index, rule)) = rules.find(|(_, r)| r.id == rule.id && running.is_for(&folder_lock(r))) else {
        return;
    };
    match rule.target {
        Destination::Folder { .. } => folder::run_folder_move(app, &rule),
        Destination::Photos { .. } => photos::run_photos_flow(app, index, &rule),
    }
}
