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

fn from_names<'a>(names: impl Iterator<Item = &'a str>) -> RuntimeBundles {
    let names: Vec<_> = names
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .collect();
    let wildcard = names.is_empty();
    RuntimeBundles {
        standard: wildcard || names.contains(&"standard"),
        plugins: wildcard || names.contains(&"plugins"),
    }
}

fn from_raw(raw: &str) -> Option<RuntimeBundles> {
    let raw = raw.trim();
    (!raw.is_empty()).then(|| {
        if raw == "*" {
            RuntimeBundles {
                standard: true,
                plugins: true,
            }
        } else {
            from_names(raw.split(','))
        }
    })
}

fn from_toml(value: &toml::Value) -> Option<RuntimeBundles> {
    match value {
        toml::Value::String(raw) if raw == "*" => Some(RuntimeBundles {
            standard: true,
            plugins: true,
        }),
        toml::Value::String(raw) => Some(from_names(raw.split(','))),
        toml::Value::Array(values) if values.as_slice() == [toml::Value::String("*".into())] => {
            Some(RuntimeBundles {
                standard: true,
                plugins: true,
            })
        }
        toml::Value::Array(values) => {
            let names: Vec<_> = values
                .iter()
                .map(|value| match value {
                    toml::Value::String(name) => name.clone(),
                    value => value.to_string(),
                })
                .collect();
            Some(from_names(names.iter().map(String::as_str)))
        }
        _ => None,
    }
}

pub fn select_runtime_bundles_at(env: &str, cwd: &Path) -> RuntimeBundles {
    if let Some(selected) = from_raw(env) {
        return selected;
    }
    for (file, keys) in [
        (".decepticon.toml", &["plugins", "enabled"][..]),
        (
            "pyproject.toml",
            &["tool", "decepticon", "plugins", "enabled"][..],
        ),
    ] {
        let path = cwd.join(file);
        let source = match std::fs::read_to_string(&path) {
            Ok(source) => source,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => {
                eprintln!(
                    "Plugin configuration skipped at {}: {error}",
                    path.display()
                );
                continue;
            }
        };
        let document: toml::Value = match toml::from_str(&source) {
            Ok(document) => document,
            Err(error) => {
                eprintln!(
                    "Plugin configuration skipped at {}: {error}",
                    path.display()
                );
                continue;
            }
        };
        if let Some(selected) = keys
            .iter()
            .try_fold(&document, |node, key| node.get(*key))
            .and_then(from_toml)
        {
            return selected;
        }
    }
    RuntimeBundles::default()
}

pub fn selected_runtime_bundles() -> Result<RuntimeBundles, String> {
    let cwd = std::env::current_dir()
        .map_err(|error| format!("cannot resolve plugin configuration directory: {error}"))?;
    Ok(select_runtime_bundles_at(
        &std::env::var("DECEPTICON_PLUGINS").unwrap_or_default(),
        &cwd,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_match_python_wildcard_and_allowlist_behavior() {
        assert_eq!(from_raw(""), None);
        assert_eq!(from_raw("standard"), Some(RuntimeBundles::default()));
        assert_eq!(
            from_raw("plugins"),
            Some(RuntimeBundles {
                standard: false,
                plugins: true,
            })
        );
        assert_eq!(
            from_raw("*"),
            Some(RuntimeBundles {
                standard: true,
                plugins: true,
            })
        );
        assert_eq!(
            from_raw("standard,*"),
            Some(RuntimeBundles {
                standard: true,
                plugins: false,
            })
        );
        assert_eq!(
            from_toml(&toml::Value::String(" * ".into())),
            Some(RuntimeBundles {
                standard: false,
                plugins: false,
            })
        );
        assert_eq!(
            from_toml(&toml::Value::Array(vec![
                toml::Value::String(String::new()),
                toml::Value::String("*".into()),
            ])),
            Some(RuntimeBundles {
                standard: false,
                plugins: false,
            })
        );
        assert_eq!(
            from_toml(&toml::Value::Array(Vec::new())),
            Some(RuntimeBundles {
                standard: true,
                plugins: true,
            })
        );
        assert_eq!(
            from_toml(&toml::Value::Array(vec![toml::Value::String("*".into())])),
            Some(RuntimeBundles {
                standard: true,
                plugins: true,
            })
        );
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
