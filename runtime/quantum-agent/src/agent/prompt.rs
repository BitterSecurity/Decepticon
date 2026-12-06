//! Built-in role prompt assembly from the OSS prompt fragments.

pub mod policy;

use chrono::{DateTime, Utc};

const CACHE_BOUNDARY: &str = "\n\n---\n\n";
const FAITHFUL_REPORTING: &str = include_str!("../../assets/prompts/faithful_reporting.md");
const VERIFICATION_GATE: &str = include_str!("../../assets/prompts/verification_gate.md");
const FINDING_PROTOCOL: &str = include_str!("../../assets/prompts/finding_protocol_pointer.md");
const OUTPUT_DISCIPLINE: &str = include_str!("../../assets/prompts/output_discipline.md");
const ANALYST_MINDSET: &str = include_str!("../../assets/prompts/analyst_mindset.md");
const BASH_PROMPT: &str = include_str!("../../assets/prompts/bash.md");
const LANGUAGE: &str = include_str!("../../assets/prompts/language.md");

fn role_fragment(role: &str) -> Option<&'static str> {
    Some(match role {
        "ad_operator" => include_str!("../../assets/prompts/standard/ad_operator.md"),
        "analyst" => include_str!("../../assets/prompts/standard/analyst.md"),
        "autohunt" => include_str!("../../assets/prompts/standard/autohunt.md"),
        "cloud_hunter" => include_str!("../../assets/prompts/standard/cloud_hunter.md"),
        "contract_auditor" => include_str!("../../assets/prompts/standard/contract_auditor.md"),
        "decepticon" => include_str!("../../assets/prompts/standard/decepticon.md"),
        "exploit" => include_str!("../../assets/prompts/standard/exploit.md"),
        "finding_reporter" => include_str!("../../assets/prompts/standard/finding_reporter.md"),
        "finding_verifier" => include_str!("../../assets/prompts/standard/finding_verifier.md"),
        "forensicator" => include_str!("../../assets/prompts/standard/forensicator.md"),
        "ics_operator" => include_str!("../../assets/prompts/standard/ics_operator.md"),
        "iot_operator" => include_str!("../../assets/prompts/standard/iot_operator.md"),
        "mobile_operator" => include_str!("../../assets/prompts/standard/mobile_operator.md"),
        "osint_operator" => include_str!("../../assets/prompts/standard/osint_operator.md"),
        "phisher" => include_str!("../../assets/prompts/standard/phisher.md"),
        "postexploit" => include_str!("../../assets/prompts/standard/postexploit.md"),
        "recon" => include_str!("../../assets/prompts/standard/recon.md"),
        "reverser" => include_str!("../../assets/prompts/standard/reverser.md"),
        "soundwave" => include_str!("../../assets/prompts/standard/soundwave.md"),
        "supply_chain_operator" => {
            include_str!("../../assets/prompts/standard/supply_chain_operator.md")
        }
        "wireless_operator" => {
            include_str!("../../assets/prompts/standard/wireless_operator.md")
        }
        "detector" => include_str!("../../assets/prompts/plugins/detector.md"),
        "exploiter" => include_str!("../../assets/prompts/plugins/exploiter.md"),
        "patcher" => include_str!("../../assets/prompts/plugins/patcher.md"),
        "scanner" => include_str!("../../assets/prompts/plugins/scanner.md"),
        "verifier" => include_str!("../../assets/prompts/plugins/verifier.md"),
        "vulnresearch" => include_str!("../../assets/prompts/plugins/vulnresearch.md"),
        _ => return None,
    })
}

fn operational(role: &str) -> bool {
    matches!(
        role,
        "recon"
            | "exploit"
            | "postexploit"
            | "analyst"
            | "reverser"
            | "contract_auditor"
            | "cloud_hunter"
            | "ad_operator"
    )
}

