//! May an automatic run start now? Pause, run window, and battery.

use crate::report::emit_activity;
use crate::state::AppState;
use chrono::Timelike;
use fileflow_core::config::AppSettings;
use std::sync::atomic::Ordering;
use tauri::{AppHandle, Manager, Runtime};

/// True if the schedule and power rule allow automatic runs right now.
pub fn schedule_open(cfg: &AppSettings) -> bool {
    let now = chrono::Local::now();
    cfg.in_run_window(now.hour() * 60 + now.minute()) && !(cfg.pause_on_battery && on_battery())
}

/// Gate for watcher-initiated work: paused → no; outside the run window / on battery →
/// no, but remember it so the schedule worker (`watchers.rs`) runs it when allowed.
pub fn auto_allowed(app: &AppHandle<impl Runtime>) -> bool {
    let st = app.state::<AppState>();
    if st.is_paused() {
        return false;
    }
    if schedule_open(&st.snapshot().app) {
        return true;
    }
    if !st.deferred.swap(true, Ordering::Relaxed) {
        emit_activity(app, "schedule", "held back until the run window opens / power is connected");
    }
    false
}

#[cfg(target_os = "macos")]
fn on_battery() -> bool {
    std::process::Command::new("pmset")
        .args(["-g", "batt"])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).contains("'Battery Power'"))
        .unwrap_or(false)
}

#[cfg(target_os = "windows")]
fn on_battery() -> bool {
    use windows_sys::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
    // SAFETY: a zeroed SYSTEM_POWER_STATUS is a valid out-param.
    let mut s: SYSTEM_POWER_STATUS = unsafe { std::mem::zeroed() };
    let ok = unsafe { GetSystemPowerStatus(&mut s) };
    ok != 0 && s.ACLineStatus == 0
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn on_battery() -> bool {
    false
}
