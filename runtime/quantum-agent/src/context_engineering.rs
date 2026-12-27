//! Repairs for common model mistakes in tool calls, and what a model supports.
//! As in Python, no agent installs these helpers.

use std::collections::HashSet;

use serde_json::{Value, json};

use crate::python_json::{loads, pretty_ascii};
use crate::python_tool::strip;

/// Null for the words that models write when they mean it.
pub fn coerce_nullish(value: Value) -> Value {
    const WORDS: [&str; 5] = ["", "null", "none", "undefined", "n/a"];
    let word = value.as_str().map(|text| strip(text).to_lowercase());
    match word {
        Some(word) if WORDS.contains(&word.as_str()) => Value::Null,
        _ => value,
    }
}

/// Parses an object or list that a model wrote as a string.
pub fn coerce_json_string(value: Value) -> Value {
    let Some(text) = value.as_str().map(strip) else {
        return value;
    };
    let is_wrapped = |open, close| text.starts_with(open) && text.ends_with(close);
    if !is_wrapped('{', '}') && !is_wrapped('[', ']') {
        return value;
    }
    loads(text).unwrap_or(value)
}

/// The reply to a call of a tool that does not exist.
pub fn hallucinated_tool_reply(tool_name: &str, available: &[&str]) -> String {
    let wanted = tool_name.to_lowercase();
    let letters: HashSet<char> = wanted.chars().collect();
    let mut best = ("", 0.0);
    for tool in available {
        let name = tool.to_lowercase();
        if !name.contains(&wanted) && !wanted.contains(&name) {
            continue;
        }
        let shared = name.chars().collect::<HashSet<_>>();
        let shared = shared.intersection(&letters).count() as f64;
        let score = shared / wanted.chars().count().max(1) as f64;
        if score > best.1 {
            best = (tool, score);
        }
    }
    let mut message = format!("Tool '{tool_name}' does not exist.");
    if !best.0.is_empty() {
        message.push_str(&format!(" Did you mean '{}'?", best.0));
    }
    let mut names = available.to_vec();
    names.sort_unstable();
    names.truncate(20);
    message.push_str(&format!(" Available tools: {}", names.join(", ")));
    if available.len() > 20 {
        message.push_str(&format!(" ... and {} more.", available.len() - 20));
    }
    pretty_ascii(&json!({"error": message}))
}

/// What a model supports, judged by its name.
#[derive(Clone, Debug)]
pub struct ModelCapabilities {
    model: String,
}

impl ModelCapabilities {
    pub fn new(model: &str) -> Self {
        Self {
            model: model.to_lowercase(),
        }
    }

    fn is_any(&self, names: &[&str]) -> bool {
        names.iter().any(|name| self.model.contains(name))
    }

    pub fn supports_images(&self) -> bool {
        self.is_any(&[
            "gpt-4o",
            "gpt-4-turbo",
            "gpt-4-vision",
            "claude-3",
            "claude-sonnet",
            "claude-opus",
            "claude-4",
            "gemini",
            "llava",
            "cogvlm",
            "qwen-vl",
        ])
    }

    pub fn supports_strict_schemas(&self) -> bool {
        self.is_any(&["gpt-4", "gpt-3.5", "claude", "gemini"])
    }

    pub fn supports_prompt_cache(&self) -> bool {
        self.is_any(&["claude", "anthropic"])
    }

    pub fn max_tool_calls_per_turn(&self) -> usize {
        if self.is_any(&["gpt-4"]) {
            128
        } else if self.is_any(&["claude"]) {
            50
        } else {
            20
        }
    }

    /// Leaves out the tools that need images when the model cannot read them.
    pub fn filter_tools<T>(&self, tools: Vec<T>, needs_images: impl Fn(&T) -> bool) -> Vec<T> {
        if self.supports_images() {
            return tools;
        }
        tools
            .into_iter()
            .filter(|tool| !needs_images(tool))
            .collect()
    }
}

/// A system prompt with its most stable part first, so that a provider can
/// cache the start of it.
pub fn cache_optimized_prompt(system: &str, scope: &str, skills: &str, context: &str) -> String {
    let sections = [
        ("Engagement Scope", scope),
        ("Loaded Skills", skills),
        ("Current Context", context),
    ];
    let sections = sections.iter().filter(|(_, text)| !text.is_empty());
    sections.fold(system.to_owned(), |prompt, (title, text)| {
        format!("{prompt}\n\n\n## {title}\n{text}")
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::research::recon_replay::each_unit;

    const UNITS: &str = include_str!("../fixtures/parity-units/internals_middleware.json");

    #[test]
    fn helpers_match_recorded_python_calls() {
        each_unit(UNITS, "coerce_nullish", |args, expected| {
            assert_eq!(coerce_nullish(args[0].clone()), *expected, "{}", args[0]);
        });
        each_unit(UNITS, "coerce_json_string", |args, expected| {
            assert_eq!(
                coerce_json_string(args[0].clone()),
                *expected,
                "{}",
                args[0]
            );
        });
        each_unit(UNITS, "hallucinated_tool", |args, expected| {
            let tools = args[1].as_array().unwrap();
            let tools: Vec<_> = tools.iter().map(|tool| tool.as_str().unwrap()).collect();
            let reply = hallucinated_tool_reply(args[0].as_str().unwrap(), &tools);
            assert_eq!(json!(reply), *expected);
        });
        each_unit(UNITS, "cache_prompt", |args, expected| {
            let [system, scope, skills, context] =
                [0, 1, 2, 3].map(|at| args[at].as_str().unwrap());
            let prompt = cache_optimized_prompt(system, scope, skills, context);
            assert_eq!(json!(prompt), *expected);
        });
    }

    #[test]
    fn capabilities_match_recorded_python_calls() {
        each_unit(UNITS, "model_capabilities", |args, expected| {
            let model = ModelCapabilities::new(args[0].as_str().unwrap());
            let tools =
                model.filter_tools(vec!["bash", "view_image"], |tool| *tool == "view_image");
            let actual = json!([
                model.supports_images(),
                model.supports_strict_schemas(),
                model.supports_prompt_cache(),
                model.max_tool_calls_per_turn(),
                tools
            ]);
            assert_eq!(actual, *expected, "{}", args[0]);
        });
    }
}