/// Build the static OSS prompt sections and date/language fragments. Tool
/// surface selection is supplied by the role factory, as in Python.
pub fn build_at(role: &str, bash: bool, now: DateTime<Utc>) -> Result<String, String> {
    let role_prompt = role_fragment(role).ok_or_else(|| format!("Unknown prompt role: {role}"))?;
    let mut sections = vec![role_prompt];
    if operational(role) {
        sections.extend([
            FAITHFUL_REPORTING,
            VERIFICATION_GATE,
            FINDING_PROTOCOL,
            OUTPUT_DISCIPLINE,
            ANALYST_MINDSET,
        ]);
    } else if role == "decepticon" {
        sections.extend([
            FAITHFUL_REPORTING,
            FINDING_PROTOCOL,
            OUTPUT_DISCIPLINE,
            ANALYST_MINDSET,
        ]);
    }
    if bash {
        sections.push(BASH_PROMPT);
    }
    sections.push(CACHE_BOUNDARY);
    let current_date = format!(
        "<CURRENT_DATE>Today is {} (UTC {}). Use this date for all reporting and timestamps.</CURRENT_DATE>",
        now.format("%Y-%m-%d"),
        now.format("%H:%M")
    );
    sections.push(&current_date);
    sections.push(LANGUAGE);
    Ok(sections.join("\n\n"))
}

pub fn build(role: &str, bash: bool) -> Result<String, String> {
    build_at(role, bash, Utc::now())
}

/// Apply the local operator language and selected-model adaptation after
/// assembling the same sections as the Python `load_prompt` path.
pub fn render_at(
    role: &str,
    bash: bool,
    now: DateTime<Utc>,
    language: &str,
    model: &str,
    claude_compat_enabled: bool,
) -> Result<String, String> {
    let prompt = build_at(role, bash, now)?;
    let prompt = policy::pin_language(prompt, language);
    Ok(policy::claude_compat(prompt, model, claude_compat_enabled))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::Deserialize;
    use sha2::{Digest, Sha256};

    #[derive(Deserialize)]
    struct Case {
        role: String,
        bash: bool,
        date: DateTime<Utc>,
        sha256: String,
        chars: usize,
    }

    #[derive(Deserialize)]
    struct RenderCase {
        role: String,
        bash: bool,
        language: String,
        model: String,
        date: DateTime<Utc>,
        sha256: String,
        chars: usize,
    }

    #[test]
    fn all_builtin_prompt_fragments_match_recorded_python_assembly() {
        let cases: Vec<Case> =
            serde_json::from_str(include_str!("../../fixtures/prompt_builder_cases.json"))
                .expect("Python prompt cases");
        assert_eq!(cases.len(), 27);
        for case in cases {
            let actual = build_at(&case.role, case.bash, case.date).expect("known prompt role");
            assert_eq!(actual.chars().count(), case.chars, "{} length", case.role);
            assert_eq!(
                format!("{:x}", Sha256::digest(actual.as_bytes())),
                case.sha256,
                "{} content",
                case.role
            );
        }
    }

    #[test]
    fn unknown_role_does_not_fall_back_to_another_prompt() {
        assert!(build_at("not-a-role", false, Utc::now()).is_err());
    }

    #[test]
    fn complete_prompt_render_matches_recorded_python_load_prompt() {
        let cases: Vec<RenderCase> =
            serde_json::from_str(include_str!("../../fixtures/prompt_render_cases.json"))
                .expect("Python render cases");
        assert_eq!(cases.len(), 6);
        for case in cases {
            let actual = render_at(
                &case.role,
                case.bash,
                case.date,
                &case.language,
                &case.model,
                true,
            )
            .expect("known prompt role");
            assert_eq!(actual.chars().count(), case.chars, "{} length", case.role);
            assert_eq!(
                format!("{:x}", Sha256::digest(actual.as_bytes())),
                case.sha256,
                "{} content",
                case.role
            );
        }
    }
}
