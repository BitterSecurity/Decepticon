//! IAM policy privilege escalation, S3 bucket names and user-data secrets.

use std::sync::LazyLock;

use fancy_regex::Regex;
use quantum_agent_harness::prelude::Fail;
use serde_json::{Map, Value, json};

use crate::python_json::loads;
use crate::python_text::{regex, regex_error};
use crate::python_tool::{object, truthy};
use crate::python_value::{string, text};

/// Action, severity, title, explanation.
const PRIVESC_PRIMITIVES: &[(&str, &str, &str, &str)] = &[
    (
        "iam:createaccesskey",
        "critical",
        "IAM CreateAccessKey privilege escalation",
        "Grants the ability to mint access keys for any user, including admins.",
    ),
    (
        "iam:updateloginprofile",
        "critical",
        "IAM UpdateLoginProfile privilege escalation",
        "Grants password reset for any user including admins — console takeover.",
    ),
    (
        "iam:putuserpolicy",
        "critical",
        "IAM PutUserPolicy privilege escalation",
        "Can attach inline policies to any user, granting arbitrary permissions.",
    ),
    (
        "iam:attachuserpolicy",
        "critical",
        "IAM AttachUserPolicy privilege escalation",
        "Can attach managed policies to any user, including AdministratorAccess.",
    ),
    (
        "iam:attachrolepolicy",
        "critical",
        "IAM AttachRolePolicy privilege escalation",
        "Can attach managed policies to any role, enabling role takeover.",
    ),
    (
        "iam:putrolepolicy",
        "critical",
        "IAM PutRolePolicy privilege escalation",
        "Can attach inline policies to any role — arbitrary permission grant.",
    ),
    (
        "iam:createpolicyversion",
        "high",
        "IAM CreatePolicyVersion with SetAsDefault",
        "Can replace any managed policy version with an attacker-crafted one.",
    ),
    (
        "iam:passrole",
        "high",
        "iam:PassRole primitive",
        "Dangerous when combined with compute services (lambda/ec2/ecs) to assume any role.",
    ),
    (
        "sts:assumerole",
        "medium",
        "sts:AssumeRole grant",
        "Direct role takeover if the trust policy allows the caller.",
    ),
    (
        "lambda:createfunction",
        "high",
        "lambda:CreateFunction primitive",
        "Dangerous paired with iam:PassRole — create a Lambda with any execution role.",
    ),
    (
        "lambda:updatefunctioncode",
        "high",
        "lambda:UpdateFunctionCode primitive",
        "Replace a trusted Lambda's code — persistence + lateral movement.",
    ),
    (
        "ec2:runinstances",
        "high",
        "ec2:RunInstances primitive",
        "Launch EC2 with an instance profile → role takeover via metadata.",
    ),
];

struct Findings(Vec<Value>);

impl Findings {
    fn add(&mut self, severity: &str, title: &str, detail: &str, action: &str, resource: &str) {
        let id = format!("iam-{:04}", self.0.len() + 1);
        self.0.push(json!({
            "id": id,
            "severity": severity,
            "title": title,
            "detail": detail,
            "action": action,
            "resource": resource,
        }));
    }
}

fn as_list(value: &Value) -> Vec<Value> {
    match value {
        Value::Null => Vec::new(),
        Value::Array(items) => items.clone(),
        other => vec![other.clone()],
    }
}

fn joined(items: &[Value]) -> String {
    items.iter().map(text).collect::<Vec<_>>().join(", ")
}

/// Privilege escalation findings for an IAM policy document.
pub(crate) fn analyze_iam_policy(policy: &str) -> Result<Vec<Value>, Fail> {
    let data = match loads(policy) {
        Ok(data) => data,
        Err(error) if error.is_decode_error() => {
            return Ok(vec![json!({
                "id": "iam.parse-error",
                "severity": "info",
                "title": "Not valid JSON",
                "detail": "",
                "action": null,
                "resource": null,
            })]);
        }
        Err(error) => return Err(error.into()),
    };
    let mut findings = Findings(Vec::new());
    let statements = object(&data)?.get("Statement").unwrap_or(&Value::Null);
    for statement in as_list(statements) {
        audit_statement(object(&statement)?, &mut findings)?;
    }
    Ok(findings.0)
}

fn audit_statement(statement: &Map<String, Value>, findings: &mut Findings) -> Result<(), Fail> {
    let given = |key| statement.get(key).filter(|value| truthy(value));
    let effect = match given("Effect") {
        Some(effect) => string(effect, "lower")?.to_lowercase(),
        None => "allow".into(),
    };
    if effect != "allow" {
        return Ok(());
    }
    let resources: Vec<_> = match given("Resource") {
        Some(resource) => as_list(resource).iter().map(text).collect(),
        None => vec!["*".into()],
    };
    // NotAction grants every action except the listed ones, and an explicit
    // empty Action grants nothing, so the keys decide and not their values.
    let actions = if let Some(actions) = statement.get("Action") {
        as_list(actions)
    } else if let Some(excluded) = statement.get("NotAction") {
        if resources.iter().any(|resource| resource == "*") {
            add_not_action(&as_list(excluded), findings);
        }
        return Ok(());
    } else {
        vec![json!("*")]
    };
    for action in &actions {
        let action = text(action).to_lowercase();
        for resource in &resources {
            audit_grant(&action, resource, findings);
        }
    }
    Ok(())
}

