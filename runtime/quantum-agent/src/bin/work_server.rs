//! Private loopback process for durable desktop work, messages, and drafts.

use std::{
    io::{Read, Write},
    net::Ipv4Addr,
    path::PathBuf,
};

#[cfg(any(target_os = "linux", windows))]
use decepticon_quantum_runtime::local_attach::{LocalListener, serve_local};
use decepticon_quantum_runtime::{
    work_intake::IntakeEngine,
    work_service,
    work_store::{PinnedSandboxImage, WorkStore},
};

fn sandbox_image_from_env() -> Result<Option<PinnedSandboxImage>, Box<dyn std::error::Error>> {
    match std::env::var("DECEPTICON_OPENSHELL_IMAGE") {
        Ok(value) if value.is_empty() => Ok(None),
        Ok(value) => PinnedSandboxImage::parse(&value)
            .map(Some)
            .map_err(|_| "invalid DECEPTICON_OPENSHELL_IMAGE; expected a pinned OCI digest".into()),
        Err(std::env::VarError::NotPresent) => Ok(None),
        Err(std::env::VarError::NotUnicode(_)) => {
            Err("DECEPTICON_OPENSHELL_IMAGE must be valid UTF-8".into())
        }
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args_os().skip(1).peekable();
    #[cfg(any(target_os = "linux", windows))]
    if args.next_if(|arg| arg == "--attach-endpoint").is_some() {
        let home = match (args.next(), args.next(), args.next()) {
            (Some(flag), Some(path), None) if flag == "--home" => PathBuf::from(path),
            _ => return Err("usage: work_server --attach-endpoint --home ABSOLUTE_PATH".into()),
        };
        if !home.is_absolute() {
            return Err("absolute home required".into());
        }
        #[cfg(target_os = "linux")]
        let endpoint = decepticon_quantum_runtime::local_attach::linux_endpoint(&home)?
            .to_string_lossy()
            .into_owned();
        #[cfg(windows)]
        let endpoint = decepticon_quantum_runtime::local_attach::windows_endpoint(&home)?;
        println!("{}", serde_json::json!({"endpoint": endpoint}));
        return Ok(());
    }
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
    let sandbox_image = sandbox_image_from_env()?;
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
    #[cfg(any(target_os = "linux", windows))]
    let local = match LocalListener::bind(&home.canonicalize()?).await {
        Ok(listener) => Some(listener),
        Err(error) => {
            eprintln!("local Work attach unavailable: {error}");
            None
        }
    };
    println!("{{\"port\":{}}}", listener.local_addr()?.port());
    std::io::stdout().flush()?;
    intake.resume_pending().await;
    #[cfg(any(target_os = "linux", windows))]
    {
        if let Some(local) = local {
            let local_store = store.clone();
            tokio::try_join!(
                axum::serve(
                    listener,
                    work_service::router_with_intake_and_execution_image(
                        store,
                        secret,
                        intake.clone(),
                        sandbox_image.clone(),
                    )
                ),
                serve_local(local, local_store, Some(intake.clone()), sandbox_image),
            )?;
        } else {
            axum::serve(
                listener,
                work_service::router_with_intake_and_execution_image(
                    store,
                    secret,
                    intake.clone(),
                    sandbox_image,
                ),
            )
            .await?;
        }
    }
    #[cfg(not(any(target_os = "linux", windows)))]
    axum::serve(
        listener,
        work_service::router_with_intake_and_execution_image(store, secret, intake, sandbox_image),
    )
    .await?;
    Ok(())
}
