//! Provider errors as messages that say what to do, without the secrets that a
//! provider may repeat in its error body.

use std::sync::LazyLock;

use fancy_regex::Regex;
use quantum_agent_harness::prelude::Fail;

use crate::python_text::regex;
use crate::python_url::SplitUrl;

const RETRYABLE: [u16; 7] = [408, 425, 429, 500, 502, 503, 504];
const FATAL: [u16; 4] = [400, 401, 403, 404];

/// Errors of this runtime and of the answer's parser, which say enough.
const UNTOUCHED: [&str; 4] = [
    "LLMTimeoutError",
    "ModelPreflightError",
    "OpenAIRefusalError",
    "OutputParserException",
];

static SECRETS: LazyLock<[(Regex, &str); 4]> = LazyLock::new(|| {
    [
        (regex(r"(?i)\bBearer\s+[\w.\-+/=]+"), "Bearer [REDACTED]"),
        (regex(r"\bsk-(?:ant-)?[\w.\-]{8,}"), "[REDACTED]"),
        (
            regex(
                r#"(?i)(['"]?(?:authorization|x-api-key|api[_-]?key)['"]?\s*[:=]\s*)(['"]?)[^'"\s,}]+\2"#,
            ),
            "${1}${2}[REDACTED]${2}",
        ),
        (regex(r"\b[A-Za-z0-9_\-]{24,}\b"), "[REDACTED]"),
    ]
});
static CREDENTIAL: LazyLock<Regex> = LazyLock::new(|| {
    regex(
        r#"(?i)\bBearer\s+[\w.\-+/=]+|\bsk-(?:ant-)?[\w.\-]{8,}|['"]?(?:authorization|x-api-key|api[_-]?key)['"]?\s*[:=]\s*['"]?[^'"\s,}]+"#,
    )
});
static POLICY: LazyLock<Regex> = LazyLock::new(|| {
    regex(
        r"(?i)\b(?:cyber_policy|content_policy_violation|ContentPolicyViolationError)\b|flagged for possible cybersecurity risk",
    )
});
static STATUS: LazyLock<Regex> =
    LazyLock::new(|| regex(r"(?i)(?:error\s*code|status(?:_code)?|http)\D{0,8}(\d{3})"));

/// These patterns have no nested repeats and no backtracking limit.
fn found(pattern: &Regex, text: &str) -> bool {
    pattern.is_match(text).unwrap_or(true)
}

/// Removes everything that looks like a credential.
pub fn redact_secrets(text: &str) -> String {
    let mut text = text.to_owned();
    for (pattern, replacement) in SECRETS.iter() {
        text = pattern.replace_all(&text, *replacement).into_owned();
    }
    text
}

/// `url` without `user:password@`, for log lines. This runtime refuses a model
/// URL with credentials and never prints one.
pub fn redact_url_credentials(url: &str) -> Result<String, Fail> {
    let Ok(parts) = SplitUrl::parse(url) else {
        return Ok(url.into());
    };
    if parts.scheme.is_empty() || !parts.netloc.contains('@') {
        return Ok(url.into());
    }
    let port = parts
        .port()?
        .map_or(String::new(), |port| format!(":{port}"));
    let netloc = format!("***@{}{port}", parts.hostname());
    Ok(SplitUrl { netloc, ..parts }.unsplit())
}

/// A provider error as Python's OpenAI client raises it.
pub(crate) struct ProviderError<'a> {
    /// The Python class name.
    pub class: &'a str,
    pub message: &'a str,
    /// The HTTP status, when the error is a refused request.
    pub status: Option<u16>,
}

