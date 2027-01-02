//! Public client metadata. No file access or installation identity.
use super::DEV_VERSION;
use std::collections::HashMap;

const OS_FAMILIES: &[&str] = &["linux", "darwin", "windows"];

pub(super) fn os_family(env: &HashMap<String, String>) -> String {
    let raw = env
        .get("DECEPTICON_HOST_OS")
        .map(|value| value.trim().to_ascii_lowercase())
        .unwrap_or_default();
    if OS_FAMILIES.contains(&raw.as_str()) {
        return raw;
    }
    match std::env::consts::OS {
        "macos" => "darwin".into(),
        "windows" => "windows".into(),
        _ => "linux".into(),
    }
}

pub(super) fn arch_slug() -> String {
    let raw = std::env::consts::ARCH.to_ascii_lowercase();
    let ok = raw
        .chars()
        .next()
        .is_some_and(|ch| ch.is_ascii_alphanumeric())
        && raw.len() <= 64
        && raw
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-'));
    if ok { raw } else { String::new() }
}

fn normalize_version(raw: &str) -> Option<String> {
    let value = raw.trim().strip_prefix('v').unwrap_or(raw.trim());
    match value.to_ascii_lowercase().as_str() {
        "" | "0.0.0" | "dev" | "latest" => None,
        // PEP 440 dev form from Python package metadata.
        _ => match value.strip_suffix(".dev0") {
            Some(base) => Some(format!("{base}-dev")),
            None => Some(value.to_owned()),
        },
    }
}

pub(super) fn resolve_version(env: &HashMap<String, String>) -> String {
    match env.get("DECEPTICON_VERSION") {
        Some(value) => normalize_version(value).unwrap_or_else(|| DEV_VERSION.into()),
        None => normalize_version(env!("CARGO_PKG_VERSION")).unwrap_or_else(|| DEV_VERSION.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_override_preserves_release_and_python_development_formats() {
        for (raw, expected) in [
            (" v3.0.0 ", "3.0.0"),
            ("3.0.0.dev0", "3.0.0-dev"),
            ("3.0.0-rc.1", "3.0.0-rc.1"),
            ("LATEST", DEV_VERSION),
            ("v0.0.0", DEV_VERSION),
            (" ", DEV_VERSION),
        ] {
            let env = HashMap::from([("DECEPTICON_VERSION".into(), raw.into())]);
            assert_eq!(resolve_version(&env), expected);
        }
    }

    #[test]
    fn host_os_accepts_only_known_families() {
        for family in OS_FAMILIES {
            let input = format!(" {} ", family.to_ascii_uppercase());
            let env = HashMap::from([("DECEPTICON_HOST_OS".into(), input)]);
            assert_eq!(os_family(&env), *family);
        }
        let unknown = HashMap::from([("DECEPTICON_HOST_OS".into(), "other".into())]);
        assert_eq!(os_family(&unknown), os_family(&HashMap::new()));
    }
}
