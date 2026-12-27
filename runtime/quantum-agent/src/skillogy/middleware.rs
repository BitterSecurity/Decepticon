//! Skill access through the Skillogy service, in place of the skill files.
//!
//! `DecepticonSkillsMiddleware` stays the default. This middleware takes its
//! slot only when `enabled_from_env` says so.

use std::sync::Arc;

use quantum_agent_harness::agents::{
    Fut, Middleware, MiddlewareRef, ModelCall, ModelResult, Next, content_blocks, system_message,
};
use quantum_agent_harness::prelude::{BackendRef, Fail, ToolRef, tool_fn};
use serde_json::{Map, Value, json};

use super::{Raised, SkillScope, SkillogyClient, tools};
use crate::python_call::Args;
use crate::python_json::dumps_ascii;
use crate::python_tool::{strip, truthy, type_name};
use crate::python_value::{python_repr, python_repr_str};
use crate::skills::{DecepticonSkillsMiddleware, sources_for_role};

const POLICY_PROMPT: &str = include_str!("policy_prompt.txt");
const LOAD_DOC: &str = include_str!("load_skill.txt");

/// The phase that a role works in. Other roles get no quick reference.
const PHASE_FOR_ROLE: [(&str, &str); 22] = [
    ("recon", "reconnaissance"),
    ("exploit", "web-exploitation"),
    ("finding_verifier", "reporting"),
    ("finding_reporter", "reporting"),
    ("postexploit", "post-exploit"),
    ("ad_operator", "active-directory"),
    ("cloud_hunter", "cloud"),
    ("mobile_operator", "mobile"),
    ("wireless_operator", "wireless"),
    ("phisher", "phishing"),
    ("analyst", "analyst"),
    ("contract_auditor", "smart-contracts"),
    ("reverser", "reverse-engineering"),
    ("osint_operator", "osint"),
    ("iot_operator", "iot"),
    ("ics_operator", "ics-ot"),
    ("forensicator", "dfir"),
    ("supply_chain_operator", "supply-chain"),
    ("blue_cell", "adversary-emulation"),
    ("soundwave", "planning"),
    ("autohunt", "planning"),
    ("decepticon", "orchestration"),
];

/// Phase, skill path, purpose.
const COMMON_SKILLS: [(&str, &str, &str); 15] = [
    (
        "orchestration",
        "/skills/standard/decepticon/kill-chain-analysis/SKILL.md",
        "Analyze supported attack paths",
    ),
    (
        "reconnaissance",
        "/skills/standard/recon/passive-recon/SKILL.md",
        "Public-source reconnaissance",
    ),
    (
        "reconnaissance",
        "/skills/standard/recon/web-recon/SKILL.md",
        "Web surface discovery",
    ),
    (
        "reconnaissance",
        "/skills/standard/recon/active-recon/SKILL.md",
        "Bounded active reconnaissance",
    ),
    (
        "web-exploitation",
        "/skills/standard/exploit/web/SKILL.md",
        "Web technique routing",
    ),
    (
        "web-exploitation",
        "/skills/standard/exploit/ad/SKILL.md",
        "Active Directory exploitation",
    ),
    (
        "post-exploit",
        "/skills/standard/post-exploit/credential-access/SKILL.md",
        "Credential access methods",
    ),
    (
        "post-exploit",
        "/skills/standard/post-exploit/c2-sliver/SKILL.md",
        "Sliver operations",
    ),
    (
        "reverse-engineering",
        "/skills/standard/reverser/triage/SKILL.md",
        "Binary triage",
    ),
    (
        "reverse-engineering",
        "/skills/standard/reverser/ghidra/SKILL.md",
        "Ghidra analysis",
    ),
    (
        "active-directory",
        "/skills/standard/ad/netexec/SKILL.md",
        "AD service assessment",
    ),
    (
        "active-directory",
        "/skills/standard/ad/adcs-esc1/SKILL.md",
        "ADCS ESC1 validation",
    ),
    (
        "cloud",
        "/skills/standard/cloud/aws-iam-enum/SKILL.md",
        "AWS IAM enumeration",
    ),
    (
        "cloud",
        "/skills/standard/cloud/entra-enum/SKILL.md",
        "Entra ID enumeration",
    ),
    (
        "planning",
        "/skills/standard/soundwave/threat-profile/emulation/SKILL.md",
        "Adversary emulation profiles",
    ),
];

