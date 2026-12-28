mod auth;
mod game;
mod profiles;
mod settings;
mod update;

use settings::Settings;
use tauri::Manager;
use std::path::PathBuf;

#[derive(serde::Serialize)]
struct Paths {
    game: String,
    logs: String,
    java: String,
    version: &'static str,
}

fn paths() -> (PathBuf, PathBuf, PathBuf) {
    let d = settings::data_dir();
    (d.clone(), d.join("logs"), d.join("java"))
}

#[tauri::command]
fn load_settings() -> Settings {
    settings::load()
}

#[tauri::command]
fn save_settings(settings: Settings) -> Result<(), String> {
    settings::save(&settings)
}

#[tauri::command]
fn get_paths() -> Paths {
    let (g, l, j) = paths();
    Paths { game: g.display().to_string(), logs: l.display().to_string(), java: j.display().to_string(), version: env!("CARGO_PKG_VERSION") }
}

/// Opens one of our own folders in Explorer. Only fixed names are accepted, never a path from the page.
#[tauri::command]
fn open_folder(kind: String) -> Result<(), String> {
    let (g, l, _) = paths();
    let dir = match kind.as_str() {
        "game" => g,
        "logs" => l,
        _ => return Err("unknown folder".into()),
    };
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    std::process::Command::new("explorer").arg(&dir).spawn().map_err(|e| e.to_string())?;
    Ok(())
}

/// For testing: `pulseclient-launcher.exe --autostart` starts the saved version as soon as the page is ready.
#[tauri::command]
fn autostart() -> bool {
    std::env::args().any(|a| a == "--autostart")
}

/// The signed-in account (name and UUID only, never tokens), or null.
#[tauri::command]
fn account() -> Option<auth::Info> {
    auth::load().as_ref().map(auth::Info::from)
}

#[tauri::command]
async fn sign_in() -> Result<auth::Info, String> {
    auth::sign_in().await.map(|a| auth::Info::from(&a)).map_err(|f| f.msg)
}

#[tauri::command]
fn sign_in_cancel() {
    auth::cancel();
}

#[tauri::command]
async fn skin() -> Option<String> {
    auth::skin().await
}

#[tauri::command]
fn sign_out() {
    auth::sign_out();
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .manage(game::GameState::default())
        .setup(|app| {
            let handle = app.handle();
            if let Err(first) = game::open_main_window(handle) {
                // After a crash or a forced stop, WebView2's cache folder can stay unusable and the window
                // would never open again. Move it aside and try once more with a fresh one.
                let dir = app.path().app_local_data_dir()?.join("EBWebView");
                let aside = dir.with_file_name("EBWebView-broken");
                let _ = std::fs::remove_dir_all(&aside);
                if std::fs::rename(&dir, &aside).is_err() {
                    return Err(first.into());
                }
                game::open_main_window(handle)?;
            }
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            load_settings,
            save_settings,
            get_paths,
            open_folder,
            autostart,
            account,
            sign_in,
            sign_in_cancel,
            sign_out,
            skin,
            update::update_check,
            update::update_open,
            game::launch,
            game::stop_game,
            game::history,
            game::mods::mods_state,
            game::mods::mod_switch,
            game::mods::mod_search,
            game::mods::mod_install,
            game::mods::mod_remove,
            profiles::profiles_list,
            profiles::profile_options,
            profiles::profile_create,
            profiles::profile_rename,
            profiles::profile_delete,
            profiles::profile_folder
        ])
        .build(tauri::generate_context!())
        .expect("error while running PulseClient")
        .run(|app, event| {
            // the window may be closed while Minecraft runs: keep the launcher alive until the game ends
            if let tauri::RunEvent::ExitRequested { api, code: None, .. } = event {
                if app.state::<game::GameState>().busy() {
                    api.prevent_exit();
                }
            }
        });
}
