//! The HTTP session behind `http_request`: one cookie jar for the process, and a
//! bounded history of what was sent.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use quantum_agent_harness::prelude::Fail;

use crate::httpx::{Body, Client, Flavor, Options, header_list};
use crate::python_object::Py;
use crate::web::jwt_token::python_dict;

const MAX_HISTORY: usize = 512;
const TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Clone, Debug)]
pub(super) struct Entry {
    pub(super) id: String,
    pub(super) method: String,
    pub(super) url: String,
    pub(super) tag: String,
    pub(super) status: u16,
    pub(super) elapsed_ms: f64,
}

pub(super) struct Reply {
    pub(super) entry: Entry,
    pub(super) headers: Py,
    pub(super) body: Vec<u8>,
}

pub(super) struct Call<'a> {
    pub(super) method: &'a str,
    pub(super) url: &'a str,
    pub(super) headers: &'a Py,
    pub(super) body: &'a str,
    pub(super) tag: &'a str,
}

pub(super) struct Session {
    client: Client,
    history: Mutex<VecDeque<Entry>>,
}

/// The session, opened with the environment of the first call that needs it.
#[derive(Clone, Default)]
pub(super) struct SharedSession(Arc<Mutex<Option<Arc<Session>>>>);

impl SharedSession {
    pub(super) fn get(&self) -> Result<Arc<Session>, Fail> {
        let mut slot = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(session) = slot.as_ref() {
            return Ok(session.clone());
        }
        let session = Arc::new(Session::with_env(crate::httpx::environment())?);
        *slot = Some(session.clone());
        Ok(session)
    }

    #[cfg(test)]
    pub(super) fn with(session: Session) -> Self {
        Self(Arc::new(Mutex::new(Some(Arc::new(session)))))
    }
}

/// TLS is verified only when `DECEPTICON_HTTP_VERIFY_TLS` asks for it, because
/// engagement targets often have self-signed certificates.
fn verify_tls(setting: Option<&str>) -> bool {
    let setting = setting.unwrap_or_default().trim().to_lowercase();
    matches!(setting.as_str(), "1" | "true" | "yes" | "on")
}

impl Session {
    pub(super) fn with_env(env: Vec<(String, String)>) -> Result<Self, Fail> {
        let setting = env
            .iter()
            .find(|(name, _)| name == "DECEPTICON_HTTP_VERIFY_TLS")
            .map(|(_, value)| value.as_str());
        let options = Options {
            connect_timeout: TIMEOUT,
            timeout: TIMEOUT,
            verify: verify_tls(setting),
            follow_redirects: true,
            flavor: Flavor::Async,
        };
        Ok(Self {
            client: Client::with_env(options, env)?,
            history: Mutex::default(),
        })
    }

    fn entries(&self) -> MutexGuard<'_, VecDeque<Entry>> {
        self.history.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) async fn request(&self, call: Call<'_>) -> Result<Reply, Fail> {
        // The history keeps `dict(headers)`, so what `dict` refuses fails first.
        if call.headers.truthy() {
            python_dict(call.headers)?;
        }
        let start = Instant::now();
        let response = self
            .client
            .request(
                call.method,
                call.url,
                header_list(call.headers),
                Body::Raw(call.body.into()),
            )
            .await?;
        let entry = Entry {
            id: uuid::Uuid::new_v4().simple().to_string()[..12].into(),
            method: call.method.into(),
            url: call.url.into(),
            tag: call.tag.into(),
            status: response.status,
            elapsed_ms: start.elapsed().as_secs_f64() * 1000.0,
        };
        let mut entries = self.entries();
        if entries.len() >= MAX_HISTORY {
            entries.pop_front();
        }
        entries.push_back(entry.clone());
        drop(entries);
        Ok(Reply {
            entry,
            headers: response.header_dict(),
            body: response.content,
        })
    }

    /// The entries whose URL contains `query`, oldest first; all when it is empty.
    pub(super) fn search(&self, query: &str) -> Vec<Entry> {
        self.entries()
            .iter()
            .filter(|entry| entry.url.contains(query))
            .cloned()
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::verify_tls;

    #[test]
    fn tls_is_verified_only_on_request() {
        for on in ["1", " TRUE ", "yes", "On"] {
            assert!(verify_tls(Some(on)), "{on}");
        }
        for off in [None, Some(""), Some("0"), Some("false"), Some("2")] {
            assert!(!verify_tls(off), "{off:?}");
        }
    }
}