/// Whether an agent uses the Skillogy service.
pub fn enabled_from_env() -> bool {
    enabled(&|name| std::env::var(name).ok())
}

/// Off unless a variable turns it on. Python differs here: it treats an unset or
/// blank `DECEPTICON_USE_SKILLOGY` as on.
fn enabled(lookup: &dyn Fn(&str) -> Option<String>) -> bool {
    let value = |name: &str| strip(&lookup(name).unwrap_or_default()).to_lowercase();
    if value("DECEPTICON_SKILL_BACKEND") == "skillogy_brain" {
        return true;
    }
    let switch = value("DECEPTICON_USE_SKILLOGY");
    !matches!(switch.as_str(), "" | "0" | "false" | "no" | "off")
}

/// The middleware for an agent's skills slot: the skill files, or the service.
pub fn skills_slot(
    backend: BackendRef,
    role: &str,
    use_service: bool,
) -> Result<MiddlewareRef, Fail> {
    if use_service {
        return Ok(Arc::new(SkillogyMiddleware::for_role(role)?));
    }
    Ok(Arc::new(DecepticonSkillsMiddleware::for_role(
        backend, role,
    )?))
}

/// A few known skills of the role's phase, or nothing.
fn phase_block(role: &str, scope: &SkillScope) -> String {
    let Some((_, phase)) = PHASE_FOR_ROLE.iter().find(|(name, _)| *name == role) else {
        return String::new();
    };
    let known: String = COMMON_SKILLS
        .iter()
        .filter(|(of, path, _)| {
            of == phase && scope.0.iter().any(|prefix| path.starts_with(prefix))
        })
        .map(|(_, path, purpose)| format!("- {path} — {purpose}\n"))
        .collect();
    if known.is_empty() {
        return known;
    }
    format!(
        "\n\n[Skillogy quick reference]\n{known}These are examples, not required startup calls. Use find_skill for other specialist knowledge.\nTo find a skill by objective, expand the objective into domain terms — find_skill(query=\"<tools, technique names, protocols, artefacts>\", subdomain=\"{phase}\"). Terms are matched and stemmed individually against each skill's curated trigger list, so you need the domain's vocabulary, not the corpus's. ATT&CK ids go in mitre_id, never in query.\n"
    )
}

pub struct SkillogyMiddleware {
    tools: Vec<ToolRef>,
    prompt: String,
}

impl SkillogyMiddleware {
    /// The service of `DECEPTICON_SKILLOGY_URL`, limited to the role's skills.
    pub fn for_role(role: &str) -> Result<Self, Fail> {
        let scope = SkillScope::new(sources_for_role(role)?, role)?;
        Ok(Self::new(SkillogyClient::from_env()?, scope, role))
    }

    fn new(client: SkillogyClient, scope: SkillScope, role: &str) -> Self {
        let prompt = format!("{POLICY_PROMPT}{}", phase_block(role, &scope));
        let mut all = tools(client.clone(), scope.clone());
        all.insert(1, load_skill_tool(client, scope));
        Self { tools: all, prompt }
    }
}

impl Middleware for SkillogyMiddleware {
    fn name(&self) -> String {
        "SkillogyMiddleware".into()
    }

    fn tools(&self) -> Vec<ToolRef> {
        self.tools.clone()
    }

    fn has_wrap_model_call(&self) -> bool {
        true
    }

    fn wrap_model_call<'a>(
        &'a self,
        mut request: ModelCall,
        next: Next<'a>,
    ) -> Fut<'a, Result<ModelResult, Fail>> {
        request.system = Some(with_prompt(request.system.as_ref(), &self.prompt));
        next.run(request)
    }
}

