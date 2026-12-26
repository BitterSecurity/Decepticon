use serde::Serialize;
use std::path::Path;

pub const STANDARD_GRAPH_IDS: &[&str] = &[
    "decepticon",
    "recon",
    "autohunt",
    "soundwave",
    "exploit",
    "finding_verifier",
    "finding_reporter",
    "postexploit",
    "analyst",
    "reverser",
    "contract_auditor",
    "cloud_hunter",
    "ad_operator",
    "phisher",
    "mobile_operator",
    "wireless_operator",
    "osint_operator",
    "iot_operator",
    "ics_operator",
    "forensicator",
    "supply_chain_operator",
];

pub const PLUGIN_GRAPH_IDS: &[&str] = &[
    "vulnresearch",
    "scanner",
    "detector",
    "verifier",
    "patcher",
    "exploiter",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RuntimeBundles {
    pub standard: bool,
    pub plugins: bool,
}

impl Default for RuntimeBundles {
    fn default() -> Self {
        Self {
            standard: true,
            plugins: false,
        }
    }
}

impl RuntimeBundles {
    pub fn require_admitted_plugins(self, admitted_openshell: bool) -> Result<Self, String> {
        if self.plugins && !admitted_openshell {
            return Err(
                "plugins bundle requires an admitted OpenShell workspace; set DECEPTICON_OPENSHELL_ENDPOINT"
                    .into(),
            );
        }
        Ok(self)
    }
}

/// Which allowlist tier won, matching Python `PluginResolution`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PluginResolution {
    pub source: String,
    pub value: Option<String>,
    pub enabled: Vec<String>,
}

impl PluginResolution {
    fn bundles(&self) -> RuntimeBundles {
        let wildcard = self.enabled.iter().any(|name| name == "*");
        RuntimeBundles {
            standard: wildcard || self.enabled.iter().any(|name| name == "standard"),
            plugins: wildcard || self.enabled.iter().any(|name| name == "plugins"),
        }
    }
}

fn names_from_csv(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
        .collect()
}

fn enabled_from_names(names: &[String]) -> Vec<String> {
    // An allowlist that names nothing enables nothing; only "*" enables all.
    if names.iter().any(|name| name == "*") {
        return vec!["*".into()];
    }
    let mut enabled = names.to_vec();
    enabled.sort();
    enabled.dedup();
    enabled
}

fn names_from_toml(value: &toml::Value) -> Option<Vec<String>> {
    match value {
        toml::Value::String(raw) => Some(names_from_csv(raw)),
        toml::Value::Array(values) => Some(
            values
                .iter()
                .map(|value| match value {
                    toml::Value::String(name) => name.trim().to_owned(),
                    value => value.to_string(),
                })
                .filter(|name| !name.is_empty())
                .collect(),
        ),
        _ => None,
    }
}

fn value_text_from_toml(value: &toml::Value) -> Option<String> {
    match value {
        toml::Value::String(raw) => Some(raw.trim().to_owned()),
        toml::Value::Array(values) => Some(
            values
                .iter()
                .map(|value| match value {
                    toml::Value::String(name) => name.trim().to_owned(),
                    value => value.to_string(),
                })
                .filter(|name| !name.is_empty())
                .collect::<Vec<_>>()
                .join(","),
        ),
        _ => None,
    }
}

fn resolution_from_toml(source: &str, value: &toml::Value) -> Option<PluginResolution> {
    Some(PluginResolution {
        source: source.to_owned(),
        value: Some(value_text_from_toml(value)?),
        enabled: enabled_from_names(&names_from_toml(value)?),
    })
}

fn default_resolution() -> PluginResolution {
    PluginResolution {
        source: "default".into(),
        value: None,
        enabled: vec!["standard".into()],
    }
}

pub fn explain_runtime_bundles_at(env: &str, cwd: &Path) -> PluginResolution {
    let env_value = env.trim();
    if !env_value.is_empty() {
        return PluginResolution {
            source: "env".into(),
            value: Some(env_value.to_owned()),
            enabled: enabled_from_names(&names_from_csv(env_value)),
        };
    }
    for (file, keys, source) in [
        (
            ".decepticon.toml",
            &["plugins", "enabled"][..],
            "local_toml",
        ),
        (
            "pyproject.toml",
            &["tool", "decepticon", "plugins", "enabled"][..],
            "pyproject",
        ),
    ] {
        let path = cwd.join(file);
        let document_text = match std::fs::read_to_string(&path) {
            Ok(document_text) => document_text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => {
                eprintln!(
                    "Plugin configuration skipped at {}: {error}",
                    path.display()
                );
                continue;
            }
        };
        let document: toml::Value = match toml::from_str(&document_text) {
            Ok(document) => document,
            Err(error) => {
                eprintln!(
                    "Plugin configuration skipped at {}: {error}",
                    path.display()
                );
                continue;
            }
        };
        if let Some(resolution) = keys
            .iter()
            .try_fold(&document, |node, key| node.get(*key))
            .and_then(|value| resolution_from_toml(source, value))
        {
            return resolution;
        }
    }
    default_resolution()
}

pub fn select_runtime_bundles_at(env: &str, cwd: &Path) -> RuntimeBundles {
    explain_runtime_bundles_at(env, cwd).bundles()
}

