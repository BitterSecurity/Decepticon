#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod work;

use tauri::{Manager, path::BaseDirectory};

fn main() {
    let builder = tauri::Builder::default().plugin(tauri_plugin_dialog::init());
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
            let binary = if cfg!(debug_assertions) {
                if let Some(path) = std::env::var_os("DECEPTICON_DESKTOP_WORK_SERVER") {
                    std::fs::canonicalize(path)?
                } else {
                    app.path().resolve(
                        if cfg!(windows) {
                            "work_server.exe"
                        } else {
                            "work_server"
                        },
                        BaseDirectory::Resource,
                    )?
                }
            } else {
                app.path().resolve(
                    if cfg!(windows) {
                        "work_server.exe"
                    } else {
                        "work_server"
                    },
                    BaseDirectory::Resource,
                )?
            };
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
            work::work_create,
            work::work_list,
            work::work_get,
            work::work_first_message,
            work::work_provision,
            work::work_intake_send,
            work::work_timeline,
            work::work_intake_status,
            work::work_latest_turn,
            work::work_roe_propose,
            work::work_roe_latest,
            work::work_roe_receipt,
            work::work_roe_approve,
        ])
        .run(tauri::generate_context!())
        .expect("Decepticon desktop failed to start");
}
