//! Upgrade steps that `decepticon start` applies, in order, to installations
//! that never see the onboarding wizard again.
//!
//! A step that is not interactive runs on every start and has no effect when
//! there is nothing to do. An interactive step asks once and is recorded. It
//! waits for a start in a terminal, so that CI is never blocked.

mod env_file;
mod python_checkpoint;
mod telemetry;
#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::io::IsTerminal;
use std::path::{Path, PathBuf};

pub use telemetry::{TELEMETRY_CONSENT_BLURB, TELEMETRY_CONSENT_TITLE, TELEMETRY_POLICY_ID};

use super::config::{self, Env};
use super::platform::go::{self, Error, Result, quote};
use super::platform::gojson::{self, Node, RawMessage};
use super::ui::{self, Question};

const ACK_FILE_NAME: &str = ".migrations.json";

/// Asks, and gives nothing when the question was aborted.
type Confirm<'a> = &'a mut dyn FnMut(&Question<'_>) -> Option<bool>;

/// What every step can read and change.
struct Ctx<'a> {
    env_path: PathBuf,
    env: &'a mut Env,
    home: PathBuf,
    is_tty: bool,
    acks: Acks,
    confirm: Confirm<'a>,
}

/// The interactive steps that the user already went through.
struct Acks {
    path: PathBuf,
    entries: BTreeMap<String, String>,
}

impl Acks {
    /// A file that cannot be read counts as empty, so its steps ask again.
    fn load(home: &Path) -> Self {
        let path = go::join(&[home, Path::new(ACK_FILE_NAME)]);
        let entries = go::read_file(&path)
            .and_then(|data| gojson::unmarshal::<BTreeMap<String, RawMessage>>(&data))
            .unwrap_or_default();
        let text = |value: RawMessage| match value.0 {
            Some(Node::String(text)) => text,
            _ => String::new(),
        };
        let entries = entries.into_iter().map(|(id, value)| (id, text(value)));
        Self {
            path,
            entries: entries.collect(),
        }
    }

    fn add(&mut self, id: &str) -> Result<()> {
        self.entries.insert(id.to_string(), "acked".to_string());
        if let Some(home) = self.path.parent() {
            go::mkdir_all(home, 0o755)?;
        }
        let data =
            serde_json::to_vec_pretty(&self.entries).map_err(|err| Error::new(err.to_string()))?;
        go::write_file(&self.path, &data, 0o600)
    }
}

impl Ctx<'_> {
    fn acked(&self, id: &str) -> bool {
        self.acks.entries.contains_key(id)
    }

    fn ack(&mut self, id: &str) -> Result<()> {
        self.acks.add(id)
    }
}

/// Returns a note for the user, or an empty text if nothing happened.
type Apply = Box<dyn Fn(&mut Ctx) -> Result<String>>;

struct Step {
    id: &'static str,
    interactive: bool,
    apply: Apply,
}

fn step(id: &'static str, apply: fn(&mut Ctx) -> Result<String>) -> Step {
    Step {
        id,
        interactive: false,
        apply: Box::new(apply),
    }
}

/// The steps in their order. A later release adds its own at the end.
fn registry() -> Vec<Step> {
    vec![
        step("env-backfill", env_file::apply_env_backfill),
        step(
            "neutralize-stock-local-placeholders",
            env_file::apply_neutralize_stock_local_placeholders,
        ),
        step(
            python_checkpoint::MIGRATED_ID,
            python_checkpoint::apply_consent,
        ),
        step(
            "telemetry-consent-hold",
            telemetry::hold_telemetry_until_reconsent,
        ),
        Step {
            interactive: true,
            ..step(TELEMETRY_POLICY_ID, telemetry::apply_telemetry_reconsent)
        },
    ]
}

/// Applies every step. `env` holds the settings of `.env`, and afterwards also
/// what the steps changed.
pub fn run_all(env: &mut Env) {
    let is_tty = std::io::stdin().is_terminal();
    run_all_with(env, is_tty, &mut |question| question.answer());
}

fn run_all_with(env: &mut Env, is_tty: bool, confirm: Confirm<'_>) {
    let home = config::decepticon_home();
    let mut ctx = Ctx {
        env_path: config::env_path(),
        env,
        acks: Acks::load(&home),
        home,
        is_tty,
        confirm,
    };
    run(&mut ctx, &registry());
}

/// A failed step only warns, because the start has to go on.
fn run(ctx: &mut Ctx, steps: &[Step]) {
    for step in steps {
        if step.interactive && (ctx.acked(step.id) || !ctx.is_tty) {
            continue;
        }
        match (step.apply)(ctx) {
            Err(err) => {
                ui::warning(&format!("migration {}: {err}", quote(step.id)));
                continue;
            }
            Ok(note) if !note.is_empty() => ui::info(&note),
            Ok(_) => {}
        }
        if step.interactive
            && let Err(err) = ctx.ack(step.id)
        {
            let id = quote(step.id);
            ui::warning(&format!("could not record migration {id}: {err}"));
        }
    }
}

/// Records an interactive step that the onboarding wizard already covered.
pub fn mark_acked(home: &Path, id: &str) -> Result<()> {
    Acks::load(home).add(id)
}
