use super::answers::Answers;
use super::form::telemetry;
use super::methods::{CHOICES, METHOD_ORDER};
use super::steps::STEPS;
use super::*;
use crate::internal::platform::testenv::TestEnv;
use crate::internal::ui::form::{self, Field as _, Value};
use crate::internal::ui::tea::{Cmd, Key, Msg};

const REAL_KEY: &str = "sk-ant-api03-AbCdEfGhIjKlMnOpQrStUvWxYz0123456789";

fn env(pairs: &[(&str, &str)]) -> Env {
    let pairs = pairs.iter();
    pairs
        .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
        .collect()
}

fn check(name: &str, answer: &str) -> std::result::Result<(), String> {
    let mut questions = STEPS.iter().flat_map(|step| step.questions);
    let question = questions.find(|question| question.name == name).unwrap();
    question.check(answer)
}

/// What a new `.env` with these settings holds.
fn written(settings: &Env) -> Env {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(".env");
    config::write_env_from_embed(&path, settings).unwrap();
    config::load_env(&path).unwrap()
}

#[test]
fn an_answer_from_a_template_is_rejected_and_not_repeated() {
    let error = check("ANTHROPIC_API_KEY", "your-anthropic-key-here").unwrap_err();
    assert!(!error.contains("your-anthropic-key-here"), "{error}");
    assert!(check("ANTHROPIC_API_KEY", "").is_err());
    assert_eq!(check("ANTHROPIC_API_KEY", REAL_KEY), Ok(()));

    let token = "PERPLEXITY_SESSION_TOKEN";
    assert_eq!(check(token, " "), Ok(()));
    assert!(check(token, "your-perplexity-token-here").is_err());
    assert_eq!(check(token, "real-session-token-value"), Ok(()));

    let token = "ANTHROPIC_OAUTH_TOKEN";
    assert_eq!(check(token, ""), Ok(()));
    assert!(check(token, REAL_KEY).is_err());
    assert_eq!(check(token, " sk-ant-oat01-abc"), Ok(()));
}

#[test]
fn every_method_is_offered_once_and_has_a_place_in_the_order() {
    let mut offered = CHOICES.map(|(method, _)| method);
    let mut ordered = METHOD_ORDER;
    offered.sort_unstable();
    ordered.sort_unstable();
    assert_eq!(offered, ordered);
    assert!(ordered.windows(2).all(|pair| pair[0] != pair[1]));
    assert!(STEPS.iter().all(|step| ordered.contains(&step.method)));
}

#[test]
fn both_opencode_plans_are_listed_and_the_credits_come_first() {
    let at = |wanted| METHOD_ORDER.iter().position(|method| *method == wanted);
    assert!(at("opencode_api").unwrap() < at("opencode_go_api").unwrap());
}

/// The settings for answers to the two plans of OpenCode.
fn opencode(zen: &str, go: &str) -> Vec<(String, String)> {
    let answers = Answers::new(None);
    let entered = [
        ("opencode_api", "OPENCODE_API_KEY", zen),
        ("opencode_go_api", "OPENCODE_GO_API_KEY", go),
    ];
    let selected = entered.iter().filter(|(_, _, key)| !key.is_empty());
    let selected: Vec<_> = selected.map(|(method, _, _)| *method).collect();
    answers.methods.set(selected);
    for (_, name, key) in entered {
        answers.text(name).set(key.to_owned());
    }
    let secrets = config::new_installation_secrets().unwrap();
    let settings = answers.settings(None, &secrets).into_iter();
    settings
        .filter(|(name, _)| name.starts_with("OPENCODE"))
        .collect()
}

#[test]
fn the_plans_of_opencode_keep_their_keys_apart() {
    let zen = ("OPENCODE_API_KEY".to_owned(), "oc_sk_zen".to_owned());
    let go = ("OPENCODE_GO_API_KEY".to_owned(), "oc_sk_go".to_owned());
    assert_eq!(opencode("oc_sk_zen", ""), std::slice::from_ref(&zen));
    assert_eq!(opencode("", "  oc_sk_go\n"), std::slice::from_ref(&go));
    assert_eq!(opencode("oc_sk_zen", "oc_sk_go"), [zen, go]);
    assert_eq!(opencode("", ""), []);
}

