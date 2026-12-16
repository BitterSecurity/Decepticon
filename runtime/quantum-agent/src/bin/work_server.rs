//! Private loopback process for durable desktop work identity and first-turn storage.

use std::{
    io::{Read, Write},
    net::Ipv4Addr,
    path::PathBuf,
};

use decepticon_quantum_runtime::{work_service, work_stdio, work_store::WorkStore};

const PARENT_FRAME: &[u8; 8] = b"DCPTW1!\n";

fn parent_pipe_closed() -> std::io::Result<tokio::sync::oneshot::Receiver<()>> {
    let (send, receive) = tokio::sync::oneshot::channel();
    std::thread::Builder::new()
        .name("work-parent-pipe".into())
        .spawn(move || {
            let mut stdin = std::io::stdin();
            let mut byte = [0u8; 1];
            loop {
                match stdin.read(&mut byte) {
                    Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                    _ => break,
                }
            }
            let _ = send.send(());
        })?;
    Ok(receive)
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args_os().skip(1);
    let home = match (args.next(), args.next()) {
        (Some(flag), Some(path)) if flag == "--home" => PathBuf::from(path),
        _ => {
            return Err(
                "usage: work_server --home ABSOLUTE_PATH --port PORT [--watch-parent-stdin]".into(),
            );
        }
    };
    let (port, watch_parent) = match (args.next(), args.next(), args.next(), args.next()) {
        (Some(flag), None, None, None) if flag == "--stdio" => (None, false),
        (Some(flag), Some(port), mode, None)
            if flag == "--port"
                && mode
                    .as_ref()
                    .is_none_or(|value| value == "--watch-parent-stdin") =>
        {
            (Some(port.to_string_lossy().parse::<u16>()?), mode.is_some())
        }
        _ => {
            return Err(
                "usage: work_server --home ABSOLUTE_PATH --port PORT [--watch-parent-stdin]".into(),
            );
        }
    };
    if !home.is_absolute() {
        return Err("absolute home required".into());
    }
    if port.is_none() {
        let store = WorkStore::open(&home).await?;
        let _lease = store.acquire_server_lease()?;
        store.mark_interrupted_claims().await?;
        return Ok(work_stdio::serve(store).await?);
    }
    let mut secret = [0u8; 32];
    let mut stdin = std::io::stdin().lock();
    stdin.read_exact(&mut secret)?;
    if watch_parent {
        let mut frame = [0u8; PARENT_FRAME.len()];
        stdin.read_exact(&mut frame)?;
        if &frame != PARENT_FRAME {
            return Err("invalid parent pipe frame".into());
        }
    } else {
        let mut extra = [0u8; 1];
        if stdin.read(&mut extra)? != 0 {
            return Err("bootstrap secret must be exactly 32 bytes".into());
        }
    }
    drop(stdin);
    let parent_closed = if watch_parent {
        Some(parent_pipe_closed()?)
    } else {
        None
    };
    let store = WorkStore::open(&home).await?;
    let _lease = store.acquire_server_lease()?;
    store.mark_interrupted_claims().await?;
    let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, port.unwrap())).await?;
    println!("{{\"port\":{}}}", listener.local_addr()?.port());
    std::io::stdout().flush()?;
    let service = axum::serve(listener, work_service::router(store, secret));
    if let Some(parent_closed) = parent_closed {
        tokio::select! {
            result = service => result?,
            _ = parent_closed => {},
        }
    } else {
        service.await?;
    }
    Ok(())
}
