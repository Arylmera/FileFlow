//! The tray / menu-bar icon and its menu.

use crate::state::AppState;
use crate::{commands, flows, show_main};
use tauri::{
    menu::{Menu, MenuItem, PredefinedMenuItem},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
    Emitter, Manager,
};

pub const ID: &str = "main-tray";

pub fn build(app: &tauri::App) -> tauri::Result<()> {
    let show = MenuItem::with_id(app, "show", "Open FileFlow", true, None::<&str>)?;
    let pause =
        MenuItem::with_id(app, "toggle_pause", "Pause / Resume watchers", true, None::<&str>)?;
    let reveal_last =
        MenuItem::with_id(app, "reveal_last", "Show last destination", true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "quit", "Quit", true, None::<&str>)?;
    let sep = PredefinedMenuItem::separator(app)?;
    // Apple Photos only exists on macOS; don't offer the import elsewhere.
    #[cfg(target_os = "macos")]
    let menu = {
        let import_lr =
            MenuItem::with_id(app, "import_lr", "Import to Photos now", true, None::<&str>)?;
        Menu::with_items(app, &[&show, &reveal_last, &import_lr, &pause, &sep, &quit])?
    };
    #[cfg(not(target_os = "macos"))]
    let menu = Menu::with_items(app, &[&show, &reveal_last, &pause, &sep, &quit])?;

    TrayIconBuilder::with_id(ID)
        .icon(tauri::include_image!("icons/tray.png"))
        .icon_as_template(true)
        .tooltip("FileFlow")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id.as_ref() {
            "show" => show_main(app),
            "import_lr" => {
                let a = app.clone();
                std::thread::spawn(move || {
                    let folders = a.state::<AppState>().snapshot().folders;
                    for (i, r) in folders.iter().enumerate() {
                        if r.is_photos() {
                            flows::run_now(&a, i); // one after the other: they share Photos
                        }
                    }
                });
            }
            "toggle_pause" => {
                let st = app.state::<AppState>();
                let now = !st.is_paused();
                st.set_paused(now);
                let _ = app.emit("paused-changed", now);
            }
            "reveal_last" => {
                // The newest run that put files in a real folder (Photos has none).
                let last = app
                    .state::<AppState>()
                    .recent_runs(500)
                    .into_iter()
                    .find(|r| r.ok > 0 && r.flow != "photos");
                match last {
                    Some(r) => {
                        let _ = commands::reveal_in_finder(r.dest);
                    }
                    None => show_main(app),
                }
            }
            "quit" => app.exit(0),
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                show_main(tray.app_handle());
            }
        })
        .build(app)?;
    Ok(())
}
