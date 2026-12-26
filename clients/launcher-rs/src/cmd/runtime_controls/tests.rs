use super::*;
use crate::cobra::{Command, Flag};
use crate::internal::platform::testenv::TestEnv;

struct Fixture {
    env: TestEnv,
    home: tempfile::TempDir,
}

/// No setting is made anywhere.
fn fixture() -> Fixture {
    let home = tempfile::tempdir().unwrap();
    let mut env = TestEnv::lock();
    env.set("DECEPTICON_HOME", home.path());
    for name in [FALLBACK_MODELS, EFFORT, AUTOCOMPACT] {
        env.unset(name);
    }
    Fixture { env, home }
}

impl Fixture {
    fn write(&self, settings: &str) {
        std::fs::write(self.home.path().join(".env"), settings).unwrap();
    }
}

fn select(args: &[&str]) -> std::result::Result<Vec<String>, String> {
    let root = ["fallback-model", "effort", "autocompact"]
        .into_iter()
        .fold(Command::new("decepticon"), |command, name| {
            command.flag(Flag::string(name, "", ""))
        });
    let selected = runtime_controls_environment(&Invocation::of(&root, args));
    let selected = selected.map_err(|err| err.to_string())?;
    Ok(selected
        .iter()
        .map(|(name, value)| format!("{name}={value}"))
        .collect())
}

#[test]
fn flags_win_over_the_environment_and_that_over_the_file() {
    let mut fixture = fixture();
    fixture.write("DECEPTICON_LLM__EFFORT=low\nDECEPTICON_LLM__AUTOCOMPACT=2048\n");
    let file = [
        "DECEPTICON_LLM__AUTOCOMPACT=2048",
        "DECEPTICON_LLM__EFFORT=low",
    ];
    assert_eq!(select(&[]).unwrap(), file);

    fixture.env.set(EFFORT, " medium ");
    // An empty variable also hides the file.
    fixture.env.set(AUTOCOMPACT, "");
    assert_eq!(select(&[]).unwrap(), ["DECEPTICON_LLM__EFFORT=medium"]);

    let flags = [
        "--effort=high",
        "--fallback-model=openai/one, openai/two",
        "--autocompact=04096",
    ];
    let want = [
        "DECEPTICON_LLM__AUTOCOMPACT=4096",
        "DECEPTICON_LLM__EFFORT=high",
        r#"DECEPTICON_LLM__FALLBACK_MODELS=["openai/one","openai/two"]"#,
    ];
    assert_eq!(select(&flags).unwrap(), want);
}

#[test]
fn nothing_is_set_by_default_and_fallbacks_can_be_reset() {
    let _fixture = fixture();
    assert_eq!(select(&[]).unwrap(), [""; 0]);
    let cases = [
        ("none", "[]"),
        ("[]", "[]"),
        ("auto", "null"),
        ("null", "null"),
        (r#"[ "a", "b" ]"#, r#"["a","b"]"#),
        ("a,b,c,d,e,f,g,h", r#"["a","b","c","d","e","f","g","h"]"#),
    ];
    for (value, want) in cases {
        let got = select(&["--fallback-model", value]).unwrap();
        assert_eq!(got, [format!("{FALLBACK_MODELS}={want}")]);
    }
}

#[test]
fn wrong_values_are_rejected() {
    let _fixture = fixture();
    let effort = "effort must be auto, low, medium, high or max";
    let tokens = "autocompact must be auto or 1024–10000000 tokens";
    let models = "fallback models must be unique valid model IDs";
    let cases = [
        ("--effort=extreme", effort),
        ("--effort=", "--effort must not be empty"),
        ("--autocompact= ", "--autocompact must not be empty"),
        ("--autocompact=1023", tokens),
        ("--autocompact=10000001", tokens),
        ("--autocompact=1.5", tokens),
        ("--autocompact=+2048", tokens),
        ("--autocompact=99999999999999999999", tokens),
        ("--fallback-model=bad model", models),
        ("--fallback-model=a,a", models),
        ("--fallback-model=a,", models),
        ("--fallback-model=[null]", models),
        (
            "--fallback-model=a,b,c,d,e,f,g,h,i",
            "fallback models allow at most 8 IDs",
        ),
        (
            "--fallback-model=[1]",
            "fallback models must be a model list, auto or none",
        ),
    ];
    for (flag, want) in cases {
        assert_eq!(select(&[flag]).unwrap_err(), want, "{flag}");
    }
}

#[cfg(unix)]
#[test]
fn an_unreadable_file_is_an_error() {
    let fixture = fixture();
    std::fs::create_dir(fixture.home.path().join(".env")).unwrap();
    let err = select(&[]).unwrap_err();
    assert!(err.starts_with("load runtime controls: "), "{err}");
}