#[test]
fn a_method_that_is_not_selected_any_more_loses_its_key() {
    let answers = Answers::new(None);
    answers.methods.set(vec!["openai_api"]);
    answers.text("ANTHROPIC_API_KEY").set("key-a".to_owned());
    answers.text("OPENAI_API_KEY").set("key-b".to_owned());
    answers.text("AZURE_API_KEY").set("key-c".to_owned());
    answers.clear_unselected();
    assert_eq!(answers.text("ANTHROPIC_API_KEY").get(), "");
    assert_eq!(answers.text("OPENAI_API_KEY").get(), "key-b");
    // Stays for another pass, and is written only for a selected method.
    assert_eq!(answers.text("AZURE_API_KEY").get(), "key-c");
    let secrets = config::new_installation_secrets().unwrap();
    let settings = answers.settings(None, &secrets);
    assert!(!settings.contains_key("AZURE_API_KEY"));
    assert!(!settings.contains_key("ANTHROPIC_API_KEY"));
    assert_eq!(settings["OPENAI_API_KEY"], "key-b");
}

const SECRETS: [&str; 9] = [
    "LITELLM_MASTER_KEY",
    "LITELLM_SALT_KEY",
    "DECEPTICON_QUANTUM_API_TOKEN",
    "POSTGRES_PASSWORD",
    "NEO4J_PASSWORD",
    "BHCE_POSTGRES_PASSWORD",
    "BHCE_NEO4J_PASSWORD",
    "BHCE_DEFAULT_ADMIN_PASSWORD",
    "BHCE_JWT_SIGNING_KEY",
];

/// The secrets of a new setup by the variable that holds them.
fn secrets(existing: &Env) -> Env {
    let secrets = installation_secrets(Some(existing)).unwrap();
    let mut settings = Answers::new(None).settings(None, &secrets);
    settings.retain(|name, _| SECRETS.contains(&name.as_str()));
    settings
}

/// An engine that does not say whether a volume exists.
#[cfg(unix)]
fn engine_with_volumes() -> (TestEnv, tempfile::TempDir) {
    let mut process = TestEnv::lock();
    let dir = tempfile::tempdir().unwrap();
    crate::cmd::testing::fake_docker(&mut process, dir.path(), "#!/bin/sh\nexit 0\n");
    process.set("DECEPTICON_HOME", dir.path());
    (process, dir)
}

#[cfg(unix)]
#[test]
fn a_reset_keeps_credentials_and_fills_in_the_missing_ones() {
    let _engine = engine_with_volumes();
    let existing: Env = SECRETS
        .iter()
        .map(|name| ((*name).to_owned(), format!("existing-{name}")))
        .collect();
    assert_eq!(secrets(&existing), existing);

    let partial = env(&[("POSTGRES_PASSWORD", "existing-postgres")]);
    let filled = secrets(&partial);
    assert_eq!(filled["POSTGRES_PASSWORD"], "existing-postgres");
    assert_eq!(filled.len(), SECRETS.len());
    assert!(filled.values().all(|value| !value.is_empty()));
}

#[cfg(unix)]
#[test]
fn a_reset_keeps_what_an_existing_database_uses() {
    let _engine = engine_with_volumes();
    let kept = secrets(&env(&[("LITELLM_SALT_KEY", "existing-salt")]));
    assert_eq!(kept["BHCE_NEO4J_PASSWORD"], "decepticon-bhce-graph");
    assert_eq!(
        kept["BHCE_DEFAULT_ADMIN_PASSWORD"],
        "DecepticonBhceLocal2026!"
    );
}

#[cfg(unix)]
#[test]
fn nothing_is_written_before_the_wizard_ends() {
    let (_process, home) = engine_with_volumes();
    let original = format!("MINIMAX_API_KEY={}\n", "m".repeat(32));
    let path = home.path().join(".env");
    std::fs::write(&path, &original).unwrap();
    let mut root = crate::cmd::root::command();
    root = root.run(|_| Ok(()));
    let call = Invocation::of(&root, &["onboard"]);
    crate::cmd::legacy_credentials::ensure_bhce_for_command(&call);
    assert_eq!(std::fs::read_to_string(path).unwrap(), original);
}

/// Runs what the form asks for, except what only a terminal can answer.
fn perform(wizard: &mut form::Form, command: Cmd) {
    match command {
        Cmd::Send(msg) => {
            let next = wizard.update(&msg);
            perform(wizard, next);
        }
        Cmd::Batch(commands) => commands.into_iter().for_each(|next| perform(wizard, next)),
        _ => {}
    }
}