impl<'a> ProviderError<'a> {
    fn new(kind: &'a str, message: &'a str) -> Self {
        let (class, refused) = match kind {
            "OpenAIConnectionError" => ("APIConnectionError", false),
            "OpenAITimeoutError" => ("APITimeoutError", false),
            "OpenAIInvalidRequestError" => ("BadRequestError", true),
            "OpenAIAuthenticationError" => ("AuthenticationError", true),
            "OpenAIPermissionDeniedError" => ("PermissionDeniedError", true),
            "OpenAIModelNotFoundError" => ("NotFoundError", true),
            "OpenAIRateLimitError" => ("RateLimitError", true),
            "OpenAIAPIError" => ("InternalServerError", true),
            "APIStatusError"
            | "ConflictError"
            | "UnprocessableEntityError"
            | "OpenAIContextOverflowError"
            | "OpenAIAPIContextOverflowError" => (kind, true),
            _ => (kind, false),
        };
        let code = message.strip_prefix("Error code: ").filter(|_| refused);
        Self {
            class,
            message,
            status: code
                .and_then(|code| code.get(..3))
                .and_then(|code| code.parse().ok()),
        }
    }

    fn is_policy_rejection(&self) -> bool {
        found(&POLICY, &format!("{}: {}", self.class, self.message))
    }

    fn status_in_message(&self) -> Option<u16> {
        let captures = STATUS.captures(self.message).ok()??;
        captures.get(1)?.as_str().parse().ok()
    }

    /// Whether another attempt cannot help. Unknown errors count as retryable.
    pub(crate) fn is_fatal(&self) -> bool {
        if self.is_policy_rejection() {
            return true;
        }
        let transport = ["LLMTimeoutError", "ConnectError", "ReadTimeout"];
        if transport.contains(&self.class) {
            return false;
        }
        match self.status {
            Some(status) if FATAL.contains(&status) => true,
            Some(status) if RETRYABLE.contains(&status) => false,
            _ => self
                .status_in_message()
                .is_some_and(|status| FATAL.contains(&status)),
        }
    }

    fn is_unreachable(&self) -> bool {
        let class = self.class.to_lowercase();
        let message = self.message.to_lowercase();
        let refused = self.status.is_some_and(|status| FATAL.contains(&status));
        let named = ["connect", "timeout", "refused", "unreachable"];
        let said = ["connection refused", "connect error", "unreachable"];
        !refused
            && (named.iter().any(|word| class.contains(word))
                || said.iter().any(|words| message.contains(words)))
    }

    fn is_bad_request(&self) -> bool {
        self.class.to_lowercase().contains("badrequest")
            || self.status == Some(400)
            || self.status_in_message() == Some(400)
    }

    /// What to tell the operator, or `None` when the error is fine as it is.
    pub(crate) fn advice(&self, model: &str) -> Option<String> {
        if self.is_policy_rejection() {
            return Some(policy_advice(model));
        }
        if self.is_unreachable() {
            return Some(format!(
                "LLM proxy unreachable ({}): {}. Check 'decepticon logs litellm' for details.",
                self.class,
                redact_secrets(self.message)
            ));
        }
        let fatal = if self.is_fatal() {
            "non-retryable provider error: "
        } else {
            ""
        };
        let advice = self
            .routing_advice(fatal, model)
            .or_else(|| self.refusal_advice(fatal, model))
            .or_else(|| self.limit_advice(fatal, model));
        match advice {
            Some(advice) => Some(format!("{advice}{}", redact_secrets(self.message))),
            None => found(&CREDENTIAL, self.message).then(|| {
                format!(
                    "{fatal}Model '{model}' failed with an unclassified provider error. Underlying: {}",
                    redact_secrets(self.message)
                )
            }),
        }
    }

    fn routing_advice(&self, fatal: &str, model: &str) -> Option<String> {
        let message = self.message.to_lowercase();
        if self.is_bad_request() && message.contains("invalid model name") {
            return Some(format!(
                "{fatal}Model '{model}' is not available through the LiteLLM proxy. Verify its static route in config/litellm.yaml or dynamic environment configuration (DECEPTICON_MODEL*, DECEPTICON_LITELLM_MODELS, CUSTOM_OPENAI_*, or OLLAMA_MODEL). Restart the proxy, inspect its startup logs, and query /v1/models for the models available to your key.\nUnderlying: "
            ));
        }
        message.contains("no fallback model group found").then(|| {
            format!(
                "Model '{model}' failed and no provider fallback was available for it. Either configure another auth method in DECEPTICON_AUTH_PRIORITY or fix the upstream error.\nUnderlying: "
            )
        })
    }

