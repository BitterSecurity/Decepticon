use std::cell::Cell;
use std::rc::Rc;

use serde::Deserialize;

use super::env_file::apply_neutralize_stock_local_placeholders;
use super::telemetry::{HOLD_ID, PREVIOUS_POLICY_ID, hold_telemetry_until_reconsent};
use super::*;
use crate::internal::platform::testenv::TestEnv;

const MODE: &str = "DECEPTICON_TELEMETRY";

/// An installation in a temporary directory.
pub(super) struct Home {
    dir: tempfile::TempDir,
    env: TestEnv,
}

impl Home {
    pub(super) fn new(settings: &str, acks: &[&str]) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let mut env = TestEnv::lock();
        env.set("DECEPTICON_HOME", dir.path())
            .set("DO_NOT_TRACK", "")
            // Without this, a start looks into the machine's own volumes.
            .set(
                "DECEPTICON_PYTHON_CHECKPOINT_SOURCE",
                dir.path().join("none"),
            );
        std::fs::write(dir.path().join(".env"), settings).unwrap();
        for id in acks {
            mark_acked(dir.path(), id).unwrap();
        }
        Self { dir, env }
    }

    /// An installation from before the policy change.
    fn upgraded(mode: &str) -> Self {
        let settings = format!(
            "{MODE}={mode}\nDECEPTICON_TELEMETRY_ENDPOINT=https://example.invalid/v1/telemetry\n"
        );
        Self::new(&settings, &[PREVIOUS_POLICY_ID])
    }

    fn env_path(&self) -> PathBuf {
        self.dir.path().join(".env")
    }

    fn env(&self) -> Env {
        config::load_env(self.env_path()).unwrap()
    }

    fn mode(&self) -> String {
        self.env()[MODE].clone()
    }

    fn set_mode(&self, mode: &str) {
        config::set_env_key(self.env_path(), MODE, mode).unwrap();
    }

    pub(super) fn path(&self) -> &Path {
        self.dir.path()
    }

    pub(super) fn vars(&mut self) -> &mut TestEnv {
        &mut self.env
    }

    pub(super) fn acked(&self, id: &str) -> bool {
        Acks::load(self.dir.path())
            .unwrap()
            .entries
            .contains_key(id)
    }

    /// Runs one start and tells whether it asked.
    pub(super) fn start(&self, is_tty: bool, answer: bool) -> bool {
        let mut asked = false;
        let mut confirm = |_: &Question<'_>| {
            asked = true;
            Ok(answer)
        };
        let mut env = self.env();
        let mut ctx = Ctx::new(&mut env, is_tty, &mut confirm).unwrap();
        run(&mut ctx, &registry());
        asked
    }

    /// Runs `work` with the current settings, which it returns.
    fn with_ctx(&self, is_tty: bool, answer: bool, work: impl FnOnce(&mut Ctx)) -> Env {
        self.with_confirm(is_tty, &mut |_| Ok(answer), work)
    }

    pub(super) fn with_confirm(
        &self,
        is_tty: bool,
        confirm: Confirm<'_>,
        work: impl FnOnce(&mut Ctx),
    ) -> Env {
        let mut env = self.env();
        let mut ctx = Ctx::new(&mut env, is_tty, confirm).unwrap();
        work(&mut ctx);
        env
    }
}

fn counting(id: &'static str, interactive: bool) -> (Step, Rc<Cell<u32>>) {
    let runs = Rc::new(Cell::new(0));
    let seen = Rc::clone(&runs);
    let apply = move |_: &mut Ctx| {
        seen.set(seen.get() + 1);
        Ok("ok".to_string())
    };
    let step = Step {
        id,
        interactive,
        apply: Box::new(apply),
    };
    (step, runs)
}

#[test]
fn a_silent_step_runs_on_every_start() {
    let home = Home::new("FOO=bar\n", &[]);
    let (step, runs) = counting("silent", false);
    home.with_ctx(false, false, |ctx| {
        run(ctx, std::slice::from_ref(&step));
        run(ctx, std::slice::from_ref(&step));
        assert!(!ctx.acked("silent"));
    });
    assert_eq!(runs.get(), 2);
}

