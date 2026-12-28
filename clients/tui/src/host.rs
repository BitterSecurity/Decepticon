//! Process-wide state the original keeps in module globals.

use std::cell::{Cell, OnceCell, RefCell};
use std::rc::Rc;

use tokio::sync::Notify;

use crate::api::{GraphApi, LangGraphClient, api_key, with_api_key};
use crate::env::Env;
use crate::error::Result;
use crate::http::{Http, Request, Response};
use crate::js;
use crate::signal::AbortSignal;

pub struct Host {
    pub env: Env,
    pub http: Http,
    threads: OnceCell<Rc<dyn GraphApi>>,
    assistant_override: RefCell<String>,
    model_override: RefCell<String>,
    next_event: Cell<u64>,
    /// Wakes the renderer after any state change.
    pub redraw: Notify,
    /// Orders overlapping `/model` requests; only the newest may report.
    pub model_epoch: Cell<u64>,
}

impl Host {
    pub fn new(env: Env) -> Result<Rc<Self>> {
        // `--model` seeds the same override `/model` writes.
        let model = js::trim(&env.text("DECEPTICON_MODEL_OVERRIDE")).to_owned();
        Ok(Rc::new(Self {
            env,
            http: Http::new()?,
            threads: OnceCell::new(),
            assistant_override: RefCell::default(),
            model_override: RefCell::new(model),
            next_event: Cell::default(),
            redraw: Notify::new(),
            model_epoch: Cell::default(),
        }))
    }

    /// Replace the session store's client before its first use.
    pub fn use_threads(&self, client: Rc<dyn GraphApi>) -> bool {
        self.threads.set(client).is_ok()
    }

    /// The session store's client, created on first use.
    pub fn threads(&self) -> &Rc<dyn GraphApi> {
        self.threads
            .get_or_init(|| Rc::new(self.client(&self.env.api_url())))
    }

    pub fn client(&self, api_url: &str) -> LangGraphClient {
        LangGraphClient::new(self.http.clone(), api_url, api_key(&self.env, api_url))
    }

    /// Sends a request to the agent API, with its key.
    pub async fn fetch_api(
        &self,
        request: Request,
        api_url: &str,
        signal: &AbortSignal,
    ) -> Result<Response> {
        let request = with_api_key(request, &self.env, api_url);
        self.http.fetch(request, signal).await
    }

    /// Orchestrator selected by `/agent` or `/mode`; empty means none.
    pub fn assistant_override(&self) -> String {
        self.assistant_override.borrow().clone()
    }

    pub fn set_assistant_override(&self, id: &str) {
        *self.assistant_override.borrow_mut() = js::trim(id).into();
    }

    /// Model selected by `/model`; empty means the default chain.
    pub fn model_override(&self) -> String {
        self.model_override.borrow().clone()
    }

    pub fn set_model_override(&self, id: &str) {
        *self.model_override.borrow_mut() = js::trim(id).into();
    }

    pub fn next_event_id(&self) -> String {
        self.next_event.set(self.next_event.get() + 1);
        format!("evt-{}", self.next_event.get())
    }

    /// The running deployment version set by the launcher, or this build's.
    pub fn version(&self) -> String {
        let version = self.env.get("DECEPTICON_VERSION").unwrap_or_default();
        released_version(&version).unwrap_or_else(|| env!("CARGO_PKG_VERSION").into())
    }

    /// The workspace path as the server sees it.
    pub fn runtime_workspace(&self) -> String {
        self.env
            .get("DECEPTICON_RUNTIME_WORKSPACE_PATH")
            .or_else(|| self.env.get("DECEPTICON_WORKSPACE_PATH"))
            .unwrap_or_else(|| "/workspace".into())
    }
}

/// The version as people write it, or `None` for a name that says no version.
fn released_version(raw: &str) -> Option<String> {
    let version = js::trim(raw);
    let version = version.strip_prefix('v').unwrap_or(version);
    if ["", "0.0.0", "dev", "latest"].contains(&version) {
        return None;
    }
    // Python writes `2.2.2-dev` as `2.2.2.dev0`.
    let base = version.strip_suffix(".dev0").filter(|base| {
        let parts: Vec<_> = base.split('.').collect();
        let number = |part: &&str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
        parts.len() == 3 && parts.iter().all(number)
    });
    Some(base.map_or_else(|| version.into(), |base| format!("{base}-dev")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shows_the_deployed_version_and_numbers_events() {
        let version = |value: &str| {
            let env = Env::from_pairs([("DECEPTICON_VERSION", value)]);
            Host::new(env).expect("host").version()
        };
        assert_eq!(version("1.2.3"), "1.2.3");
        assert_eq!(version(" v2.2.2 "), "2.2.2");
        assert_eq!(version("2.2.2.dev0"), "2.2.2-dev");
        for other in ["2.2.dev0", "2.2.2-rc.1.dev0", "2.2..dev0", "vv1"] {
            assert_eq!(version(other), other.strip_prefix('v').unwrap_or(other));
        }
        for unnamed in ["", " ", "v", "0.0.0", "v0.0.0", "dev", "latest"] {
            assert_eq!(version(unnamed), env!("CARGO_PKG_VERSION"));
        }
        let host = Host::new(Env::default()).expect("host");
        assert_eq!(host.next_event_id(), "evt-1");
        assert_eq!(host.next_event_id(), "evt-2");
    }
}
