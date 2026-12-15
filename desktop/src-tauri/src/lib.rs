//! TooDue for macOS: a thin Tauri shell around the bundled Svelte frontend.
//!
//! Adds what the web app can't do on its own: a menu bar icon, a global
//! quick-add shortcut, session-token storage in the Keychain, and opening
//! links in the default browser.

use std::sync::atomic::{AtomicBool, Ordering};

use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::TrayIconBuilder;
use tauri::{AppHandle, Emitter, Manager, RunEvent, WindowEvent};
use tauri_plugin_global_shortcut::{GlobalShortcutExt, ShortcutState};
use tauri_plugin_opener::OpenerExt;

const QUICK_ADD_SHORTCUT: &str = "CmdOrCtrl+Shift+Space";
const KEYCHAIN_SERVICE: &str = "com.toodue.mac";

/// One Keychain item per API server (the account is the API base URL), so a build
/// pointed at another server never sends it this server's session token. Debug
/// builds use their own items.
fn keychain_entry(api: &str) -> Result<keyring::Entry, String> {
    if api.is_empty() {
        return Err("missing API base".into());
    }
    let account = if cfg!(debug_assertions) { format!("dev:{api}") } else { api.to_string() };
    keyring::Entry::new(KEYCHAIN_SERVICE, &account).map_err(|e| e.to_string())
}

/// Keychain calls can block (a locked Keychain, an access prompt), so they run off
/// the main thread; the frontend serializes its writes.
async fn off_main<T: Send + 'static>(f: impl FnOnce() -> Result<T, String> + Send + 'static) -> Result<T, String> {
    tauri::async_runtime::spawn_blocking(f).await.map_err(|e| e.to_string())?
}

/// The saved session token for `api`, or None when signed out.
#[tauri::command]
async fn token_get(api: String) -> Result<Option<String>, String> {
    off_main(move || read_token(&api)).await
}

/// Saves the session token, or deletes it when `token` is None (sign-out).
#[tauri::command]
async fn token_set(api: String, token: Option<String>) -> Result<(), String> {
    off_main(move || write_token(&api, token)).await
}

fn read_token(api: &str) -> Result<Option<String>, String> {
    match keychain_entry(api)?.get_password() {
        Ok(token) => Ok(Some(token)),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(e) => Err(e.to_string()),
    }
}

fn write_token(api: &str, token: Option<String>) -> Result<(), String> {
    let entry = keychain_entry(api)?;
    match token {
        Some(token) => entry.set_password(&token).map_err(|e| e.to_string()),
        None => match entry.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(e.to_string()),
        },
    }
}

/// Opens an http(s) URL in the default browser (downloads, Google connect).
#[tauri::command]
fn open_external(app: AppHandle, url: String) -> Result<(), String> {
    let scheme = url.split_once(':').map(|(s, _)| s.to_ascii_lowercase()).unwrap_or_default();
    if scheme != "https" && scheme != "http" {
        return Err("only http(s) links can be opened".into());
    }
    app.opener().open_url(url, None::<&str>).map_err(|e| e.to_string())
}

/// Set by the shortcut or menu until the frontend takes it, so a request made while
/// the app is still starting up isn't lost.
static QUICK_ADD_PENDING: AtomicBool = AtomicBool::new(false);

#[tauri::command]
fn take_quick_add() -> bool {
    QUICK_ADD_PENDING.swap(false, Ordering::SeqCst)
}

fn show_main(app: &AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.unminimize();
        let _ = window.show();
        let _ = window.set_focus();
    }
}

/// Brings the window forward and asks the frontend to open Quick Add.
fn quick_add(app: &AppHandle) {
    QUICK_ADD_PENDING.store(true, Ordering::SeqCst);
    show_main(app);
    let _ = app.emit_to("main", "toodue://quick-add", ());
}

pub fn run() {
    let app = tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_window_state::Builder::default().build())
        .plugin(
            tauri_plugin_global_shortcut::Builder::new()
                .with_handler(|app, _shortcut, event| {
                    if event.state() == ShortcutState::Pressed {
                        quick_add(app);
                    }
                })
                .build(),
        )
        .invoke_handler(tauri::generate_handler![token_get, token_set, open_external, take_quick_add])
        .setup(|app| {
            // Another app may already own the shortcut; the app still works without it.
            if let Err(e) = app.global_shortcut().register(QUICK_ADD_SHORTCUT) {
                eprintln!("could not register {QUICK_ADD_SHORTCUT}: {e}");
            }

            let quick = MenuItem::with_id(app, "quick-add", "Quick Add Task", true, Some(QUICK_ADD_SHORTCUT))?;
            let open = MenuItem::with_id(app, "open", "Open TooDue", true, None::<&str>)?;
            let quit = MenuItem::with_id(app, "quit", "Quit TooDue", true, Some("CmdOrCtrl+Q"))?;
            let menu = Menu::with_items(app, &[&quick, &open, &PredefinedMenuItem::separator(app)?, &quit])?;
            TrayIconBuilder::with_id("main")
                .icon_templated(tauri::image::Image::from_bytes(include_bytes!("../icons/tray.png"))?)
                .tooltip("TooDue")
                .menu(&menu)
                .on_menu_event(|app, event| match event.id().as_ref() {
                    "quick-add" => quick_add(app),
                    "open" => show_main(app),
                    "quit" => app.exit(0),
                    _ => {}
                })
                .build(app)?;
            Ok(())
        })
        .on_window_event(|window, event| {
            // Closing the window hides it, like Mail or Reminders; Quit ends the app.
            if let WindowEvent::CloseRequested { api, .. } = event {
                if window.label() == "main" {
                    api.prevent_close();
                    let _ = window.hide();
                }
            }
        })
        .build(tauri::generate_context!())
        .expect("error while building TooDue");

    app.run(|app, event| {
        // Clicking the Dock icon brings the hidden window back.
        if let RunEvent::Reopen { .. } = event {
            show_main(app);
        }
    });
}