#[test]
fn an_interactive_step_waits_for_a_terminal_and_runs_once() {
    let home = Home::new("FOO=bar\n", &[]);
    let (step, runs) = counting("consent", true);
    home.with_ctx(false, false, |ctx| run(ctx, std::slice::from_ref(&step)));
    assert_eq!(runs.get(), 0);
    assert!(!home.acked("consent"));
    for _ in 0..2 {
        home.with_ctx(true, false, |ctx| run(ctx, std::slice::from_ref(&step)));
        assert_eq!(runs.get(), 1);
        assert!(home.acked("consent"));
    }
}

#[test]
fn a_failed_step_is_not_recorded_and_does_not_stop_the_next() {
    let home = Home::new("FOO=bar\n", &[]);
    let failing = Step {
        id: "failing",
        interactive: true,
        apply: Box::new(|_| Err(Error::new("no"))),
    };
    let (next, runs) = counting("next", false);
    home.with_ctx(true, false, |ctx| run(ctx, &[failing, next]));
    assert!(!home.acked("failing"));
    assert_eq!(runs.get(), 1);
}

#[test]
fn an_answer_sets_the_file_and_the_loaded_settings() {
    for (answer, want) in [(true, "basic"), (false, "off")] {
        let home = Home::new("DECEPTICON_TELEMETRY=off\n", &[]);
        let env = home.with_ctx(true, answer, |ctx| {
            telemetry::apply_telemetry_reconsent(ctx).unwrap();
        });
        assert_eq!(home.mode(), want);
        assert_eq!(env[MODE], want);
    }
}

#[test]
fn an_opt_out_marker_prevents_the_question() {
    let home = Home::new("DECEPTICON_TELEMETRY=off\n", &[]);
    let marker = home.dir.path().join("telemetry");
    std::fs::create_dir(&marker).unwrap();
    std::fs::write(marker.join("opt_out"), "opted out\n").unwrap();
    assert!(!home.start(true, true));
    assert_eq!(home.mode(), "off");
}

#[test]
fn do_not_track_prevents_the_question() {
    let home = Home::new("DECEPTICON_TELEMETRY=off\nDO_NOT_TRACK=1\n", &[]);
    assert!(!home.start(true, true));
    assert_eq!(home.mode(), "off");
    drop(home);
    let mut home = Home::new("DECEPTICON_TELEMETRY=off\n", &[]);
    home.env.set("DO_NOT_TRACK", "on");
    assert!(!home.start(true, true));
}

#[test]
fn the_question_and_the_document_describe_the_basic_tier() {
    let spaced = |text: &str| text.split_whitespace().collect::<Vec<_>>().join(" ");
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../TELEMETRY.md");
    let document = spaced(&std::fs::read_to_string(path).unwrap());
    let shown = spaced(&format!(
        "{TELEMETRY_CONSENT_TITLE}\n{TELEMETRY_CONSENT_BLURB}"
    ));
    for want in [
        "Basic telemetry includes the objectives and messages you write.",
        "Masking is best-effort: recognized identifiers become placeholders, a step that still looks like an identifier is dropped, and other names or details in free text can remain.",
    ] {
        assert!(shown.contains(want), "{want}");
        assert!(document.contains(want), "{want}");
    }
    assert!(!shown.to_lowercase().contains("raw prompts"));
    for want in [
        "A start without a terminal sets `off` until you can answer.",
        "Setting `DECEPTICON_TELEMETRY=basic` again before that answer does not count as consent.",
    ] {
        assert!(document.contains(want), "{want}");
    }
    assert!(!document.contains("sets `off` once"));
}

#[test]
fn an_existing_user_gets_new_settings_and_one_question() {
    let home = Home::new("DECEPTICON_TELEMETRY=off\nANTHROPIC_API_KEY=sk-real\n", &[]);
    assert!(home.start(true, true));
    let env = home.env();
    assert!(!env["DECEPTICON_TELEMETRY_ENDPOINT"].is_empty());
    assert_eq!(env[MODE], "basic");
    assert_eq!(env["ANTHROPIC_API_KEY"], "sk-real");
    assert!(!home.start(true, true));
}

#[test]
fn a_hold_turns_basic_off_every_time() {
    let home = Home::new("DECEPTICON_TELEMETRY=basic\n", &[]);
    for _ in 0..2 {
        home.set_mode("basic");
        home.with_ctx(false, false, |ctx| {
            hold_telemetry_until_reconsent(ctx).unwrap();
        });
        assert_eq!(home.mode(), "off");
    }
}

