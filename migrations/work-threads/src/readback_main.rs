use std::{env, path::PathBuf, process::ExitCode};

use decepticon_work_thread_inventory::readback::readback;

fn main() -> ExitCode {
    let args = env::args_os().skip(1).collect::<Vec<_>>();
    if args.len() != 10
        || args[0] != "--source"
        || args[2] != "--work-id"
        || args[4] != "--thread-id"
        || args[6] != "--api-origin"
        || args[8] != "--token-file"
    {
        eprintln!(
            "Usage: work_thread_readback --source STOPPED_INDEX_SQLITE --work-id WORK_ID --thread-id API_THREAD_UUID --api-origin URL --token-file PATH"
        );
        return ExitCode::from(2);
    }
    let source = PathBuf::from(&args[1]);
    let work_id = args[3].to_string_lossy();
    let thread_id = args[5].to_string_lossy();
    let origin = args[7].to_string_lossy();
    let token_file = PathBuf::from(&args[9]);
    match readback(&source, &work_id, &thread_id, &origin, &token_file).and_then(|report| {
        serde_json::to_string_pretty(&report).map_err(|error| {
            decepticon_work_thread_inventory::InventoryError::Invalid(error.to_string())
        })
    }) {
        Ok(json) => {
            println!("{json}");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("work_thread_readback: {error}");
            ExitCode::FAILURE
        }
    }
}
