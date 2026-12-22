//! Private loopback process for durable desktop work, messages, and drafts.

use std::{
    io::{Read, Write},
    net::Ipv4Addr,
    path::PathBuf,
    sync::Arc,
};

#[cfg(any(target_os = "linux", windows))]
use decepticon_quantum_runtime::local_attach::{LocalListener, serve_local_with_execution_runtime};
use decepticon_quantum_runtime::{
    sandbox::work_reconciliation::openshell_reconciliation_runner,
    work_intake::IntakeEngine,
    work_service::{self, WorkExecutionRuntime, WorkRuntimeRegistry, WorkServiceShutdownReason},
    work_store::{PinnedSandboxImage, ProcessInstanceId, WorkStore},
};
use openshell_sdk::{ClientConfig, OpenShellClient, ServiceStatus};

fn fatal_shutdown_error(reason: WorkServiceShutdownReason) -> Box<dyn std::error::Error> {
    format!("fatal work service shutdown: {reason}").into()
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum QuantumComposition {
    Unconfigured,
    Ready,
}

fn quantum_composition_state(
    model_configured: bool,
    runtime_configured: bool,
) -> Result<QuantumComposition, &'static str> {
    if model_configured && !runtime_configured {
        Err("Quantum model route is configured but OpenShell runtime is not configured")
    } else if model_configured {
        Ok(QuantumComposition::Ready)
    } else {
        Ok(QuantumComposition::Unconfigured)
    }
}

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

fn openshell_endpoint_from_env() -> Result<Option<String>, Box<dyn std::error::Error>> {
    let endpoint = match std::env::var("DECEPTICON_OPENSHELL_ENDPOINT") {
        Ok(value) => value.trim().to_owned(),
        Err(std::env::VarError::NotPresent) => return Ok(None),
        Err(std::env::VarError::NotUnicode(_)) => {
            return Err("DECEPTICON_OPENSHELL_ENDPOINT must be valid UTF-8".into());
        }
    };
    if endpoint.is_empty() {
        return Ok(None);
    }
    let endpoint = if endpoint.contains("://") {
        endpoint
    } else {
        format!("http://{endpoint}")
    };
    url::Url::parse(&endpoint)
        .map_err(|error| format!("OpenShell gateway connection failed: {error}"))?;
    Ok(Some(endpoint))
}

async fn execution_client(
    sandbox_image: Option<PinnedSandboxImage>,
    endpoint: Option<String>,
) -> Result<(Option<PinnedSandboxImage>, Option<OpenShellClient>), Box<dyn std::error::Error>> {
    let Some(endpoint) = endpoint else {
        return Ok((sandbox_image, None));
    };
    let client = OpenShellClient::connect(ClientConfig::new(endpoint))
        .await
        .map_err(|error| format!("OpenShell gateway connection failed: {error}"))?;
    let health = client
        .health()
        .await
        .map_err(|error| format!("OpenShell gateway health request failed: {error}"))?;
    if health.status != ServiceStatus::Healthy {
        return Err(format!("OpenShell gateway is not healthy: {:?}", health.status).into());
    }
    Ok((sandbox_image, Some(client)))
}

fn execution_runtime(
    store: WorkStore,
    sandbox_image: Option<PinnedSandboxImage>,
    client: Option<OpenShellClient>,
) -> (WorkExecutionRuntime, Option<Arc<WorkRuntimeRegistry>>) {
    let Some(client) = client else {
        return (WorkExecutionRuntime::new(sandbox_image, None), None);
    };
    let registry = WorkRuntimeRegistry::new(store, client.clone());
    (
        WorkExecutionRuntime::new(sandbox_image, Some(openshell_reconciliation_runner(client)))
            .with_runtime_registry(registry.clone()),
        Some(registry),
    )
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
    let openshell_endpoint = openshell_endpoint_from_env()?;
    let mut secret = [0u8; 32];
    let mut stdin = std::io::stdin().lock();
    stdin.read_exact(&mut secret)?;
    let mut extra = [0u8; 1];
    if stdin.read(&mut extra)? != 0 {
        return Err("bootstrap secret must be exactly 32 bytes".into());
    }
    let store = WorkStore::open(&home).await?;
    let _lease = store.acquire_server_lease()?;
    let process_id = ProcessInstanceId::new();
    store
        .classify_abandoned_quantum_attempts(&process_id)
        .await?;
    let (sandbox_image, openshell_client) =
        execution_client(sandbox_image, openshell_endpoint).await?;
    let service_shutdown = work_service::WorkServiceShutdown::new();
    let (execution, runtime_registry) =
        execution_runtime(store.clone(), sandbox_image, openshell_client);
    let mut execution = execution;
    let model_configured =
        decepticon_quantum_runtime::model_route::is_configured(&|name| std::env::var(name).ok());
    let model_route = if model_configured {
        Some(
            decepticon_quantum_runtime::model_route::resolve(
                &|name| std::env::var(name).ok(),
                false,
            )
            .await?,
        )
    } else {
        None
    };
    match (
        quantum_composition_state(model_route.is_some(), runtime_registry.is_some())?,
        runtime_registry,
        model_route,
    ) {
        (QuantumComposition::Ready, Some(registry), Some(route)) => {
            execution = execution.with_quantum_model_route(
                store.clone(),
                registry,
                process_id,
                route,
                service_shutdown.clone(),
            )?;
        }
        (QuantumComposition::Unconfigured, _, None) => {}
        _ => return Err("invalid Quantum runtime composition state".into()),
    }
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
    let serving = async {
        #[cfg(any(target_os = "linux", windows))]
        {
            if let Some(local) = local {
                let local_store = store.clone();
                tokio::try_join!(
                    axum::serve(
                        listener,
                        work_service::router_with_intake_and_execution_runtime(
                            store,
                            secret,
                            intake.clone(),
                            execution.clone(),
                        )
                    ),
                    serve_local_with_execution_runtime(
                        local,
                        local_store,
                        Some(intake.clone()),
                        execution,
                    ),
                )?;
            } else {
                axum::serve(
                    listener,
                    work_service::router_with_intake_and_execution_runtime(
                        store,
                        secret,
                        intake.clone(),
                        execution,
                    ),
                )
                .await?;
            }
        }
        #[cfg(not(any(target_os = "linux", windows)))]
        axum::serve(
            listener,
            work_service::router_with_intake_and_execution_runtime(
                store, secret, intake, execution,
            ),
        )
        .await?;
        Ok::<(), Box<dyn std::error::Error>>(())
    };
    tokio::select! {
        result = serving => result?,
        reason = service_shutdown.requested() => {
            return Err(fatal_shutdown_error(reason));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quantum_owner_fatal_shutdown_is_an_error_exit() {
        let error = fatal_shutdown_error(WorkServiceShutdownReason::QuantumOwnerFailed);
        assert_eq!(
            error.to_string(),
            "fatal work service shutdown: quantum invocation owner failed"
        );
    }

    #[test]
    fn model_route_without_openshell_is_a_startup_error() {
        assert_eq!(
            quantum_composition_state(false, false),
            Ok(QuantumComposition::Unconfigured)
        );
        assert_eq!(
            quantum_composition_state(false, true),
            Ok(QuantumComposition::Unconfigured)
        );
        assert_eq!(
            quantum_composition_state(true, true),
            Ok(QuantumComposition::Ready)
        );
        assert_eq!(
            quantum_composition_state(true, false),
            Err("Quantum model route is configured but OpenShell runtime is not configured")
        );
    }
}
