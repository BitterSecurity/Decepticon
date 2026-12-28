//! Display labels for backend agent names.

const LABELS: [(&str, &str); 17] = [
    ("decepticon", "Decepticon"),
    ("soundwave", "Soundwave"),
    ("autohunt", "Autohunt"),
    ("recon", "Recon"),
    ("exploit", "Exploit"),
    ("postexploit", "PostExploit"),
    ("analyst", "Analyst"),
    ("reverser", "Reverser"),
    ("contract_auditor", "Contract Auditor"),
    ("cloud_hunter", "Cloud Hunter"),
    ("ad_operator", "AD Operator"),
    ("vulnresearch", "VulnResearch"),
    ("scanner", "Scanner"),
    ("detector", "Detector"),
    ("verifier", "Verifier"),
    ("patcher", "Patcher"),
    ("exploiter", "Exploiter"),
];

/// Known label, or the snake_case name in title case.
pub fn label_for_agent(name: &str) -> String {
    if name.is_empty() {
        return "idle".into();
    }
    if let Some((_, label)) = LABELS.iter().find(|(key, _)| *key == name) {
        return (*label).into();
    }
    let words: Vec<String> = name
        .split('_')
        .map(|word| {
            let mut chars = word.chars();
            let first = chars
                .next()
                .map(|ch| ch.to_uppercase().to_string())
                .unwrap_or_default();
            first + chars.as_str()
        })
        .collect();
    words.join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_known_unknown_and_missing_agents() {
        assert_eq!(label_for_agent("ad_operator"), "AD Operator");
        assert_eq!(label_for_agent("new_agent_x"), "New Agent X");
        assert_eq!(label_for_agent(""), "idle");
    }
}