fn with_prompt(system: Option<&Value>, prompt: &str) -> Value {
    let mut blocks = content_blocks(system);
    blocks.push(json!({"type": "text", "text": prompt}));
    system_message(json!(blocks))
}

fn load_skill_tool(client: SkillogyClient, scope: SkillScope) -> ToolRef {
    tool_fn(
        "load_skill",
        LOAD_DOC.trim_end(),
        json!({
            "type": "object",
            "properties": {"name_or_path": {"type": "string"}},
            "required": ["name_or_path"],
        }),
        move |args, _| {
            let (client, scope) = (client.clone(), scope.clone());
            async move { load(&client, &scope, &args).await.map(Value::String) }
        },
    )
    .into_ref()
}

pub(super) async fn load(
    client: &SkillogyClient,
    scope: &SkillScope,
    args: &Map<String, Value>,
) -> Result<String, Fail> {
    let target = Args::new("load_skill", args).required("name_or_path")?;
    let reply = match fetch(client, scope, target).await {
        Ok(Ok(props)) => return Ok(render(&props, target)),
        Ok(Err(missing)) => missing,
        Err(error) => format!("load_skill failed: {}", error.repr()),
    };
    Ok(dumps_ascii(&json!({"error": reply})))
}

/// The properties of a skill, or the reply for a skill that is not there.
type Found = Result<Map<String, Value>, String>;

async fn fetch(client: &SkillogyClient, scope: &SkillScope, target: &str) -> Result<Found, Raised> {
    let shown = python_repr_str(target);
    let path = if target.starts_with("/skills/") {
        json!(target)
    } else {
        let mut payload = json!({"limit": 10, "query": target});
        scope.apply(&mut payload);
        let hits = client.list("/v1/skills:find", &payload, "hits").await;
        match path_of(target, &hits.map_err(super::bad_request)?)? {
            Some(path) => path,
            None => {
                let missing = format!("no Skill with name or path matching {shown}");
                return Ok(Err(missing));
            }
        }
    };
    let mut payload = json!({"name_or_path": path});
    scope.apply(&mut payload);
    let Some(body) = client.post("/v1/skills:load", &payload).await? else {
        return Ok(Err(format!("no Skill at path {shown}")));
    };
    match body.get("props") {
        Some(Value::Object(props)) => Ok(Ok(props.clone())),
        Some(other) if truthy(other) => Err(Raised(
            "TypeError",
            format!("'{}' object is not a mapping", type_name(other)),
        )),
        _ => Ok(Ok(Map::new())),
    }
}

/// The path of the first hit whose name is exactly `target`.
fn path_of(target: &str, hits: &[Value]) -> Result<Option<Value>, Raised> {
    let mut exact = None;
    for hit in hits {
        let hit = super::object(hit)?;
        if exact.is_none() && hit.get("name").is_some_and(|name| name == target) {
            exact = Some(hit);
        }
    }
    let path = exact.map(|hit| hit.get("path").cloned());
    match path {
        Some(None) => Err(Raised("KeyError", "path".into())),
        found => Ok(found.flatten()),
    }
}

/// The skill body under a short header. The other properties serve the search.
fn render(props: &Map<String, Value>, target: &str) -> String {
    let text = |name: &str| match props.get(name) {
        Some(Value::String(text)) => text.clone(),
        Some(value) if truthy(value) => python_repr(value),
        _ => String::new(),
    };
    let path = match text("path") {
        path if path.is_empty() => target.to_owned(),
        path => path,
    };
    let directory = path
        .rsplit_once('/')
        .map_or("/", |(directory, _)| directory);
    let description = match strip(&text("description")) {
        "" => String::new(),
        description => format!(" — {description}"),
    };
    let name = text("name");
    let body = text("body");
    // Python `rstrip`: the first character keeps the start of the body.
    let body = &strip(&format!("|{body}"))[1..].to_owned();
    format!("Base directory for this skill: {directory}\nSkill: {name}{description}\n\n{body}\n")
}

#[cfg(test)]
mod tests;
