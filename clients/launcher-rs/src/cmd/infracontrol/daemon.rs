use std::path::Path;
use std::sync::Arc;

use crate::internal::infracontrol::{
    DockerComposeBackend, Logger, Server, ensure_run_dir, host_socket_path, load_allowlist,
    pid_file_path,
};
use crate::internal::platform::go::{Error, ErrorKind, errno_text, exists, setenv, write_file};

/// Runs the daemon until SIGINT or SIGTERM.
pub fn run(new_backend: impl FnOnce() -> Result<DockerComposeBackend, Error>) -> Result<(), Error> {
    ensure_run_dir().map_err(|error| error.wrap("infracontrol: ensure run dir"))?;
    let allowlist = load_allowlist()?;
    let mut backend = new_backend()?;
    attach_overlay(&mut backend);
    let socket_path = host_socket_path();
    // The overlay's langgraph mount interpolates this variable, so it must be
    // set before the first compose call. No other thread runs yet.
    setenv(
        "DECEPTICON_OPSCONTROL_SOCK_HOST",
        &socket_path.to_string_lossy(),
    );
    let server = Server::new(Arc::new(backend), allowlist, Logger);
    // This process's own PID, so a foreground run also leaves a valid marker.
    let pid_path = pid_file_path();
    write_file(&pid_path, std::process::id().to_string().as_bytes(), 0o600)
        .map_err(|error| error.wrap("infracontrol: write pid file"))?;
    let result = serve(server, &socket_path);
    drop(std::fs::remove_file(&pid_path));
    match result {
        Err(error) if error.kind() != ErrorKind::Canceled => Err(error),
        _ => {
            Logger.info("infracontrol daemon stopped", &[]);
            Ok(())
        }
    }
}

/// Compose must see the langgraph socket mount in the launcher's overlay.
/// `make dev` and `make smoke` do not write that file and stay daemon-less.
fn attach_overlay(backend: &mut DockerComposeBackend) {
    let overlay = backend
        .compose_file
        .with_file_name("docker-compose.opscontrol.yml");
    if exists(&overlay) {
        backend.extra_files.push(overlay);
    }
}

fn serve(server: Arc<Server>, socket_path: &Path) -> Result<(), Error> {
    let runtime = tokio::runtime::Runtime::new()
        .map_err(|error| Error::new(format!("infracontrol: {}", errno_text(&error))))?;
    let result = runtime.block_on(async {
        let shutdown = termination()
            .map_err(|error| Error::new(format!("infracontrol: {}", errno_text(&error))))?;
        server.listen(shutdown, socket_path).await
    });
    // A compose call still in flight must not keep the daemon alive.
    runtime.shutdown_background();
    result
}

#[cfg(unix)]
fn termination() -> std::io::Result<impl Future<Output = ()> + Send> {
    use tokio::signal::unix::{SignalKind, signal};
    let mut interrupt = signal(SignalKind::interrupt())?;
    let mut terminate = signal(SignalKind::terminate())?;
    Ok(async move {
        tokio::select! {
            _ = interrupt.recv() => {}
            _ = terminate.recv() => {}
        }
    })
}

/// Go reports Ctrl-C and Ctrl-Break as an interrupt, and closing the console,
/// logging off or shutting down as SIGTERM.
#[cfg(windows)]
fn termination() -> std::io::Result<impl Future<Output = ()> + Send> {
    use tokio::signal::windows;
    let mut ctrl_c = windows::ctrl_c()?;
    let mut ctrl_break = windows::ctrl_break()?;
    let mut close = windows::ctrl_close()?;
    let mut logoff = windows::ctrl_logoff()?;
    let mut shutdown = windows::ctrl_shutdown()?;
    Ok(async move {
        tokio::select! {
            _ = ctrl_c.recv() => {}
            _ = ctrl_break.recv() => {}
            _ = close.recv() => {}
            _ = logoff.recv() => {}
            _ = shutdown.recv() => {}
        }
    })
}