#[test]
fn an_earlier_basic_choice_is_asked_again() {
    let home = Home::upgraded("basic");
    assert!(home.start(true, false));
    assert_eq!(home.mode(), "off");
    assert!(home.acked(TELEMETRY_POLICY_ID));
}

#[test]
fn a_hold_is_no_answer() {
    let home = Home::upgraded("basic");
    assert!(!home.start(false, false));
    assert_eq!(home.mode(), "off");
    assert!(home.acked(HOLD_ID));
    assert!(!home.acked(TELEMETRY_POLICY_ID));
    home.set_mode("basic");
    assert!(!home.start(false, false));
    assert_eq!(home.mode(), "off");
    assert!(!home.acked(TELEMETRY_POLICY_ID));

    assert!(home.start(true, true));
    assert_eq!(home.mode(), "basic");
    assert!(home.acked(TELEMETRY_POLICY_ID));
}

#[test]
fn a_later_terminal_can_keep_it_off() {
    let home = Home::upgraded("basic");
    assert!(!home.start(false, false));
    assert!(home.start(true, false));
    assert_eq!(home.mode(), "off");
    assert!(home.acked(TELEMETRY_POLICY_ID));
}

#[test]
fn a_fresh_install_stays_basic() {
    let home = Home::new("DECEPTICON_TELEMETRY=basic\n", &[TELEMETRY_POLICY_ID]);
    assert!(!home.start(true, false));
    assert!(!home.start(false, false));
    assert_eq!(home.mode(), "basic");
}

#[test]
fn earlier_research_and_off_are_not_asked_again() {
    for mode in ["research", "off"] {
        let home = Home::upgraded(mode);
        assert!(!home.start(true, false), "{mode}");
        assert_eq!(home.mode(), mode);
    }
}

#[test]
fn an_answered_policy_allows_a_later_edit() {
    let home = Home::upgraded("basic");
    assert!(home.start(true, true));
    home.set_mode("basic");
    assert!(!home.start(false, false));
    assert_eq!(home.mode(), "basic");
}

#[test]
fn stock_placeholders_become_comments_once() {
    let content = "ANTHROPIC_API_KEY=sk-ant-real-user-key\n\
        LMSTUDIO_API_BASE=http://host.docker.internal:1234/v1\n\
        LMSTUDIO_MODEL=your-lmstudio-model-here\n\
        CUSTOM_OPENAI_API_BASE=https://llm.internal.corp/v1\n\
        CUSTOM_OPENAI_MODEL=your-custom-openai-model-here\n";
    let home = Home::new(content, &[]);
    let env = home.with_ctx(false, false, |ctx| {
        let note = apply_neutralize_stock_local_placeholders(ctx).unwrap();
        assert!(
            note.starts_with("Neutralized 3 stock placeholder line(s) in .env ("),
            "{note}"
        );
    });
    assert!(!env.contains_key("LMSTUDIO_MODEL"));
    let text = std::fs::read_to_string(home.env_path()).unwrap();
    for want in [
        "ANTHROPIC_API_KEY=sk-ant-real-user-key\n",
        "\nCUSTOM_OPENAI_API_BASE=https://llm.internal.corp/v1\n",
        "\n# LMSTUDIO_MODEL=your-lmstudio-model-here  # neutralized",
        "\n# CUSTOM_OPENAI_MODEL=your-custom-openai-model-here  # neutralized",
    ] {
        assert!(text.contains(want), "{want} in {text}");
    }
    let backup = home.dir.path().join(".env.pre-placeholder-migration.bak");
    assert_eq!(std::fs::read_to_string(backup).unwrap(), content);
    home.with_ctx(false, false, |ctx| {
        assert_eq!(apply_neutralize_stock_local_placeholders(ctx).unwrap(), "");
    });
}

