#[path = "../../mcp/mod.rs"]
mod mcp;

#[tokio::main]
async fn main() {
    match mcp::run(std::env::args().skip(1).collect()).await {
        Ok(()) => {}
        Err(error) => {
            eprintln!("{error}");
            std::process::exit(error.exit_code());
        }
    }
}
