//! Fail-closed RoE gate for research tools that open connections from the host.
//!
//! These connections leave outside the OpenShell network boundary, so this gate
//! is their only scope check. Every way a RoE can be missing or malformed
//! refuses egress before a socket is opened.

use std::path::Path;

use quantum_agent_harness::prelude::Fail;
use serde_json::{Map, Value, json};
use url::Url;

use super::probe_host::{HttpError, HttpRequest, HttpResponse, ProbeHost, send};
use crate::python_tool::python_error;
use crate::python_url::{SplitUrl, httpx_url, url_join};
use crate::python_value::python_repr_str;
pub(crate) use crate::roe::Decision;
use crate::roe::{MachineEnforcement, RoeFile, parse_address};

const MAX_REDIRECTS: usize = 5;

/// The engagement's rules, read once per tool call.
#[derive(Clone, Debug, Default)]
pub(crate) struct RoeRules(MachineEnforcement);

impl RoeRules {
    /// Reads the RoE as the Python gate does: `$DECEPTICON_PLAN_DIR` first, then
    /// the workspace bound to this call. Without either there are no rules.
    pub(crate) fn load(host: &dyn ProbeHost, workspace: Option<&Path>) -> Self {
        let plan_dir = host
            .env("DECEPTICON_PLAN_DIR")
            .filter(|dir| !dir.is_empty());
        let path = match (plan_dir, workspace) {
            (Some(dir), _) => Path::new(&dir).join("roe.json"),
            (None, Some(workspace)) => workspace.join("plan/roe.json"),
            (None, None) => return Self::default(),
        };
        Self(RoeFile::read(&path).enforcement())
    }

    #[cfg(test)]
    pub(crate) fn from_document(document: &Value) -> Self {
        Self(MachineEnforcement::from_document(document))
    }

    /// Whether the engagement has an authorized scope at all. Probes of a
    /// credential's issuer, which is never in scope itself, need at least this.
    pub(crate) fn authorizes_probes(&self) -> bool {
        self.0.has_scope()
    }

    pub(crate) fn evaluate(&self, target: &str) -> Decision {
        self.0.evaluate_target(target)
    }
}

/// The refusal fields every gated tool gives the agent, after `leading`.
pub(crate) fn refusal(
    leading: Map<String, Value>,
    host: &str,
    decision: &Decision,
) -> Map<String, Value> {
    let mut reply = leading;
    reply.insert("scope".into(), json!("refused"));
    reply.insert("reason_code".into(), json!(decision.code));
    reply.insert("reason_detail".into(), json!(decision.detail));
    reply.insert(
        "error".into(),
        json!(format!(
            "RoE refused egress to {}: {}",
            python_repr_str(host),
            decision.detail
        )),
    );
    reply
}

/// Why a gated request gave no response.
#[derive(Debug)]
pub(crate) enum GateError {
    /// The RoE refused this host.
    Refused(String, Decision),
    /// The request failed; Python's `httpx.HTTPError`.
    Http(HttpError),
    /// An error that the Python tools do not handle.
    Raised(Fail),
}

/// Sends a GET and follows redirects itself, checking each host before it is
/// contacted. `request.url` is replaced on every hop.
pub(crate) async fn gated_get(
    host: &dyn ProbeHost,
    request: &HttpRequest,
    rules: &RoeRules,
) -> Result<HttpResponse, GateError> {
    let malformed = |_| {
        GateError::Refused(
            String::new(),
            Decision::refuse("INVALID_TARGET", "malformed redirect URL"),
        )
    };
    let mut current = request.url.clone();
    for _ in 0..=MAX_REDIRECTS {
        let name = SplitUrl::parse(&current).map_err(malformed)?.hostname();
        let decision = rules.evaluate(&name);
        if !decision.allow {
            return Err(GateError::Refused(name, decision));
        }
        let url = httpx_url(&current)
            .map_err(|error| GateError::Raised(python_error("InvalidURL", error)))?;
        check_contacted_host(&url, &name, rules)?;
        let hop = HttpRequest {
            url,
            ..request.clone()
        };
        let response = send(host, hop).await.map_err(|error| match error.kind {
            "InvalidURL" => GateError::Raised(python_error("InvalidURL", error.message)),
            _ => GateError::Http(error),
        })?;
        let location = response.header("location").unwrap_or("");
        if !matches!(response.status, 301 | 302 | 303 | 307 | 308) || location.is_empty() {
            return Ok(response);
        }
        current = url_join(&current, location).map_err(malformed)?;
    }
    Err(GateError::Http(HttpError {
        kind: "TooManyRedirects",
        message: format!(
            "exceeded {MAX_REDIRECTS} redirects for {}",
            python_repr_str(&request.url)
        ),
    }))
}