#[test]
fn only_the_selected_methods_are_asked_for_and_no_key_is_shown() {
    let answers = Answers::new(None);
    answers.methods.set(vec!["anthropic_api"]);
    answers.text("ANTHROPIC_API_KEY").set(REAL_KEY.to_owned());
    let ollama = crate::cmd::ollama_models::OllamaProbe::default();
    let mut wizard = super::form::build(&SystemInfo::default(), &answers, &ollama);
    let start = wizard.init();
    perform(&mut wizard, start);
    let size = Msg::WindowSize {
        width: 100,
        height: 60,
    };
    wizard.update(&size);
    let mut pages = Vec::new();
    // An empty view ends the wizard.
    while pages.last().is_none_or(|page: &String| !page.is_empty()) {
        assert!(pages.len() < 20, "the wizard does not end");
        pages.push(wizard.view());
        let enter = wizard.update(&Msg::Key(Key::named("enter")));
        perform(&mut wizard, enter);
    }
    let asked = pages.iter().filter(|page| page.contains("2 / 5"));
    assert_eq!(asked.count(), 1, "{pages:#?}");
    let hidden = "*".repeat(REAL_KEY.len());
    assert!(pages.iter().any(|page| page.contains(&hidden)));
    assert!(pages.iter().all(|page| !page.contains(&REAL_KEY[13..])));
    assert_eq!(answers.text("ANTHROPIC_API_KEY").get(), REAL_KEY);
}

fn stored(telemetry: &str) -> Value<&'static str> {
    Answers::new(Some(&env(&[("DECEPTICON_TELEMETRY", telemetry)]))).telemetry
}

#[test]
fn telemetry_starts_with_the_consent_so_far() {
    for (before, input, after) in [
        ("", "\n", "basic"),
        ("off", "\n", "off"),
        ("basic", "\n", "basic"),
        ("research", "\n", "basic"),
        (" RESEARCH ", "\n", "basic"),
        ("unknown", "\n", "off"),
        ("", "1\n", "off"),
        ("off", "2\n", "basic"),
        ("research", "1\n", "off"),
    ] {
        let choice = stored(before);
        let mut input = input.as_bytes();
        let mut answers = form::Answers::reader(&mut input);
        telemetry(&choice)
            .run_accessible(&mut Vec::new(), &mut answers)
            .unwrap();
        let settings = written(&env(&[("DECEPTICON_TELEMETRY", choice.get())]));
        assert_eq!(settings["DECEPTICON_TELEMETRY"], after, "{before:?}");
    }
    assert_eq!(Answers::new(None).telemetry.get(), "basic");
    assert_eq!(written(&Env::new())["DECEPTICON_TELEMETRY"], "basic");
}

#[test]
fn enter_keeps_the_telemetry_choice() {
    for before in ["", "off", "basic", "research"] {
        let choice = stored(before);
        let expected = choice.get();
        let mut field = telemetry(&choice);
        field.init();
        field.focus();
        field.update(&Msg::Key(Key::named("enter")));
        assert_eq!(choice.get(), expected, "{before:?}");
    }
}

#[test]
fn switches_against_telemetry_stay() {
    for endpoint in ["", "https://telemetry.invalid/synthetic"] {
        let existing = env(&[
            ("DO_NOT_TRACK", "1"),
            ("BENCHMARK_MODE", "true"),
            ("DECEPTICON_TELEMETRY_ENDPOINT", endpoint),
            ("DECEPTICON_TELEMETRY", "off"),
        ]);
        let answers = Answers::new(Some(&existing));
        answers.telemetry.set("basic");
        let secrets = config::new_installation_secrets().unwrap();
        let mut settings = written(&answers.settings(Some(&existing), &secrets));
        settings.retain(|name, _| existing.contains_key(name));
        let mut expected = existing;
        expected.insert("DECEPTICON_TELEMETRY".to_owned(), "basic".to_owned());
        assert_eq!(settings, expected);
    }
}

#[test]
fn an_upgrade_keeps_the_telemetry_choice() {
    for mode in ["off", "basic", "research"] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".env");
        std::fs::write(&path, format!("DECEPTICON_TELEMETRY={mode}\n")).unwrap();
        config::backfill_env_from_embed(&path).unwrap();
        let settings = config::load_env(&path).unwrap();
        assert_eq!(settings["DECEPTICON_TELEMETRY"], mode);
    }
}