fn add_not_action(excluded: &[Value], findings: &mut Findings) {
    let mut excluded = joined(excluded);
    if excluded.is_empty() {
        excluded = "(none)".into();
    }
    findings.add(
        "high",
        "Allow NotAction on all resources (near-wildcard)",
        &format!(
            "Effect=Allow with NotAction on Resource=* grants every action except: {excluded} — effectively a near-wildcard privilege over the account."
        ),
        "*",
        "*",
    );
}

fn audit_grant(action: &str, resource: &str, findings: &mut Findings) {
    if action == "*" && resource == "*" {
        findings.add(
            "critical",
            "Wildcard Action on Wildcard Resource",
            "Effect=Allow, Action=*, Resource=* — account takeover.",
            action,
            resource,
        );
        return;
    }
    if action.ends_with(":*") && resource == "*" {
        let service = action.split(':').next().unwrap_or_default();
        findings.add(
            "high",
            &format!("Wildcard {action} on all resources"),
            &format!("All {service} actions allowed account-wide."),
            action,
            resource,
        );
    }
    let primitive = action.trim_matches('*');
    if let Some((_, severity, title, detail)) = PRIVESC_PRIMITIVES
        .iter()
        .find(|(name, ..)| *name == primitive)
    {
        findings.add(severity, title, detail, action, resource);
    }
}

/// `s3://name`, virtual-hosted and path-style references. Python folds the
/// Turkish dotted and dotless i into `[a-z]` when it ignores case.
static BUCKETS: LazyLock<[Regex; 3]> = LazyLock::new(|| {
    [
        r"(?i)s3://([a-z0-9ıİ][a-z0-9ıİ.\-]{1,61}[a-z0-9ıİ])(?:/|$)",
        r"(?i)(?<![A-Za-z0-9ıİ.-])([a-z0-9ıİ][a-z0-9ıİ.\-]{1,61}[a-z0-9ıİ])\.s3(?:[-.][a-z0-9ıİ-]+)?\.amazonaws\.com",
        r"(?i)(?<![A-Za-z0-9ıİ.-])s3(?:[-.][a-z0-9ıİ-]+)?\.amazonaws\.com/([a-z0-9ıİ][a-z0-9ıİ.\-]{1,61}[a-z0-9ıİ])(?:/|$)",
    ]
    .map(regex)
});

/// Every distinct S3 bucket name in `text`, in pattern then text order.
pub(crate) fn scan_bucket_names(text: &str) -> Result<Vec<String>, Fail> {
    let mut names = Vec::new();
    for pattern in BUCKETS.iter() {
        for found in pattern.captures_iter(text) {
            let found = found.map_err(regex_error)?;
            let name = found.get(1).map_or("", |name| name.as_str()).to_lowercase();
            let name = name.trim_end_matches('.').to_owned();
            if !name.is_empty() && !names.contains(&name) && name != "s3" {
                names.push(name);
            }
        }
    }
    Ok(names)
}

static SECRETS: LazyLock<[(&str, Regex); 6]> = LazyLock::new(|| {
    [
        ("aws_access_key", r"AKIA[0-9A-Z]{16}"),
        (
            "aws_secret_key",
            r"(?<![A-Za-z0-9+/])[A-Za-z0-9+/]{40}(?![A-Za-z0-9+/])",
        ),
        (
            "ssh_private_key",
            r"-----BEGIN (?:RSA |EC |OPENSSH )?PRIVATE KEY-----",
        ),
        ("github_token", r"ghp_[A-Za-z0-9]{36}"),
        ("slack_token", r"xox[baprs]-[A-Za-z0-9\-]{10,}"),
        (
            "password_literal",
            r#"(?i)(password|passwd|pwd)\s*[:=]\s*[^\s"']{6,}"#,
        ),
    ]
    .map(|(kind, pattern)| (kind, regex(pattern)))
});

/// Embedded secrets in user-data, as `{"kind", "snippet"}` with 80 characters
/// at most.
pub(crate) fn scan_user_data(text: &str) -> Result<Vec<Value>, Fail> {
    let mut hits = Vec::new();
    for (kind, pattern) in SECRETS.iter() {
        for found in pattern.find_iter(text) {
            let found = found.map_err(regex_error)?;
            let snippet: String = found.as_str().chars().take(80).collect();
            hits.push(json!({"kind": kind, "snippet": snippet}));
        }
    }
    Ok(hits)
}
