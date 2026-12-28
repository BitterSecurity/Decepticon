//! `config.configurable` of a run, read fresh for every request.

use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Map, Value};

use crate::commands::role_purpose::RolePurpose;
use crate::env::Env;
use crate::error::{Error, Result};
use crate::utils::run_controls::read_run_controls;

static WORKFLOW_ID: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"^[a-z][a-z0-9_-]{0,127}$").ok());
static WORKFLOW_VERSION: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z0-9][A-Za-z0-9._+-]{0,127}$").ok());

/// Submit, answer and resume all use this, so they cannot disagree on the
/// workspace. The model is a graph input, not configuration.
pub fn build_configurable(
    env: &Env,
    purpose: RolePurpose,
    workspace: &str,
) -> Result<Option<Value>> {
    if purpose == RolePurpose::Intake {
        return Ok(None);
    }
    read_run_controls(env)?;
    let mut config = Map::new();
    match purpose {
        RolePurpose::Planning => add_workflow(
            env,
            &mut config,
            "DECEPTICON_PLANNING_WORKFLOW",
            "planning_workflow",
        )?,
        RolePurpose::Execution => {
            add_workflow(env, &mut config, "DECEPTICON_WORKFLOW", "workflow")?
        }
        RolePurpose::Observation | RolePurpose::Intake => {}
    }
    if let Some(engagement) = env.non_empty("DECEPTICON_ENGAGEMENT") {
        config.insert("engagement_name".into(), engagement.into());
        config.insert("workspace_path".into(), workspace.into());
    }
    if let Some(target) = env.non_empty("DECEPTICON_TARGET") {
        let confirmed = env.get("DECEPTICON_AUTHORIZATION_CONFIRMED").as_deref() == Some("true");
        config.insert("target_value".into(), target.into());
        config.insert(
            "target_type".into(),
            env.text("DECEPTICON_TARGET_TYPE").into(),
        );
        config.insert("authorization_confirmed".into(), confirmed.into());
    }
    Ok((!config.is_empty()).then_some(Value::Object(config)))
}

fn add_workflow(
    env: &Env,
    config: &mut Map<String, Value>,
    variable: &str,
    field: &str,
) -> Result<()> {
    let (id_name, version_name) = (format!("{variable}_ID"), format!("{variable}_VERSION"));
    let (id, version) = (env.non_empty(&id_name), env.non_empty(&version_name));
    if version.is_some() && id.is_none() {
        return Err(Error::new(format!("{version_name} requires {id_name}.")));
    }
    for (name, value, pattern, suffix) in [
        (id_name, id, &WORKFLOW_ID, "id"),
        (version_name, version, &WORKFLOW_VERSION, "version"),
    ] {
        let Some(value) = value else { continue };
        if !pattern
            .as_ref()
            .is_some_and(|pattern| pattern.is_match(&value))
        {
            return Err(Error::new(format!(
                "Invalid trusted workflow setting: {name}."
            )));
        }
        config.insert(format!("{field}_{suffix}"), value.into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_untrusted_workflow_values() {
        let env = Env::from_pairs([("DECEPTICON_WORKFLOW_ID", "Bad Id")]);
        let error = build_configurable(&env, RolePurpose::Execution, "/w").expect_err("invalid");
        assert_eq!(
            error.message,
            "Invalid trusted workflow setting: DECEPTICON_WORKFLOW_ID."
        );
        assert_eq!(
            build_configurable(&env, RolePurpose::Planning, "/w"),
            Ok(None)
        );
        assert_eq!(
            build_configurable(&env, RolePurpose::Intake, "/w"),
            Ok(None)
        );
    }
}
