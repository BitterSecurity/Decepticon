//! Upgrade steps that `decepticon start` applies, in order, to installations
//! that never see the onboarding wizard again.
//!
//! A step that is not interactive runs on every start and has no effect when
//! there is nothing to do. An interactive step asks once and is recorded. It
//! waits for a start in a terminal, so that CI is never blocked.

mod env_file;
mod lock;
mod python_checkpoint;
mod telemetry;
#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};

pub use lock::DecisionLock;
pub use telemetry::{TELEMETRY_CONSENT_BLURB, TELEMETRY_CONSENT_TITLE, TELEMETRY_POLICY_ID};

use super::config::{self, Env};
use super::platform::go::{self, Error, Result, quote};
use super::platform::gojson;
use super::ui::{self, Question};

const ACK_FILE_NAME: &str = ".migrations.json";
const ACKED: &str = "acked";

/// Asks, and fails when the question was aborted.
type Confirm<'a> = &'a mut dyn FnMut(&Question<'_>) -> Result<bool>;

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
    /// Without it every change takes the lock for itself.
    lock: Option<DecisionLock>,
}

impl Acks {
    /// A damaged file is an error, because its answers would be lost.
    fn load(home: &Path) -> Result<Self> {
        let path = go::join(&[home, Path::new(ACK_FILE_NAME)]);
        let entries = read(&path)?;
        Ok(Self {
            path,
            entries,
            lock: None,
        })
    }

    fn home(&self) -> &Path {
        self.path.parent().unwrap_or(Path::new(""))
    }

    /// Reads the answers again, because another launcher may have changed them
    /// before this one got the lock.
    fn lock(&mut self) -> Result<()> {
        let lock = DecisionLock::acquire(self.home())?;
        self.entries = read(&self.path)?;
        self.lock = Some(lock);
        Ok(())
    }

    fn add(&mut self, id: &str) -> Result<()> {
        self.replace(&[id], |_| false)
    }

    /// Adds and removes answers in one step.
    fn replace(&mut self, added: &[&str], removed: impl Fn(&str) -> bool) -> Result<()> {
        let is_locked = self.lock.is_some();
        if !is_locked {
            self.lock()?;
        }
        let mut entries = self.entries.clone();
        entries.retain(|id, _| !removed(id));
        entries.extend(added.iter().map(|id| (id.to_string(), ACKED.to_string())));
        let result = self.write(entries, sync_directory);
        if !is_locked {
            self.lock = None;
        }
        result
    }

    /// Replaces the file as a whole, so that a failure keeps the old answers.
    fn write(
        &mut self,
        entries: BTreeMap<String, String>,
        sync: impl Fn(&Path) -> Result<()>,
    ) -> Result<()> {
        let data =
            serde_json::to_vec_pretty(&entries).map_err(|err| Error::new(err.to_string()))?;
        let home = self.home().to_path_buf();
        go::mkdir_all(&home, 0o755)?;
        let mut file = go::create_temp(&home, ".migrations-*.tmp")?;
        file.write_all(&data)
            .and_then(|()| file.as_file().sync_all())
            .map_err(|err| Error::file("write", file.path(), &err))?;
        file.persist(&self.path)
            .map_err(|err| Error::link("rename", err.file.path(), &self.path, &err.error))?;
        // The new file is visible from here on, whatever happens next.
        self.entries = entries;
        sync(&home).map_err(|err| {
            err.wrap(
                "migration acknowledgment replacement is visible but its durability is unknown",
            )
        })
    }
}

/// Makes the new name of a file survive a crash. Windows has no such call.
#[cfg_attr(not(unix), allow(unused_variables))]
fn sync_directory(path: &Path) -> Result<()> {
    #[cfg(unix)]
    std::fs::File::open(path)
        .map_err(|err| Error::file("open", path, &err))?
        .sync_all()
        .map_err(|err| Error::file("sync", path, &err))?;
    Ok(())
}

fn read(path: &Path) -> Result<BTreeMap<String, String>> {
    match go::read_file(path) {
        Ok(data) => decode(&data).map_err(|err| err.wrap("decode migration acknowledgments")),
        Err(err) if err.is_not_found() => Ok(BTreeMap::new()),
        Err(err) => Err(err.wrap("read migration acknowledgments")),
    }
}

fn decode(data: &[u8]) -> Result<BTreeMap<String, String>> {
    let entries: Option<BTreeMap<String, String>> = gojson::unmarshal(data)?;
    let entries = entries.ok_or_else(|| Error::new("expected an object"))?;
    if entries.values().any(|status| status != ACKED) {
        return Err(Error::new("invalid status"));
    }
    Ok(entries)
}

impl<'a> Ctx<'a> {
    fn new(env: &'a mut Env, is_tty: bool, confirm: Confirm<'a>) -> Result<Self> {
        let home = config::decepticon_home();
        Ok(Self {
            env_path: config::env_path(),
            env,
            acks: Acks::load(&home)?,
            home,
            is_tty,
            confirm,
        })
    }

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
            "telemetry-consent-hold",
            telemetry::hold_telemetry_until_reconsent,
        ),
        Step {
            interactive: true,
            ..step(TELEMETRY_POLICY_ID, telemetry::apply_telemetry_reconsent)
        },
    ]
}

/// Applies every step and fails while the threads of an earlier Python server
/// wait for a decision, or if their copy no longer matches. `env` holds the
/// settings of `.env`, and afterwards also what the steps changed.
///
/// The caller keeps the lock until the services run on the chosen history.
pub fn prepare_start(env: &mut Env) -> Result<Option<DecisionLock>> {
    with_terminal(env, |ctx| {
        run(ctx, &registry());
        python_checkpoint::require_decision(ctx)?;
        Ok(ctx.acks.lock.take())
    })
}

/// Copies the threads of an earlier Python server, if the user agrees. Returns
/// a note for the user, or an empty text if there was nothing to do.
pub fn migrate_checkpoints(env: &mut Env) -> Result<String> {
    with_terminal(env, python_checkpoint::migrate)
}

fn with_terminal<T>(env: &mut Env, work: impl FnOnce(&mut Ctx) -> Result<T>) -> Result<T> {
    let is_tty = std::io::stdin().is_terminal();
    let mut confirm = |question: &Question<'_>| Ok(question.answer()?);
    let mut ctx = Ctx::new(env, is_tty, &mut confirm)?;
    ctx.acks.lock()?;
    work(&mut ctx)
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
    Acks::load(home)?.add(id)
}
