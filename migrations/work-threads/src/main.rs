use std::{env, path::PathBuf, process::ExitCode};

fn main() -> ExitCode {
    let args = env::args_os().skip(1).collect::<Vec<_>>();
    if args.len() != 2 || args[0] != "--source" {
        eprintln!("Usage: work_thread_inventory --source PATH_TO_STOPPED_INDEX_SQLITE");
        return ExitCode::from(2);
    }
    let source = PathBuf::from(&args[1]);
    let result = decepticon_work_thread_inventory::inventory(&source).and_then(|inventory| {
        serde_json::to_string_pretty(&inventory).map_err(|error| {
            decepticon_work_thread_inventory::InventoryError::Invalid(error.to_string())
        })
    });
    match result {
        Ok(json) => {
            println!("{json}");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("work_thread_inventory: {error}");
            ExitCode::FAILURE
        }
    }
}
