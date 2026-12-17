//! Private loopback process for durable desktop work identity and first-turn storage.

use std::{
    io::{Read, Write},
    net::Ipv4Addr,
    path::PathBuf,
};

use decepticon_quantum_runtime::{work_intake::IntakeEngine, work_service, work_store::WorkStore};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args_os().skip(1);
    let home = match (args.next(), args.next()) {
        (Some(flag), Some(path)) if flag == "--home" => PathBuf::from(path),
        _ => return Err("usage: work_server --home ABSOLUTE_PATH --port PORT".into()),
    };
    let port = match (args.next(), args.next(), args.next()) {
        (Some(flag), Some(port), None) if flag == "--port" => {
            port.to_string_lossy().parse::<u16>()?
        }
        _ => return Err("usage: work_server --home ABSOLUTE_PATH --port PORT".into()),
    };
    if !home.is_absolute() {
        return Err("absolute home required".into());
    }
    let mut secret = [0u8; 32];
    let mut stdin = std::io::stdin().lock();
    stdin.read_exact(&mut secret)?;
    let mut extra = [0u8; 1];
    if stdin.read(&mut extra)? != 0 {
        return Err("bootstrap secret must be exactly 32 bytes".into());
    }
    let store = WorkStore::open(&home).await?;
    let _lease = store.acquire_server_lease()?;
    store.mark_interrupted_intake().await?;
    let intake = IntakeEngine::from_env(store.clone()).await;
    let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, port)).await?;
    println!("{{\"port\":{}}}", listener.local_addr()?.port());
    std::io::stdout().flush()?;
    intake.resume_pending().await;
    axum::serve(
        listener,
        work_service::router_with_intake(store, secret, intake),
    )
    .await?;
    Ok(())
}
