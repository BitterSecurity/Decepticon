#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod owned;
mod quantum;
mod work;

fn main() {
    tauri::Builder::default()
        .manage(owned::OwnedRuntime::default())
        .manage(work::WorkRuntime::default())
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
            work::work_create,
            work::work_list,
            work::work_get,
            work::work_first_message,
            work::work_provision
        ])
        .run(tauri::generate_context!())
        .expect("Decepticon desktop failed to start");
}
