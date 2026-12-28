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

/// Release images set this; other builds report the crate version.
const BUILD_VERSION: &str = match option_env!("DECEPTICON_BUILD_VERSION") {
    Some(version) => version,
    None => env!("CARGO_PKG_VERSION"),
};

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
        self.env
            .get("DECEPTICON_VERSION")
            .map(|value| deployed_version(&value))
            .filter(|version| !["", "0.0.0", "dev", "latest"].contains(&version.as_str()))
            .unwrap_or_else(|| BUILD_VERSION.into())
    }

    /// The workspace path as the server sees it.
    pub fn runtime_workspace(&self) -> String {
        self.env
            .get("DECEPTICON_RUNTIME_WORKSPACE_PATH")
            .or_else(|| self.env.get("DECEPTICON_WORKSPACE_PATH"))
            .unwrap_or_else(|| "/workspace".into())
    }
}

/// `v2.2.2` and the Python form `2.2.2.dev0` name the same releases as
/// `2.2.2` and `2.2.2-dev`.
fn deployed_version(value: &str) -> String {
    let value = js::trim(value);
    let value = value.strip_prefix('v').unwrap_or(value);
    match value.strip_suffix(".dev0") {
        Some(base) if is_release(base) => format!("{base}-dev"),
        _ => value.into(),
    }
}

fn is_release(value: &str) -> bool {
    value.split('.').count() == 3
        && value
            .split('.')
            .all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()))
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
        assert_eq!(version(" v1.2.3 "), "1.2.3");
        assert_eq!(version("1.2.3.dev0"), "1.2.3-dev");
        assert_eq!(version("0.0.0"), BUILD_VERSION);
        assert_eq!(version("dev"), BUILD_VERSION);
        assert_eq!(version("latest"), BUILD_VERSION);
        assert_eq!(version(""), BUILD_VERSION);
        let host = Host::new(Env::default()).expect("host");
        assert_eq!(host.next_event_id(), "evt-1");
        assert_eq!(host.next_event_id(), "evt-2");
    }
}
