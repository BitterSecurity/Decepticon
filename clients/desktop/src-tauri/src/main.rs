#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod owned;
mod quantum;
mod settings;
mod work;

use tauri::{Manager, path::BaseDirectory};

fn main() {
    tauri::Builder::default()
        .manage(owned::OwnedRuntime::default())
        .setup(|app| {
            #[cfg(windows)]
            if let Some(window) = app.get_webview_window("main") {
                window.set_decorations(false)?;
            }
            let binary = app.path().resolve(
                if cfg!(windows) {
                    "work_server.exe"
                } else {
                    "work_server"
                },
                BaseDirectory::Resource,
            )?;
            app.manage(work::WorkRuntime::with_resource(binary));
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            owned::owned_connect,
            owned::owned_sessions,
            owned::owned_transcript,
            owned::owned_start_planning,
            owned::owned_run_status,
            owned::owned_cancel_run,
            owned::owned_status,
            owned::owned_disconnect,
            owned::owned_forget_exited,
            settings::connection_status,
            settings::connection_save,
            work::work_create,
            work::work_list,
            work::work_get,
            work::work_first_message,
            work::work_provision,
            work::work_intake_send,
            work::work_timeline,
            work::work_roe_propose,
            work::work_roe_latest,
            work::work_roe_approve,
            work::work_roe_approval,
            work::work_run_observe,
            work::work_run_history,
            work::work_finding_detail,
            work::work_evidence_detail,
            work::work_browser_frame_detail,
            work::work_instrument_get,
            work::work_instrument_set,
            work::work_run_start,
            work::work_run_start_status,
        ])
        .run(tauri::generate_context!())
        .expect("Decepticon desktop failed to start");
}
