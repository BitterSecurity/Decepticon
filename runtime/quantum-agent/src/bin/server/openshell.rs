//! OpenShell gateway admission and graph tool wiring for the server process.

use std::sync::Arc;

use decepticon_quantum_runtime::{
    bash::admitted_bash_tools,
    browser::admitted_browser_tools,
    sandbox::{
        backend::admitted_engagement_backend, local::LocalBindingResolver,
        public_web::PublicWebSandbox, roe::PolicyOptions,
    },
    sandbox_notification::SandboxNotificationMiddleware,
    verification,
    web::public_web_tools,
};
use openshell_sdk::{ClientConfig, OpenShellClient, ServiceStatus};
use quantum_agent_harness::agents::MiddlewareRef;
use quantum_agent_harness::prelude::{BackendRef, ToolRef};

pub(super) struct OpenShellGraphTools {
    pub(super) backend: BackendRef,
    pub(super) bash: Vec<ToolRef>,
    pub(super) web: Vec<ToolRef>,
    pub(super) verification: ToolRef,
    pub(super) browser: Vec<ToolRef>,
    pub(super) notification: MiddlewareRef,
    pub(super) binding: Arc<LocalBindingResolver>,
}

pub(super) fn openshell_graph_tools() -> Result<Option<OpenShellGraphTools>, String> {
    let endpoint = std::env::var("DECEPTICON_OPENSHELL_ENDPOINT")
        .unwrap_or_default()
        .trim()
        .to_owned();
    if endpoint.is_empty() {
        return Ok(None);
    }
    let gateway = if endpoint.contains("://") {
        endpoint
    } else {
        format!("http://{endpoint}")
    };
    let config = ClientConfig::new(gateway);
    // `main_with` calls graph setup inside its multithreaded Tokio runtime.
    let client = tokio::task::block_in_place(|| {
        tokio::runtime::Handle::current().block_on(async move {
            let client = OpenShellClient::connect(config)
                .await
                .map_err(|error| format!("OpenShell gateway connection failed: {error}"))?;
            let health = client
                .health()
                .await
                .map_err(|error| format!("OpenShell gateway health request failed: {error}"))?;
            if health.status != ServiceStatus::Healthy {
                return Err(format!(
                    "OpenShell gateway is not healthy: {:?}",
                    health.status
                ));
            }
            Ok(client)
        })
    })?;
    let workspace = std::env::var("DECEPTICON_OPENSHELL_WORKSPACE")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| "default".into());
    let image = std::env::var("DECEPTICON_OPENSHELL_IMAGE")
        .ok()
        .filter(|value| !value.trim().is_empty());
    let public_web_image = std::env::var("DECEPTICON_PUBLIC_WEB_IMAGE")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .or_else(|| image.clone());
    let public_web = Arc::new(PublicWebSandbox::new(
        client.clone(),
        workspace.clone(),
        public_web_image,
    )?);
    let resolver = Arc::new(LocalBindingResolver::new(
        client,
        workspace,
        image,
        PolicyOptions::from_environment()?,
    )?);
    Ok(Some(OpenShellGraphTools {
        backend: admitted_engagement_backend(resolver.clone()),
        bash: admitted_bash_tools(resolver.clone()),

        web: public_web_tools(public_web),
        verification: verification::admitted_tool(resolver.clone()),
        browser: admitted_browser_tools(
            resolver.clone(),
            &std::env::var("DECEPTICON_BROWSER_PROVIDER").unwrap_or_default(),
        ),

        notification: Arc::new(SandboxNotificationMiddleware::admitted(resolver.clone())),
        binding: resolver,
    }))
}
