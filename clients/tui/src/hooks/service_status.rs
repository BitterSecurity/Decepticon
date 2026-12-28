//! Polls the server's health endpoint.

use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use crate::host::Host;
use crate::http::Request;
use crate::signal::AbortSignal;

const INTERVAL: Duration = Duration::from_secs(10);
const TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ServiceStatus {
    #[default]
    Connecting,
    Connected,
    Disconnected,
}

impl ServiceStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Connecting => "connecting",
            Self::Connected => "connected",
            Self::Disconnected => "disconnected",
        }
    }
}

/// Check now and every ten seconds until the task is dropped or aborted.
pub fn watch(host: Rc<Host>) -> (Rc<Cell<ServiceStatus>>, tokio::task::JoinHandle<()>) {
    let status = Rc::new(Cell::default());
    let shared = status.clone();
    let task = tokio::task::spawn_local(async move {
        let mut interval = tokio::time::interval(INTERVAL);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            interval.tick().await;
            let status = check(&host).await;
            if shared.replace(status) != status {
                host.redraw.notify_one();
            }
        }
    });
    (status, task)
}

async fn check(host: &Host) -> ServiceStatus {
    let url = host.env.api_url();
    let request = Request::get(format!("{}/ok", url.strip_suffix('/').unwrap_or(&url)));
    match host
        .http
        .fetch(request, &AbortSignal::timeout(TIMEOUT))
        .await
    {
        Ok(response) if response.ok() => ServiceStatus::Connected,
        _ => ServiceStatus::Disconnected,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::env::Env;

    #[tokio::test]
    async fn reports_an_unreachable_server_as_disconnected() {
        let test = async {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("port");
            let url = format!("http://{}/", listener.local_addr().expect("address"));
            drop(listener);
            let host = Host::new(Env::from_pairs([("DECEPTICON_API_URL", url)])).expect("host");
            let (status, task) = watch(host.clone());
            assert_eq!(status.get(), ServiceStatus::Connecting);
            host.redraw.notified().await;
            assert_eq!(status.get(), ServiceStatus::Disconnected);
            task.abort();
        };
        tokio::task::LocalSet::new().run_until(test).await;
    }

    #[tokio::test]
    async fn reports_whether_the_server_is_healthy() {
        use axum::http::StatusCode;
        for (code, expected) in [
            (StatusCode::OK, ServiceStatus::Connected),
            (StatusCode::SERVICE_UNAVAILABLE, ServiceStatus::Disconnected),
        ] {
            let ok = axum::routing::get(move || async move { code });
            let app = axum::Router::new().route("/ok", ok);
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
                .await
                .expect("port");
            let url = format!("http://{}/", listener.local_addr().expect("address"));
            let server = tokio::spawn(async move { axum::serve(listener, app).await });
            let host = Host::new(Env::from_pairs([("DECEPTICON_API_URL", url)])).expect("host");
            assert_eq!(check(&host).await, expected);
            server.abort();
        }
    }
}