    fn refusal_advice(&self, fatal: &str, model: &str) -> Option<String> {
        let (class, message) = (self.class.to_lowercase(), self.message.to_lowercase());
        if self.is_bad_request() {
            return Some(format!(
                "{fatal}Model '{model}' rejected the request (400). This usually means a parameter the model no longer supports (e.g. temperature on Claude Opus 4.7). Underlying: "
            ));
        }
        if class.contains("authentication")
            || message.contains("code: 401")
            || message.contains("invalid_api_key")
        {
            return Some(format!(
                "{fatal}Model '{model}' rejected your credentials (401). Check the API key for that provider in ~/.decepticon/.env, or run 'decepticon onboard --reset'.\nUnderlying: "
            ));
        }
        let forbidden = class.contains("permissiondenied")
            || class.contains("forbidden")
            || message.contains("code: 403");
        forbidden.then(|| {
            format!(
                "{fatal}Model '{model}' refused access (403). The provider accepted your credentials but forbids this model (region lock, plan tier, or org policy). Verify your account can use that model, or route to another method via DECEPTICON_AUTH_PRIORITY.\nUnderlying: "
            )
        })
    }

    fn limit_advice(&self, fatal: &str, model: &str) -> Option<String> {
        let (class, message) = (self.class.to_lowercase(), self.message.to_lowercase());
        if message.contains("no deployments available") || message.contains("cooldown") {
            return Some(format!(
                "Model '{model}' has no available deployments — LiteLLM cooled it down after repeated failures. This is usually a masked upstream error (e.g. a 400/401/404 from the provider on the previous attempt), not a true quota rate limit, so retrying alone may not clear it. Check the LiteLLM proxy logs for the cooled-down deployment's underlying exception and fix the root cause (model id, endpoint URL, or credentials), or add a fallback method to DECEPTICON_AUTH_PRIORITY.\nUnderlying: "
            ));
        }
        if class.contains("ratelimit") || message.contains("code: 429") {
            return Some(format!(
                "Model '{model}' hit the provider's rate limit (429). Add another method to DECEPTICON_AUTH_PRIORITY so the agent can fall back when this happens.\nUnderlying: "
            ));
        }
        (class.contains("notfound") || message.contains("code: 404")).then(|| {
            format!(
                "{fatal}Model '{model}' is not registered in the LiteLLM proxy (404). For local Ollama, set OLLAMA_MODEL to something you actually pulled ('ollama list'). For cloud providers, check that the model id matches config/litellm.yaml.\nUnderlying: "
            )
        })
    }
}

fn policy_advice(model: &str) -> String {
    let route = if model.starts_with("auth/") {
        "This auth/ route uses subscription/OAuth access; API-project Daybreak approval does not establish access on this product surface."
    } else {
        "For approved API Daybreak access, verify the exact project and model."
    };
    format!(
        "non-retryable provider policy rejection: Model '{model}' was blocked by the upstream provider's cybersecurity/content safeguards. Review the request and verify access for this account, model and product surface. {route} Changing authentication priority is not a policy-access fix. Details: decepticon logs litellm. https://developers.openai.com/api/docs/guides/safety-checks/cybersecurity"
    )
}

/// Replaces the message of a provider error. The kind stays, because fallback
/// and summarization decide by it; Python raises `RuntimeError` instead.
pub(super) fn explain(error: Fail, model: &str) -> Fail {
    let Fail::Py(kind, message) = error else {
        return error;
    };
    if UNTOUCHED.contains(&kind) {
        return Fail::Py(kind, message);
    }
    let advice = ProviderError::new(kind, &message).advice(model);
    Fail::Py(kind, advice.unwrap_or(message))
}
