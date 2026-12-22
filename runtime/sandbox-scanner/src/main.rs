use std::path::PathBuf;

use clap::Parser;
use decepticon_sandbox_scanner::{ScanOptions, scan_shard};
use serde_json::json;

#[derive(Parser)]
#[command(name = "decepticon-sandbox-scanner")]
struct Args {
    root: PathBuf,
    #[arg(long, default_value_t = 0)]
    shard_idx: i64,
    #[arg(long, default_value_t = 1)]
    shard_total: i64,
    #[arg(long, default_value = "")]
    extensions: String,
    #[arg(long, default_value_t = 5000)]
    max_files: i64,
    #[arg(long, default_value_t = 400)]
    max_hits: i64,
}

fn main() {
    let args = match Args::try_parse() {
        Ok(args) => args,
        Err(error) => {
            if matches!(
                error.kind(),
                clap::error::ErrorKind::DisplayHelp | clap::error::ErrorKind::DisplayVersion
            ) {
                error.print().expect("write scanner help");
                return;
            }
            println!("{}", json!({"error": error.to_string()}));
            std::process::exit(2);
        }
    };
    let options = ScanOptions {
        root: args.root,
        shard_idx: args.shard_idx,
        shard_total: args.shard_total,
        extensions: args.extensions,
        max_files: args.max_files,
        max_hits: args.max_hits,
    };
    match scan_shard(&options) {
        Ok(response) => println!(
            "{}",
            serde_json::to_string(&response).expect("serializable scan")
        ),
        Err(error) => {
            println!("{}", json!({"error": error}));
            std::process::exit(2);
        }
    }
}
