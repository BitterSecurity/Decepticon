//! Deterministic, diversity-ordered curl route planning.
//!
//! This module only materializes candidate routes. The caller owns probes,
//! network execution, attempt budgets, and browser fallback.

use std::collections::HashSet;

use serde::Deserialize;

use crate::url_transforms::{TransformError, iter_transformed};
use crate::waf_detector::{DetectionHit, ProfileCatalog, WafProfile};

const FAMILIES: [&str; 6] = [
    "safari_ios",
    "safari",
    "chrome_android",
    "chrome",
    "edge",
    "firefox",
];

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DeviceClass {
    #[default]
    Auto,
    Desktop,
    Mobile,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Candidate {
    pub profile_id: String,
    pub transform: String,
    pub url: String,
    pub impersonate: String,
    pub referer: String,
    pub known_bad_sizes: Option<Vec<usize>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct PriorityRoute {
    pub transform: String,
    pub impersonate: String,
    pub referer: String,
}

/// The first matching prefix wins, including `safari_ios` before `safari`.
pub fn family(tls: &str) -> &str {
    FAMILIES
        .iter()
        .find(|prefix| tls.starts_with(**prefix))
        .copied()
        .unwrap_or(tls)
}

pub fn is_mobile_tls(tls: &str) -> bool {
    tls.contains("ios") || tls.contains("android")
}

/// Build one profile's grid: referer, depth, transform, then family group.
pub fn plan_for_profile(
    url: &str,
    profile_id: &str,
    profile: &WafProfile,
    device_class: DeviceClass,
) -> Result<Vec<Candidate>, TransformError> {
    let mut groups = if profile.tls_impersonate_candidates.is_empty() {
        vec![vec!["safari".to_owned(), "chrome".to_owned()]]
    } else {
        profile.tls_impersonate_candidates.clone()
    };
    let avoid: HashSet<&str> = profile
        .tls_impersonate_avoid
        .iter()
        .map(String::as_str)
        .collect();
    let referer_order = if profile.referer_strategies.is_empty() {
        vec!["self_root".to_owned()]
    } else {
        profile.referer_strategies.clone()
    };
    let mut transform_order = if profile.url_transform_order.is_empty() {
        vec!["original".to_owned()]
    } else {
        profile.url_transform_order.clone()
    };
    let known_bad_sizes =
        (!profile.known_bad_sizes.is_empty()).then(|| profile.known_bad_sizes.clone());

    match device_class {
        DeviceClass::Mobile => {
            for group in &mut groups {
                group.retain(|tls| is_mobile_tls(tls));
            }
            for extra in ["mobile_subdomain", "am_prefix"] {
                if !transform_order.iter().any(|transform| transform == extra) {
                    transform_order.push(extra.to_owned());
                }
            }
        }
        DeviceClass::Desktop => {
            for group in &mut groups {
                group.retain(|tls| !is_mobile_tls(tls));
            }
            transform_order
                .retain(|transform| transform != "mobile_subdomain" && transform != "am_prefix");
            if transform_order.is_empty() {
                transform_order.push("original".to_owned());
            }
        }
        DeviceClass::Auto => {}
    }

    groups.retain(|group| !group.is_empty());
    for group in &mut groups {
        let mut deferred = Vec::new();
        group.retain(|tls| {
            if avoid.contains(tls.as_str()) {
                deferred.push(tls.clone());
                false
            } else {
                true
            }
        });
        group.extend(deferred);
    }
    if groups.is_empty() {
        groups = vec![vec!["safari".to_owned(), "chrome".to_owned()]];
    }

    let order: Vec<&str> = transform_order.iter().map(String::as_str).collect();
    let mut transforms = iter_transformed(url, &order)?;
    if transforms.is_empty() {
        transforms.push(("original".to_owned(), url.to_owned()));
    }

    let max_depth = groups.iter().map(Vec::len).max().unwrap_or_default();
    let mut candidates = Vec::new();
    let mut seen = HashSet::new();
    for referer in referer_order {
        for depth in 0..max_depth {
            for (transform, transformed_url) in &transforms {
                for group in &groups {
                    let Some(impersonate) = group.get(depth) else {
                        continue;
                    };
                    if seen.insert((
                        transformed_url.clone(),
                        impersonate.clone(),
                        referer.clone(),
                    )) {
                        candidates.push(Candidate {
                            profile_id: profile_id.to_owned(),
                            transform: transform.clone(),
                            url: transformed_url.clone(),
                            impersonate: impersonate.clone(),
                            referer: referer.clone(),
                            known_bad_sizes: known_bad_sizes.clone(),
                        });
                    }
                }
            }
        }
    }
    Ok(candidates)
}

/// Interleave the first three profile grids, excluding the already-run probe.
pub fn build_plan(
    url: &str,
    hits: &[DetectionHit],
    profiles: &ProfileCatalog,
    device_class: DeviceClass,
    probe_impersonate: &str,
    probe_referer: &str,
    priority: Option<&PriorityRoute>,
) -> Result<Vec<Candidate>, TransformError> {
    let empty_profile = WafProfile::default();
    let per: Vec<Vec<Candidate>> = hits
        .iter()
        .take(3)
        .map(|hit| {
            let profile_id = if hit.profile_id.is_empty() {
                "unknown_challenge"
            } else {
                &hit.profile_id
            };
            plan_for_profile(
                url,
                profile_id,
                profiles.profile(profile_id).unwrap_or(&empty_profile),
                device_class,
            )
        })
        .collect::<Result<_, _>>()?;

    let mut merged = Vec::new();
    let mut seen = HashSet::new();
    let max_len = per.iter().map(Vec::len).max().unwrap_or_default();
    for index in 0..max_len {
        for profile_plan in &per {
            let Some(candidate) = profile_plan.get(index) else {
                continue;
            };
            if candidate.url == url
                && candidate.impersonate == probe_impersonate
                && candidate.referer == probe_referer
            {
                continue;
            }
            let key = (
                candidate.url.clone(),
                candidate.impersonate.clone(),
                candidate.referer.clone(),
            );
            if seen.insert(key) {
                merged.push(candidate.clone());
            }
        }
    }

    if let Some(priority) = priority {
        let (mut front, rest): (Vec<_>, Vec<_>) = merged.into_iter().partition(|candidate| {
            candidate.transform == priority.transform
                && candidate.impersonate == priority.impersonate
                && candidate.referer == priority.referer
        });
        front.extend(rest);
        Ok(front)
    } else {
        Ok(merged)
    }
}

#[cfg(test)]
mod tests {
    use super::{family, is_mobile_tls};

    #[test]
    fn family_prefix_and_mobile_rules_match_python() {
        assert_eq!(family("safari_ios17"), "safari_ios");
        assert_eq!(family("safari17"), "safari");
        assert_eq!(family("chrome_android123"), "chrome_android");
        assert_eq!(family("chrome123"), "chrome");
        assert_eq!(family("edge122"), "edge");
        assert_eq!(family("firefox115"), "firefox");
        assert_eq!(family("custom_tls"), "custom_tls");
        assert!(is_mobile_tls("safari_ios17"));
        assert!(is_mobile_tls("chrome_android123"));
        assert!(!is_mobile_tls("chrome123"));
    }
}