/// The HTTP client's URL parser may read another host out of `url` than the
/// RoE check did, for example a decimal IPv4 address. That host must pass too.
fn check_contacted_host(url: &str, checked: &str, rules: &RoeRules) -> Result<(), GateError> {
    let Ok(parsed) = Url::parse(url) else {
        return Ok(()); // The client parses it the same way and does not connect.
    };
    let contacted = parsed.host_str().unwrap_or("");
    let contacted = contacted.trim_start_matches('[').trim_end_matches(']');
    let same_address =
        parse_address(contacted).is_some_and(|address| parse_address(checked) == Some(address));
    let unicode = url::quirks::domain_to_unicode(contacted);
    if contacted == checked || same_address || unicode == checked {
        return Ok(());
    }
    let decision = rules.evaluate(contacted);
    if decision.allow {
        Ok(())
    } else {
        Err(GateError::Refused(contacted.into(), decision))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::research::recon_replay::{RecordedHost, each_unit};

    const UNITS: &str = include_str!("../../fixtures/parity-units/recon_text.json");

    #[test]
    fn decisions_match_recorded_python_calls() {
        each_unit(UNITS, "evaluate_target", |args, expected| {
            let decision = RoeRules::from_document(&args[0]).evaluate(args[1].as_str().unwrap());
            let actual = json!([decision.allow, decision.code, decision.detail]);
            assert_eq!(actual, *expected, "{} {}", args[0], args[1]);
        });
    }

    #[test]
    fn rules_come_from_the_plan_directory_then_the_workspace() {
        let root = tempfile::tempdir().unwrap();
        let rules = |case: Value, workspace: Option<&Path>| {
            RoeRules::load(&*RecordedHost::new(&case, root.path()), workspace)
        };
        let roe = |host: &str| json!({"machine_enforcement": {"in_scope": [host]}}).to_string();
        std::fs::create_dir(root.path().join("plan")).unwrap();
        std::fs::write(root.path().join("plan/roe.json"), roe("workspace.test")).unwrap();
        std::fs::write(root.path().join("roe.json"), roe("plan.test")).unwrap();

        assert!(!rules(json!({}), None).evaluate("workspace.test").allow);
        let bound = rules(json!({}), Some(root.path()));
        assert!(bound.evaluate("workspace.test").allow);
        let plan = json!({"env": {"DECEPTICON_PLAN_DIR": "<workspace>"}});
        let plan = rules(plan, Some(root.path()));
        assert!(plan.evaluate("plan.test").allow);
        assert!(!plan.evaluate("workspace.test").allow);
    }

    async fn fetch(url: &str, http: Value) -> (Result<HttpResponse, GateError>, Value) {
        let host = RecordedHost::new(&json!({"http": http}), Path::new("/"));
        let rules = RoeRules::from_document(&json!({"machine_enforcement": {
            "in_scope": ["a.test", "b.test", "*"],
            "out_of_scope": ["127.0.0.1", "evil.test"],
        }}));
        let reply = gated_get(&*host, &HttpRequest::new("GET", url, 1.0), &rules).await;
        (reply, host.sent())
    }

    #[tokio::test]
    async fn every_redirect_is_checked_before_it_is_followed() {
        let to = |location: &str| json!({"status": 302, "headers": {"Location": location}});
        let (reply, sent) = fetch(
            "http://a.test/",
            json!({"GET http://a.test/": to("//evil.test/x")}),
        )
        .await;
        let refused = matches!(reply, Err(GateError::Refused(host, decision))
            if host == "evil.test" && decision.code == "OUT_OF_SCOPE");
        assert!(refused);
        assert_eq!(sent.as_array().unwrap().len(), 1);

        let (reply, sent) = fetch("http://a.test/", json!({"GET http://a.test/": to("/")})).await;
        assert!(matches!(reply, Err(GateError::Http(error)) if error.kind == "TooManyRedirects"));
        assert_eq!(sent.as_array().unwrap().len(), MAX_REDIRECTS + 1);
    }

    #[tokio::test]
    async fn a_host_the_client_reads_differently_is_checked_too() {
        let (reply, sent) = fetch("http://2130706433/", json!({})).await;
        assert!(matches!(reply, Err(GateError::Refused(..))), "{reply:?}");
        assert_eq!(sent, json!([]));
    }
}
