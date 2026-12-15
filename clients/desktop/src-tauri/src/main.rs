#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod owned;
mod quantum;

fn main() {
    tauri::Builder::default()
        .invoke_handler(tauri::generate_handler![
            quantum::quantum_status,
            quantum::quantum_sessions,
            quantum::quantum_transcript
        ])
        .run(tauri::generate_context!())
        .expect("Decepticon desktop failed to start");
}
