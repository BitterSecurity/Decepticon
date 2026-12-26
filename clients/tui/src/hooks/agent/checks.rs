//! Server and workspace prerequisites of a run.

use std::rc::Rc;

use serde_json::Value;

use super::Agent;
use crate::api::ApiFuture;
use crate::commands::assistant_graph::{
    assistant_graph_registered, lists_graph, search_assistants,
};
use crate::commands::blue::blue_monitor_ready;
use crate::commands::plan_mode::assert_red_approved;
use crate::commands::role_purpose::{RolePurpose, role_purpose};
use crate::error::{Error, Result};
use crate::host::Host;

/// Lookups that decide whether an assistant may run.
pub trait Checks {
    fn graph_registered(&self, assistant: &str) -> ApiFuture<bool>;
    /// The raw catalog rows for one graph; fails on any HTTP error.
    fn find_assistant(&self, assistant: &str) -> ApiFuture<Value>;
    fn role_purpose(&self, assistant: &str) -> ApiFuture<RolePurpose>;
    fn red_approved(&self) -> Result<()>;
    fn blue_ready(&self) -> ApiFuture<bool>;
}

pub struct LiveChecks {
    host: Rc<Host>,
    api_url: String,
}

impl LiveChecks {
    pub fn new(host: Rc<Host>, api_url: String) -> Self {
        Self { host, api_url }
    }
}

impl Checks for LiveChecks {
    fn graph_registered(&self, assistant: &str) -> ApiFuture<bool> {
        let (host, url, assistant) = (
            self.host.clone(),
            self.api_url.clone(),
            assistant.to_owned(),
        );
        Box::pin(async move { assistant_graph_registered(&host, &assistant, &url).await })
    }

    fn find_assistant(&self, assistant: &str) -> ApiFuture<Value> {
        let (host, url, assistant) = (
            self.host.clone(),
            self.api_url.clone(),
            assistant.to_owned(),
        );
        Box::pin(async move {
            let response = search_assistants(&host, &assistant, 1, &url).await?;
            if !response.ok() {
                return Err(Error::new(format!(
                    "Assistant lookup failed ({}).",
                    response.status()
                )));
            }
            response.json().await
        })
    }

    fn role_purpose(&self, assistant: &str) -> ApiFuture<RolePurpose> {
        let (host, url, assistant) = (
            self.host.clone(),
            self.api_url.clone(),
            assistant.to_owned(),
        );
        Box::pin(async move { role_purpose(&host, &assistant, &url).await })
    }

    fn red_approved(&self) -> Result<()> {
        assert_red_approved(&self.host.env)
    }

    fn blue_ready(&self) -> ApiFuture<bool> {
        let host = self.host.clone();
        Box::pin(async move { Ok(blue_monitor_ready(&host).await) })
    }
}

fn not_allowed(message: &str) -> Error {
    Error::named("NotAllowedError", message)
}

impl Agent {
    pub(super) async fn assert_intake_registered(&self) -> Result<()> {
        let registered = self
            .checks
            .graph_registered("decepticon_intake")
            .await
            .map_err(|_| {
                Error::new(
                    "Could not verify Intake graph registration. Check the server and retry.",
                )
            })?;
        if registered {
            return Ok(());
        }
        Err(Error::new(
            "Intake graph (decepticon_intake) is not registered on this server. Connect to a Rust Quantum server with Intake support.",
        ))
    }

    /// Refuse to reopen a session whose optional graph the server lacks.
    pub(super) async fn assert_saved_available(&self, assistant: &str) -> Result<()> {
        if assistant == "decepticon_intake" {
            return self.assert_intake_registered().await;
        }
        if assistant != "autobot" {
            return Ok(());
        }
        let catalog = self.checks.find_assistant(assistant).await;
        let Some(rows) = catalog.as_ref().ok().and_then(Value::as_array) else {
            return Err(Error::new(
                "Could not verify AutoBot availability. Check the server and retry /resume.",
            ));
        };
        if lists_graph(rows, assistant) {
            return Ok(());
        }
        Err(Error::new(
            "AutoBot is unavailable. Connect to a server with AutoBot and retry /resume.",
        ))
    }

    pub(super) async fn assert_ready(&self, assistant: &str) -> Result<RolePurpose> {
        let intake = assistant == "decepticon_intake";
        if intake {
            self.assert_intake_registered().await?;
        }
        let purpose = self.checks.role_purpose(assistant).await?;
        if intake && purpose != RolePurpose::Intake {
            return Err(Error::new(
                "This server does not identify Decepticon Intake as an intake graph.",
            ));
        }
        if assistant == "autobot" {
            self.assert_blue_ready(purpose).await?;
        }
        if purpose == RolePurpose::Execution {
            self.checks.red_approved()?;
        }
        Ok(purpose)
    }

    async fn assert_blue_ready(&self, purpose: RolePurpose) -> Result<()> {
        if purpose != RolePurpose::Observation {
            return Err(not_allowed(
                "AutoBot is unavailable as an observation assistant. Check the server and retry.",
            ));
        }
        if !self.checks.blue_ready().await? {
            return Err(not_allowed(
                "Blue sensor is unavailable. Use /blue up 127.0.0.1:3000 before sending in Blue mode.",
            ));
        }
        if !self.checks.graph_registered("autobot").await? {
            return Err(not_allowed(
                "Blue graph (autobot) is not registered on this server. Install the optional AutoBot package or connect to a server with Blue support before sending in Blue mode.",
            ));
        }
        Ok(())
    }
}
