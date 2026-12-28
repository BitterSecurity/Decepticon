//! The answers of the setup wizard, and the settings that follow from them.

use std::collections::BTreeMap;

use super::methods::{self, METHOD_ORDER};
use super::steps::STEPS;
use crate::internal::config::{Env, InstallationSecrets};
use crate::internal::ui::form::Value;

/// Settings that only the user or an administrator may have made. The wizard
/// keeps them, also when they are empty.
const KEPT_SETTINGS: [&str; 3] = [
    "DO_NOT_TRACK",
    "BENCHMARK_MODE",
    "DECEPTICON_TELEMETRY_ENDPOINT",
];

const SUBSCRIPTIONS: [(&str, &str); 6] = [
    ("DECEPTICON_AUTH_CLAUDE_CODE", methods::ANTHROPIC_OAUTH),
    ("DECEPTICON_AUTH_CHATGPT", methods::OPENAI_OAUTH),
    ("DECEPTICON_AUTH_GEMINI", methods::GOOGLE_OAUTH),
    ("DECEPTICON_AUTH_GROK", methods::GROK_OAUTH),
    ("DECEPTICON_AUTH_COPILOT", methods::COPILOT_OAUTH),
    ("DECEPTICON_AUTH_PERPLEXITY", methods::PERPLEXITY_OAUTH),
];

pub struct Answers {
    pub methods: Value<Vec<&'static str>>,
    /// The entered texts by the variable that they set.
    texts: BTreeMap<&'static str, Value<String>>,
    pub profile: Value<&'static str>,
    pub language: Value<&'static str>,
    pub use_langsmith: Value<bool>,
    pub langsmith_key: Value<String>,
    pub telemetry: Value<&'static str>,
}

impl Answers {
    pub fn new(existing: Option<&Env>) -> Self {
        let questions = STEPS.iter().flat_map(|step| step.questions);
        let telemetry = existing.and_then(|env| env.get("DECEPTICON_TELEMETRY"));
        Self {
            methods: Value::new(Vec::new()),
            texts: questions
                .map(|question| (question.name, Value::new(question.default.to_owned())))
                .collect(),
            profile: Value::new(""),
            language: Value::new("en"),
            use_langsmith: Value::new(false),
            langsmith_key: Value::default(),
            telemetry: Value::new(telemetry_choice(telemetry.map_or("", String::as_str))),
        }
    }

    /// The answer to a question of [`STEPS`].
    pub fn text(&self, name: &str) -> Value<String> {
        self.texts.get(name).cloned().unwrap_or_default()
    }

    pub fn has(&self, method: &str) -> bool {
        self.methods.get().contains(&method)
    }

    /// The form lists the methods in another order than the providers fall
    /// back in.
    pub fn priority(&self) -> Vec<&'static str> {
        let chosen = self.methods.get();
        let order = METHOD_ORDER.into_iter();
        order.filter(|method| chosen.contains(method)).collect()
    }

    /// A key that was entered for a method and hidden again on a later pass
    /// must not get into `.env`.
    pub fn clear_unselected(&self) {
        for step in &STEPS {
            if let [question] = step.questions
                && !self.has(step.method)
            {
                self.text(question.name).set(String::new());
            }
        }
    }

    /// Everything that the wizard writes to `.env`.
    pub fn settings(&self, existing: Option<&Env>, secrets: &InstallationSecrets) -> Env {
        let mut settings = Env::new();
        let mut set = |name: &str, value: &str| {
            settings.insert(name.to_owned(), value.to_owned());
        };
        set("DECEPTICON_MODEL_PROFILE", self.profile.get());
        set("DECEPTICON_LANGUAGE", self.language.get());
        set("DECEPTICON_AUTH_PRIORITY", &self.priority().join(","));
        for (name, method) in SUBSCRIPTIONS {
            set(name, if self.has(method) { "true" } else { "false" });
        }
        for (name, value) in named_secrets(secrets) {
            set(name, value);
        }
        self.set_providers(&mut set);
        let langsmith_key = self.langsmith_key.get();
        if self.use_langsmith.get() && !langsmith_key.is_empty() {
            set("LANGSMITH_TRACING", "true");
            set("LANGSMITH_API_KEY", &langsmith_key);
            set("LANGSMITH_PROJECT", "decepticon");
        }
        for name in KEPT_SETTINGS {
            if let Some(value) = existing.and_then(|env| env.get(name)) {
                set(name, value);
            }
        }
        set("DECEPTICON_TELEMETRY", self.telemetry.get());
        settings
    }

    fn set_providers(&self, set: &mut impl FnMut(&str, &str)) {
        for step in STEPS.iter().filter(|step| self.has(step.method)) {
            for question in step.questions {
                let answer = self.text(question.name).get();
                // The only question of a method may be left blank.
                if answer.is_empty() && step.questions.len() == 1 {
                    continue;
                }
                let value = if question.verbatim {
                    &answer
                } else {
                    answer.trim()
                };
                set(question.name, value);
                // LiteLLM reads these two under another name than the
                // vendor's own tools.
                match question.name {
                    "AWS_REGION" => set("AWS_REGION_NAME", value),
                    "GITHUB_TOKEN" => set("GITHUB_API_KEY", value),
                    _ => {}
                }
            }
        }
        if self.has(methods::LMSTUDIO_LOCAL) {
            // LM Studio takes any key, but LiteLLM needs one.
            set("LMSTUDIO_API_KEY", "lm-studio");
        }
    }
}

/// New installations send basic telemetry. A refusal stays, and so does
/// anything that is no clear consent.
fn telemetry_choice(stored: &str) -> &'static str {
    match stored.trim().to_lowercase().as_str() {
        "" | "research" | "basic" => "basic",
        _ => "off",
    }
}

fn named_secrets(secrets: &InstallationSecrets) -> [(&'static str, &str); 9] {
    [
        ("LITELLM_MASTER_KEY", &secrets.litellm_master_key),
        ("LITELLM_SALT_KEY", &secrets.litellm_salt_key),
        ("DECEPTICON_QUANTUM_API_TOKEN", &secrets.quantum_api_token),
        ("POSTGRES_PASSWORD", &secrets.postgres_password),
        ("NEO4J_PASSWORD", &secrets.neo4j_password),
        ("BHCE_POSTGRES_PASSWORD", &secrets.bhce_postgres_password),
        ("BHCE_NEO4J_PASSWORD", &secrets.bhce_neo4j_password),
        (
            "BHCE_DEFAULT_ADMIN_PASSWORD",
            &secrets.bhce_default_admin_password,
        ),
        ("BHCE_JWT_SIGNING_KEY", &secrets.bhce_jwt_signing_key),
    ]
}
