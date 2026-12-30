#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod chrome;
mod model_settings;
mod work;

use std::path::PathBuf;

use tauri::{Manager, path::BaseDirectory};

fn debug_work_server_binary(app: &tauri::App) -> Result<PathBuf, Box<dyn std::error::Error>> {
    if let Some(path) = std::env::var_os("DECEPTICON_DESKTOP_WORK_SERVER") {
        return Ok(std::fs::canonicalize(path)?);
    }
    let resource = app.path().resolve(
        if cfg!(windows) {
            "work_server.exe"
        } else {
            "work_server"
        },
        BaseDirectory::Resource,
    )?;
    if resource.is_file() {
        return Ok(resource);
    }
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let repo = manifest
        .ancestors()
        .nth(3)
        .ok_or("cannot locate repository root from Tauri manifest")?;
    let target = std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| repo.join("target"));
    for profile in ["debug", "release"] {
        let name = if cfg!(windows) {
            "work_server.exe"
        } else {
            "work_server"
        };
        let candidate = target.join(profile).join(name);
        if candidate.is_file() {
            return Ok(std::fs::canonicalize(candidate)?);
        }
    }
    Err(format!(
        "work_server binary not found; build runtime/quantum-agent work_server or set DECEPTICON_DESKTOP_WORK_SERVER (checked {})",
        resource.display()
    )
    .into())
}

fn release_work_server_binary(app: &tauri::App) -> Result<PathBuf, Box<dyn std::error::Error>> {
    Ok(app.path().resolve(
        if cfg!(windows) {
            "work_server.exe"
        } else {
            "work_server"
        },
        BaseDirectory::Resource,
    )?)
}

fn work_server_binary(app: &tauri::App) -> Result<PathBuf, Box<dyn std::error::Error>> {
    if cfg!(debug_assertions) {
        debug_work_server_binary(app)
    } else {
        release_work_server_binary(app)
    }
}

fn main() {
    let builder = tauri::Builder::default();
    #[cfg(windows)]
    let builder = builder.plugin(tauri_plugin_single_instance::init(|app, _, _| {
        if let Some(window) = app.get_webview_window("main") {
            let _ = window.show();
            let _ = window.unminimize();
            let _ = window.set_focus();
        }
    }));
    builder
        .setup(|app| {
            let binary = work_server_binary(app)?;
            if cfg!(debug_assertions) && !binary.is_file() {
                return Err(format!(
                    "work_server missing at {}; run scripts/desktop/dev-tauri.ps1 or build work_server",
                    binary.display()
                )
                .into());
            }
            let home = std::env::var_os("DECEPTICON_HOME")
                .map(std::path::PathBuf::from)
                .unwrap_or_else(|| {
                    dirs::home_dir()
                        .expect("home directory")
                        .join(".decepticon")
                });
            if !home.is_absolute() {
                return Err("DECEPTICON_HOME must be absolute".into());
            }
            app.manage(work::WorkRuntime::new(binary, home));
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            chrome::workspace_chrome,
            model_settings::model_settings,
            model_settings::model_save,
            work::work_create,
            work::work_list,
            work::work_get,
            work::work_first_message,
            work::work_provision,
            work::work_intake_send,
            work::work_timeline,
            work::work_intake_status,
            work::work_intake_turn,
            work::work_execution_record,
        ])
        .run(tauri::generate_context!())
        .expect("Decepticon desktop failed to start");
}
