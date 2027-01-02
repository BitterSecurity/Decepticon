//! Curated reference catalogue captured from the Python OSS source.

use std::sync::LazyLock;

use serde::{Deserialize, Serialize};

const SOURCE: &str = include_str!("../../fixtures/reference_catalog.json");

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ReferenceEntry {
    pub slug: String,
    pub name: String,
    pub url: String,
    pub category: String,
    pub topics: Vec<String>,
    pub use_cases: Vec<String>,
    pub fetch_hint: String,
    pub description: String,
}

static REFERENCES: LazyLock<Vec<ReferenceEntry>> =
    LazyLock::new(|| serde_json::from_str(SOURCE).expect("Python-recorded reference catalogue"));

pub fn all() -> &'static [ReferenceEntry] {
    &REFERENCES
}

pub fn get(slug: &str) -> Option<&'static ReferenceEntry> {
    all().iter().find(|entry| entry.slug == slug)
}

pub fn by_category(category: &str) -> Vec<&'static ReferenceEntry> {
    all()
        .iter()
        .filter(|entry| entry.category == category)
        .collect()
}

pub fn for_topic(topic: &str) -> Vec<&'static ReferenceEntry> {
    let needle = topic.to_lowercase();
    all()
        .iter()
        .filter(|entry| {
            entry.topics.iter().any(|value| {
                let value = value.to_lowercase();
                value == needle || value.contains(&needle)
            })
        })
        .collect()
}

pub fn suggest(vuln_class: &str, goal: &str) -> Vec<&'static ReferenceEntry> {
    let mut picks = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut add = |entries: Vec<&'static ReferenceEntry>| {
        for entry in entries {
            if seen.insert(entry.slug.as_str()) {
                picks.push(entry);
            }
        }
    };
    if !vuln_class.is_empty() {
        add(for_topic(vuln_class));
    }
    if !goal.is_empty() {
        add(for_topic(goal));
    }
    for category in ["payload-library", "methodology", "report-corpus"] {
        add(by_category(category));
    }
    picks
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};

    #[test]
    fn python_recorded_catalogue_has_stable_order_and_queries() {
        assert_eq!(all().len(), 14);
        assert_eq!(
            format!("{:x}", Sha256::digest(SOURCE.as_bytes())),
            "08eaa107f6462e37544ec2b6af5030d096ae2429881f710c382b90aa76da2955"
        );
        assert_eq!(all()[0].slug, "hackerone-reports");
        assert_eq!(all()[13].slug, "excalibur");
        assert_eq!(get("excalibur").unwrap().fetch_hint, "web");
        let slugs = |entries: Vec<&ReferenceEntry>| -> Vec<String> {
            entries
                .into_iter()
                .map(|entry| entry.slug.clone())
                .collect()
        };
        assert_eq!(
            slugs(by_category("cve-poc")),
            vec![
                "trickest-cve".to_owned(),
                "penetration-testing-poc".to_owned()
            ]
        );
        assert_eq!(
            slugs(suggest("ssrf", "")),
            vec![
                "payloads-all-the-things".to_owned(),
                "all-about-bug-bounty".to_owned(),
                "hackerone-reports".to_owned(),
            ]
        );
    }
}