pub fn selected_plugin_resolution() -> Result<PluginResolution, String> {
    let cwd = std::env::current_dir()
        .map_err(|error| format!("cannot resolve plugin configuration directory: {error}"))?;
    Ok(explain_runtime_bundles_at(
        &std::env::var("DECEPTICON_PLUGINS").unwrap_or_default(),
        &cwd,
    ))
}

pub fn selected_runtime_bundles() -> Result<RuntimeBundles, String> {
    Ok(selected_plugin_resolution()?.bundles())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selection_matches_the_python_loader() {
        #[derive(serde::Deserialize)]
        struct Case {
            env: Option<String>,
            config: Option<String>,
            standard: bool,
            plugins: bool,
            source: String,
            value: Option<String>,
            enabled: Vec<String>,
        }
        #[derive(serde::Deserialize)]
        struct Fixture {
            cases: Vec<Case>,
        }
        let fixture: Fixture = serde_json::from_str(include_str!(
            "../tests/fixtures/plugin_allowlist_parity.json"
        ))
        .expect("parity fixture");
        let mismatches: Vec<_> = fixture
            .cases
            .iter()
            .filter_map(|case| {
                let checkout = tempfile::tempdir().expect("checkout");
                if let Some(config) = &case.config {
                    std::fs::write(
                        checkout.path().join(".decepticon.toml"),
                        format!("[plugins]\nenabled = {config}\n"),
                    )
                    .expect("checkout config");
                }
                let env = case.env.as_deref().unwrap_or("");
                let selected = select_runtime_bundles_at(env, checkout.path());
                let resolution = explain_runtime_bundles_at(env, checkout.path());
                let expected = RuntimeBundles {
                    standard: case.standard,
                    plugins: case.plugins,
                };
                let expected_resolution = PluginResolution {
                    source: case.source.clone(),
                    value: case.value.clone(),
                    enabled: case.enabled.clone(),
                };
                (selected != expected || resolution != expected_resolution).then(|| {
                    format!(
                        "env={:?} config={:?}: expected {expected:?} {expected_resolution:?}, got {selected:?} {resolution:?}",
                        case.env, case.config
                    )
                })
            })
            .collect();
        assert!(mismatches.is_empty(), "{}", mismatches.join("\n"));
    }

    #[test]
    fn env_then_checkout_then_project_config_controls_selection() {
        let checkout = tempfile::tempdir().expect("checkout");
        std::fs::write(
            checkout.path().join("pyproject.toml"),
            "[tool.decepticon.plugins]\nenabled = ['plugins']\n",
        )
        .expect("project config");
        assert_eq!(
            select_runtime_bundles_at("", checkout.path()),
            RuntimeBundles {
                standard: false,
                plugins: true,
            }
        );
        assert_eq!(
            explain_runtime_bundles_at("", checkout.path()),
            PluginResolution {
                source: "pyproject".into(),
                value: Some("plugins".into()),
                enabled: vec!["plugins".into()],
            }
        );
        std::fs::write(
            checkout.path().join(".decepticon.toml"),
            "[plugins]\nenabled = ['standard']\n",
        )
        .expect("checkout config");
        assert_eq!(
            select_runtime_bundles_at("", checkout.path()),
            RuntimeBundles::default()
        );
        assert_eq!(
            explain_runtime_bundles_at("", checkout.path()),
            PluginResolution {
                source: "local_toml".into(),
                value: Some("standard".into()),
                enabled: vec!["standard".into()],
            }
        );
        assert_eq!(
            select_runtime_bundles_at("plugins", checkout.path()),
            RuntimeBundles {
                standard: false,
                plugins: true,
            }
        );
        std::fs::write(checkout.path().join(".decepticon.toml"), "invalid = [\n")
            .expect("invalid checkout config");
        assert_eq!(
            select_runtime_bundles_at("", checkout.path()),
            RuntimeBundles {
                standard: false,
                plugins: true,
            }
        );
    }

    #[test]
    fn graph_manifests_match_the_builtin_roster() {
        let roster = crate::roles::builtin_roster();
        let mut standard: Vec<_> =
            crate::roles::for_parent(&roster.specs, "decepticon", &["standard"])
                .into_iter()
                .map(|spec| spec.name.as_str())
                .collect();
        standard.extend(["decepticon", "soundwave", "autohunt"]);
        standard.sort_unstable();
        let mut expected = STANDARD_GRAPH_IDS.to_vec();
        expected.sort_unstable();
        assert_eq!(standard, expected);

        let mut plugins: Vec<_> =
            crate::roles::for_parent(&roster.specs, "vulnresearch", &["plugins"])
                .into_iter()
                .map(|spec| spec.name.as_str())
                .collect();
        plugins.push("vulnresearch");
        plugins.sort_unstable();
        let mut expected = PLUGIN_GRAPH_IDS.to_vec();
        expected.sort_unstable();
        assert_eq!(plugins, expected);
    }

    #[test]
    fn plugin_selection_requires_admitted_openshell() {
        assert!(
            RuntimeBundles::default()
                .require_admitted_plugins(false)
                .is_ok()
        );
        let plugins = RuntimeBundles {
            standard: false,
            plugins: true,
        };
        assert!(plugins.require_admitted_plugins(true).is_ok());
        assert_eq!(
            plugins.require_admitted_plugins(false).unwrap_err(),
            "plugins bundle requires an admitted OpenShell workspace; set DECEPTICON_OPENSHELL_ENDPOINT"
        );
    }
}
