//! Operator language policy and Claude-family prompt adaptation.

use std::collections::HashMap;
use std::sync::LazyLock;

use regex::Regex;

static LANGUAGE_ALIASES: LazyLock<HashMap<String, String>> = LazyLock::new(|| {
    serde_json::from_str(include_str!(
        "../../../assets/prompts/language_aliases.json"
    ))
    .expect("built-in language aliases")
});
static LANGUAGE_NAMES: LazyLock<HashMap<String, String>> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../../../assets/prompts/language_names.json"))
        .expect("built-in language names")
});
static CLAUDE_TERMS: LazyLock<Vec<(String, String)>> = LazyLock::new(|| {
    let mut terms: Vec<(String, String)> =
        serde_json::from_str(include_str!("../../../assets/prompts/claude4_terms.json"))
            .expect("built-in Claude term map");
    terms.sort_by_key(|(term, _)| std::cmp::Reverse(term.len()));
    terms
});
static CLAUDE_FAMILY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)claude[-/\.](?:opus|sonnet|haiku)-(4|[5-9])(?:[-.]\d+)*")
        .expect("static Claude model pattern")
});

static PERSONA: LazyLock<String> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../../../assets/prompts/claude4_persona.json"))
        .expect("built-in Claude persona")
});
const WENYAN_POLICY: &str = include_str!("../../../assets/prompts/wenyan_policy.md");

pub fn language_policy(language: &str) -> Option<String> {
    let language = language.trim();
    if language.is_empty() || language.eq_ignore_ascii_case("en") {
        return None;
    }
    let lower = language.to_lowercase();
    let resolved = LANGUAGE_ALIASES
        .get(&lower)
        .map_or(lower.as_str(), String::as_str);
    if resolved == "wenyan" {
        return Some(WENYAN_POLICY.into());
    }
    let name = LANGUAGE_NAMES
        .get(resolved)
        .map_or(language, String::as_str);
    Some(format!(
        "<LANGUAGE_POLICY>\nYou MUST respond in {name} for all operator-facing prose.\n\n- All operator-facing prose (interview questions, menu options, explanations,\n  summaries, status updates, error messages) MUST be in {name}.\n- Tool calls, tool arguments, and structured payloads (JSON fields, code\n  blocks, file paths, command output) stay in their original technical\n  form — do not translate identifiers, file names, command flags, or\n  schema field names.\n</LANGUAGE_POLICY>"
    ))
}

pub fn pin_language(prompt: String, language: &str) -> String {
    let Some(policy) = language_policy(language) else {
        return prompt;
    };
    let Some(start) = prompt.find("<LANGUAGE_POLICY>") else {
        return prompt;
    };
    let Some(end_relative) = prompt[start..].find("</LANGUAGE_POLICY>") else {
        return prompt;
    };
    let end = start + end_relative + "</LANGUAGE_POLICY>".len();
    format!("{}{}{}", &prompt[..start], policy, &prompt[end..])
}

fn is_word(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

fn replace_bounded(text: &str, needle: &str, replacement: &str) -> String {
    let mut result = String::with_capacity(text.len());
    let mut last = 0;
    for (start, _) in text.match_indices(needle) {
        let end = start + needle.len();
        let before = start > 0 && is_word(text.as_bytes()[start - 1]);
        let after = end < text.len() && is_word(text.as_bytes()[end]);
        if before || after {
            continue;
        }
        result.push_str(&text[last..start]);
        result.push_str(replacement);
        last = end;
    }
    result.push_str(&text[last..]);
    result
}

pub fn claude_compat(prompt: String, model: &str, enabled: bool) -> String {
    if !enabled || !CLAUDE_FAMILY.is_match(model) {
        return prompt;
    }
    let mut result = prompt;
    for (term, replacement) in CLAUDE_TERMS.iter() {
        result = replace_bounded(&result, term, replacement);
    }
    let persona = PERSONA.as_str();
    if result.is_empty() {
        return persona.trim_end().into();
    }
    let head: String = result.chars().take(persona.chars().count() + 32).collect();
    if head.contains("AUTHORIZATION CONTEXT:") {
        return result;
    }
    format!("{persona}{result}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::Deserialize;

    #[derive(Deserialize)]
    struct LanguageCase {
        input: String,
        output: Option<String>,
    }

    #[derive(Deserialize)]
    struct CompatCase {
        model: String,
        input: String,
        output: String,
    }

    #[derive(Deserialize)]
    struct Cases {
        languages: Vec<LanguageCase>,
        compat: Vec<CompatCase>,
    }

    #[test]
    fn recorded_python_language_and_claude_policies_match() {
        let cases: Cases =
            serde_json::from_str(include_str!("../../../fixtures/prompt_policy_cases.json"))
                .expect("Python prompt policy cases");
        assert_eq!(cases.languages.len(), 10);
        assert_eq!(cases.compat.len(), 16);
        for case in cases.languages {
            assert_eq!(
                language_policy(&case.input),
                case.output,
                "language={}",
                case.input
            );
        }
        for case in cases.compat {
            assert_eq!(
                claude_compat(case.input.clone(), &case.model, true),
                case.output,
                "model={}, input={}",
                case.model,
                case.input
            );
        }
    }

    #[test]
    fn urdu_scripts_have_distinct_response_policies() {
        for (code, name) in [
            ("ur", "Urdu (Arabic script)"),
            ("ur-Latn", "Roman Urdu (Latin script)"),
        ] {
            let policy = language_policy(code).unwrap();
            assert!(policy.contains(&format!("respond in {name} for all operator-facing prose")));
        }
    }

    #[test]
    fn disabled_claude_transform_keeps_prompt() {
        assert_eq!(
            claude_compat("Red Team".into(), "anthropic/claude-opus-4-7", false),
            "Red Team"
        );
    }
}
