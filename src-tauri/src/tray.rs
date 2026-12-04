//! Tray icon: record/stop, pause, show, quit; tooltip shows elapsed time.

use std::sync::Mutex;

use earwig_engine::EngineState;
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Manager, Wry};

use crate::AppState;

pub struct TrayItems {
    toggle: MenuItem<Wry>,
    pause: MenuItem<Wry>,
}

pub fn create(app: &AppHandle) -> tauri::Result<()> {
    let toggle = MenuItem::with_id(app, "toggle", "Start recording", true, None::<&str>)?;
    let pause = MenuItem::with_id(app, "pause", "Pause", false, None::<&str>)?;
    let show = MenuItem::with_id(app, "show", "Show Earwig", true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "quit", "Quit", true, None::<&str>)?;
    let sep = PredefinedMenuItem::separator(app)?;
    let menu = Menu::with_items(app, &[&toggle, &pause, &sep, &show, &quit])?;
    let mut b = TrayIconBuilder::with_id("main")
        .tooltip("Earwig")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id.as_ref() {
            "toggle" => crate::toggle_recording(app),
            "pause" => {
                let state = app.state::<AppState>();
                let _ = match state.recorder.state() {
                    EngineState::Recording => state.recorder.pause(),
                    EngineState::Paused => state.recorder.resume(),
                    _ => Ok(()),
                };
            }
            "show" => crate::show_window(app),
            "quit" => {
                let app = app.clone();
                std::thread::spawn(move || crate::quit(&app));
            }
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = event {
                crate::show_window(tray.app_handle());
            }
        });
    if let Some(icon) = app.default_window_icon() {
        b = b.icon(icon.clone());
    }
    b.build(app)?;
    app.manage(Mutex::new(TrayItems { toggle, pause }));
    Ok(())
}

fn fmt_elapsed(secs: f64) -> String {
    let s = secs as u64;
    format!("{}:{:02}:{:02}", s / 3600, (s / 60) % 60, s % 60)
}

pub fn update(app: &AppHandle, state: &EngineState, elapsed: Option<f64>) {
    let Some(items) = app.try_state::<Mutex<TrayItems>>() else { return };
    let Ok(items) = items.lock() else { return };
    let (toggle, pause, pause_enabled, tip) = match state {
        EngineState::Recording => (
            "Stop recording",
            "Pause",
            true,
            format!("Earwig — recording {}", elapsed.map(fmt_elapsed).unwrap_or_default()),
        ),
        EngineState::Paused => (
            "Stop recording",
            "Resume",
            true,
            format!("Earwig — paused {}", elapsed.map(fmt_elapsed).unwrap_or_default()),
        ),
        EngineState::Arming => ("Starting…", "Pause", false, "Earwig — starting".into()),
        EngineState::Finalizing => ("Saving…", "Pause", false, "Earwig — saving".into()),
        _ => ("Start recording", "Pause", false, "Earwig".into()),
    };
    let _ = items.toggle.set_text(toggle);
    let _ = items.toggle.set_enabled(!matches!(state, EngineState::Arming | EngineState::Finalizing));
    let _ = items.pause.set_text(pause);
    let _ = items.pause.set_enabled(pause_enabled);
    if let Some(tray) = app.tray_by_id("main") {
        let _ = tray.set_tooltip(Some(tip.trim_end()));
    }
}
