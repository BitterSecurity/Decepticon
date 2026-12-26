//! OAuth 2.0 / OIDC callback auditor. It is offline: it only reads the URLs.

use indexmap::IndexMap;
use quantum_agent_harness::prelude::Fail;

use super::cookie::shannon_entropy;
use crate::evidence::python_repr_str;
use crate::python_url::{parse_qs, urlsplit};
use crate::python_value::{Py, dict, split_words};

#[derive(Debug)]
pub(crate) struct Finding {
    pub(crate) id: &'static str,
    pub(crate) severity: &'static str,
    pub(crate) title: &'static str,
    pub(crate) detail: String,
    pub(crate) recommendation: &'static str,
}

impl Finding {
    pub(crate) fn to_dict(&self) -> Py {
        dict([
            ("id", self.id.into()),
            ("severity", self.severity.into()),
            ("title", self.title.into()),
            ("detail", self.detail.as_str().into()),
            ("recommendation", self.recommendation.into()),
        ])
    }
}

/// The first value of each URL parameter; the query wins over the fragment.
struct Params(IndexMap<String, String>);

impl Params {
    fn of(url: &str) -> Result<Self, Fail> {
        let parts = urlsplit(url)?;
        let mut params = IndexMap::new();
        for source in [&parts.query, &parts.fragment] {
            for (name, values) in parse_qs(source) {
                let first = values.into_iter().next().unwrap_or_default();
                params.entry(name).or_insert(first);
            }
        }
        Ok(Self(params))
    }

    fn get(&self, name: &str) -> &str {
        self.0.get(name).map_or("", String::as_str)
    }
}

/// Checks a callback URL. With `initial_request_url`, the authorize URL the client
/// sent, it also checks what came back against what was sent.
pub(crate) fn analyze_oauth_callback(
    callback_url: &str,
    initial_request_url: Option<&str>,
    public_client: bool,
) -> Result<Vec<Finding>, Fail> {
    let mut findings = Vec::new();
    let callback = Params::of(callback_url)?;
    let initial = match initial_request_url.filter(|url| !url.is_empty()) {
        Some(url) => Params::of(url)?,
        None => Params(IndexMap::new()),
    };
    let either = |name: &str| match initial.get(name) {
        "" => callback.get(name).to_owned(),
        sent => sent.to_owned(),
    };
    if either("response_type") == "token" {
        findings.push(Finding {
            id: "oauth.implicit-flow",
            severity: "high",
            title: "Implicit flow in use",
            detail: "response_type=token delivers the access token in the URL fragment, exposing it to history and referrers. Deprecated by RFC 9700.".into(),
            recommendation: "Use authorization code + PKCE instead.",
        });
    }
    check_state(callback.get("state"), initial.get("state"), &mut findings);
    let scope = either("scope");
    check_openid_nonce(&scope, initial.get("nonce"), &mut findings);
    if !callback.get("code").is_empty() && urlsplit(callback_url)?.fragment.contains("code=") {
        findings.push(Finding {
            id: "oauth.code-in-fragment",
            severity: "high",
            title: "Authorization code delivered in URL fragment",
            detail: "Fragments are leaked via document.location and browser history.".into(),
            recommendation: "Use response_mode=query or form_post.",
        });
    }
    if public_client {
        findings.extend(pkce_finding(&initial));
    }
    check_redirect_uri(initial.get("redirect_uri"), &mut findings);
    check_scope_breadth(&scope, &mut findings);
    Ok(findings)
}

fn check_openid_nonce(scope: &str, nonce: &str, findings: &mut Vec<Finding>) {
    if split_words(scope).any(|word| word == "openid") && nonce.is_empty() {
        findings.push(Finding {
            id: "oidc.nonce-missing",
            severity: "high",
            title: "OIDC flow without nonce",
            detail: "nonce is required for OIDC implicit / hybrid flows (OIDC Core §3.1.2).".into(),
            recommendation: "Generate a per-request nonce and verify it in the ID token.",
        });
    }
}

fn check_scope_breadth(scope: &str, findings: &mut Vec<Finding>) {
    if split_words(scope).any(|word| matches!(word, "*" | "all" | "admin")) {
        findings.push(Finding {
            id: "oauth.scope-wildcard",
            severity: "medium",
            title: "Scope contains wildcard / admin token",
            detail: format!(
                "scope={} — least-privilege violation.",
                python_repr_str(scope)
            ),
            recommendation: "",
        });
    }
}

fn check_state(state: &str, sent: &str, findings: &mut Vec<Finding>) {
    if state.is_empty() {
        findings.push(Finding {
            id: "oauth.state-missing",
            severity: "high",
            title: "Callback has no state parameter",
            detail: "CSRF protection requires state. RFC 6749 §10.12.".into(),
            recommendation: "Always generate and validate a per-session state value.",
        });
        return;
    }
    let length = state.chars().count();
    if length < 32 {
        findings.push(Finding {
            id: "oauth.state-short",
            severity: "medium",
            title: "state parameter is too short",
            detail: format!(
                "state={} ({length} chars). Below the RFC 6819 recommended 128-bit equivalent.",
                python_repr_str(state)
            ),
            recommendation: "",
        });
    }
    let entropy = shannon_entropy(state);
    if entropy < 2.5 {
        findings.push(Finding {
            id: "oauth.state-low-entropy",
            severity: "medium",
            title: "state parameter has low Shannon entropy",
            detail: format!("entropy={entropy:.2} bits/char — may be predictable."),
            recommendation: "",
        });
    }
    if !sent.is_empty() && sent != state {
        findings.push(Finding {
            id: "oauth.state-mismatch",
            severity: "critical",
            title: "state returned by AS does not match initial value",
            detail: format!(
                "initial={} callback={}. Authorisation server is not echoing the client's state.",
                python_repr_str(sent),
                python_repr_str(state)
            ),
            recommendation: "",
        });
    }
}

fn pkce_finding(initial: &Params) -> Option<Finding> {
    if initial.get("code_challenge").is_empty() {
        return Some(Finding {
            id: "oauth.pkce-missing",
            severity: "high",
            title: "Public client without PKCE",
            detail: "RFC 9700 requires PKCE for all OAuth clients, especially public ones.".into(),
            recommendation: "Send code_challenge + code_challenge_method=S256.",
        });
    }
    let method = initial.0.get("code_challenge_method");
    let plain = method.is_none_or(|method| method.to_lowercase() == "plain");
    plain.then(|| Finding {
        id: "oauth.pkce-plain",
        severity: "medium",
        title: "PKCE using plain method",
        detail: "code_challenge_method=plain is weaker than S256 and forbidden for public clients."
            .into(),
        recommendation: "",
    })
}

fn check_redirect_uri(uri: &str, findings: &mut Vec<Finding>) {
    let shown = python_repr_str(uri);
    if ["%252e%252e", "%2e%2e", "../", "..%2f"]
        .iter()
        .any(|part| uri.contains(part))
    {
        findings.push(Finding {
            id: "oauth.redirect-uri-traversal",
            severity: "high",
            title: "redirect_uri contains path traversal",
            detail: format!("redirect_uri={shown}"),
            recommendation: "Validate redirect_uri against an exact-match allowlist.",
        });
    }
    if uri.contains('@') {
        findings.push(Finding {
            id: "oauth.redirect-uri-userinfo",
            severity: "medium",
            title: "redirect_uri contains userinfo component",
            detail: format!("redirect_uri={shown} — URL parser confusion candidate."),
            recommendation: "",
        });
    }
}