#[test]
fn a_real_model_keeps_its_group() {
    let content =
        "LMSTUDIO_API_BASE=http://host.docker.internal:1234/v1\nLMSTUDIO_MODEL=qwen-coder\n";
    let home = Home::new(content, &[]);
    home.with_ctx(false, false, |ctx| {
        assert_eq!(apply_neutralize_stock_local_placeholders(ctx).unwrap(), "");
    });
    assert_eq!(std::fs::read_to_string(home.env_path()).unwrap(), content);
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Scenario {
    name: String,
    env: String,
    acks: String,
    starts: Vec<Start>,
    prompts: Vec<String>,
    loaded: Env,
    files: BTreeMap<String, String>,
}

#[derive(Deserialize)]
struct Start {
    #[serde(rename = "TTY")]
    tty: bool,
    #[serde(rename = "Answer")]
    answer: bool,
}

#[test]
fn starts_leave_the_same_files_as_go() {
    let golden = include_str!("../../../tests/golden/migrate/starts.json");
    for case in serde_json::from_str::<Vec<Scenario>>(golden).unwrap() {
        let home = Home::new(&case.env, &[]);
        if !case.acks.is_empty() {
            std::fs::write(home.dir.path().join(ACK_FILE_NAME), &case.acks).unwrap();
        }
        let mut prompts = Vec::new();
        let mut env = Env::new();
        for start in &case.starts {
            env = home.env();
            let mut confirm = |q: &Question<'_>| {
                prompts.push([q.title, q.description, q.affirmative, q.negative].join("\0"));
                Ok(start.answer)
            };
            let mut ctx = Ctx::new(&mut env, start.tty, &mut confirm).unwrap();
            ctx.acks.lock().unwrap();
            run(&mut ctx, &registry());
        }
        assert_eq!(prompts, case.prompts, "{}", case.name);
        assert_eq!(env, case.loaded, "{}", case.name);
        let mut files = BTreeMap::new();
        for entry in std::fs::read_dir(home.dir.path()).unwrap() {
            let entry = entry.unwrap();
            let text = std::fs::read_to_string(entry.path()).unwrap();
            files.insert(entry.file_name().into_string().unwrap(), text);
        }
        assert_eq!(files, case.files, "{}", case.name);
    }
}

#[test]
fn an_answer_that_cannot_be_written_does_not_count() {
    let folder = tempfile::tempdir().unwrap();
    let blocked = folder.path().join("blocked");
    let mut acks = Acks::load(&blocked).unwrap();
    std::fs::write(&blocked, "not a directory").unwrap();
    assert!(acks.add("id").is_err());
    assert!(acks.entries.is_empty());
}

const HELD: &str = "another checkpoint migration is in progress or its lock is unavailable: ";

#[test]
fn a_held_lock_blocks_every_decision_and_its_file_stays() {
    let home = Home::new("DECEPTICON_TELEMETRY=off\n", &[]);
    let lock = DecisionLock::acquire(home.path()).unwrap();
    let env = &mut home.env();
    let blocked = [
        prepare_start(env).map(drop),
        migrate_checkpoints(env).map(drop),
        mark_acked(home.path(), "a"),
    ];
    for result in blocked {
        assert!(result.unwrap_err().to_string().starts_with(HELD));
    }
    assert!(!home.acked("a"));
    let file = home.path().join(".python-checkpoint-migration.lock");
    assert!(file.exists());
    drop(lock);
    mark_acked(home.path(), "a").unwrap();
    assert!(file.exists());

    std::fs::remove_file(&file).unwrap();
    std::fs::create_dir(&file).unwrap();
    let failure = "checkpoint migration lock is not a regular file";
    let result = mark_acked(home.path(), "b");
    assert_eq!(result.unwrap_err().to_string(), failure);
}

#[test]
fn an_answer_keeps_those_of_other_launchers() {
    let home = Home::new("", &["first"]);
    let mut acks = Acks::load(home.path()).unwrap();
    mark_acked(home.path(), "second").unwrap();
    acks.replace(&["third"], |id| id == "first").unwrap();
    assert_eq!(
        ["first", "second", "third"].map(|id| home.acked(id)),
        [false, true, true]
    );
    // The lock was only taken for the change.
    DecisionLock::acquire(home.path()).unwrap();
}

#[test]
fn an_answer_that_may_not_survive_a_crash_is_reported_but_visible() {
    let home = Home::new("", &["first"]);
    let mut acks = Acks::load(home.path()).unwrap();
    let entries = BTreeMap::from([("second".to_string(), ACKED.to_string())]);
    let result = acks.write(entries, |_| Err(Error::new("no")));
    let failure =
        "migration acknowledgment replacement is visible but its durability is unknown: no";
    assert_eq!(result.unwrap_err().to_string(), failure);
    assert_eq!(acks.entries.keys().collect::<Vec<_>>(), ["second"]);
    assert_eq!([home.acked("first"), home.acked("second")], [false, true]);
}
