//! `decepticon onboard`, the setup wizard.

mod answers;
mod form;
pub mod methods;
mod steps;
#[cfg(test)]
mod tests;

use std::sync::mpsc;
use std::time::Duration;

use super::infracontrol::ensure_installed;
use super::legacy_credentials::bhce_credential_updates;
use super::local_models::{
    LocalModelResolution, probe_client, resolve_lmstudio_model, resolve_ollama_model,
};
use super::ollama_models::{OllamaProbe, probe_ollama_for_onboard};
use super::onboard_gate::{EndpointProbe, GateInput, Verdict, evaluate, probe_openai_endpoint};
use crate::cobra::{Command, Failure, Flag, Invocation};
use crate::internal::config::{self, Env, InstallationSecrets};
use crate::internal::migrate::{TELEMETRY_POLICY_ID, mark_acked};
use crate::internal::platform::go::{Error, Result};
use crate::internal::platform::{self, SystemInfo};
use crate::internal::starprompt::prompt_if_not_starred;
use crate::internal::ui::{self, CYAN, DIM, GREEN};
use answers::Answers;
#[cfg(all(test, unix))]
pub(super) use form::system_check;

/// Bounds the wait for Ollama over all its candidate addresses.
const OLLAMA_BUDGET: Duration = Duration::from_secs(3);

pub fn command() -> Command {
    Command::new("onboard")
        .short("Configure Decepticon (auth methods, model profile, observability)")
        .long(
            "Run the interactive setup wizard for Decepticon.

It configures an authentication method (Anthropic, OpenAI, Gemini,
OpenRouter, Ollama local, or a custom OpenAI-compatible endpoint), a
model profile, and observability settings, then writes them to
~/.decepticon/.env and downloads the configuration files needed to
boot the stack.

The wizard only finishes once at least one selected method is
actually usable (real credential, or a local server with a model
loaded); otherwise it returns to the form. Ctrl+C cancels without
writing anything.

Safe to re-run: with --reset it reconfigures even when .env already
exists; without it the wizard is skipped when .env already holds a
usable provider that can serve the selected model profile, and runs
when it does not (placeholders only, or a profile with an empty tier).",
        )
        .example(
            "  decepticon onboard           Run the setup wizard for a new install
  decepticon onboard --reset   Reconfigure an existing installation",
        )
        .flag(Flag::bool(
            "reset",
            "Reconfigure even if .env already exists",
        ))
        .run(run)
}

fn run(call: &Invocation<'_>) -> std::result::Result<(), Failure> {
    Ok(run_onboard(call.bool("reset"))?)
}

pub fn run_onboard(reset: bool) -> Result<()> {
    let path = config::env_path();
    let existing = match config::env_exists() {
        true => Some(config::load_env(&path).map_err(|err| err.wrap("read existing .env"))?),
        false => None,
    };
    if let Some(existing) = existing.as_ref().filter(|_| !reset)
        && is_configured(existing)
    {
        return Ok(());
    }
    let answers = Answers::new(existing.as_ref());
    let settings = ask(&answers, existing.as_ref())?;
    save(&settings)?;
    print_summary(&answers);

    ui::println("");
    if let Err(err) = ensure_installed() {
        // `decepticon start` then starts the supervisor itself.
        ui::warning(&format!("infracontrol install skipped: {err}"));
    }
    ui::println("");
    prompt_if_not_starred();
    ui::dim_text("  Run 'decepticon' to start the platform");
    Ok(())
}

/// Whether the settings can serve the selected profile. Tells the user why the
/// wizard starts or does not.
fn is_configured(existing: &Env) -> bool {
    let path = config::env_path();
    let path = path.display();
    if !config::has_usable_provider(existing, "") {
        ui::warning(&format!(
            "Existing .env at {path} has no usable model provider configured."
        ));
        ui::dim_text(
            "Running the setup wizard — at least one working method is required. Ctrl+C cancels without changes.",
        );
        ui::println("");
        return false;
    }
    if let Some(problem) = config::profile_coverage_problem(existing, "") {
        ui::warning(&format!(
            "Existing .env at {path} cannot serve the selected model profile."
        ));
        ui::println(&format!("  {problem}"));
        ui::dim_text(
            "Running the setup wizard — add a provider for the missing tier, or choose a profile the current methods can serve. Ctrl+C cancels without changes.",
        );
        ui::println("");
        return false;
    }
    ui::info(&format!(".env already configured at {path}"));
    ui::dim_text("Run 'decepticon onboard --reset' to reconfigure");
    true
}

/// Shows the form until its answers can work. They stay in it from one pass to
/// the next, and nothing is written when the user cancels.
fn ask(answers: &Answers, existing: Option<&Env>) -> Result<Env> {
    let system = platform::detect();
    loop {
        let pass = Pass::run(&system, answers, existing)?;
        let verdict = pass.verdict(answers);
        if verdict.problems.is_empty() {
            pass.report(&verdict);
            return Ok(pass.settings);
        }
        ui::println("");
        ui::warning("Setup is not complete yet:");
        for problem in verdict.problems {
            ui::println(&format!("  {}", problem.replace('\n', "\n  ")));
        }
        ui::dim_text(
            "Returning to the form — fix the above and continue, or press Ctrl+C to cancel without writing .env.",
        );
        ui::println("");
    }
}

/// One pass through the form, and what the entered servers answered.
struct Pass {
    ollama_probe: OllamaProbe,
    lm_studio: Option<LocalModelResolution>,
    ollama: Option<LocalModelResolution>,
    settings: Env,
}

impl Pass {
    fn run(system: &SystemInfo, answers: &Answers, existing: Option<&Env>) -> Result<Self> {
        // Each time, because the user may have started Ollama since.
        let ollama_probe = probe_ollama_in_time();
        form::build(system, answers, &ollama_probe)
            .run()
            .map_err(|err| Error::from(err).wrap("setup cancelled"))?;
        answers.clear_unselected();
        let client = probe_client();
        let resolve = |method, base, model, resolve: Resolve| {
            if !answers.has(method) {
                return None;
            }
            let model = answers.text(model);
            let found = resolve(&client, &answers.text(base).get(), &model.get());
            model.set(found.model.clone());
            Some(found)
        };
        let lm_studio = resolve(
            methods::LMSTUDIO_LOCAL,
            "LMSTUDIO_API_BASE",
            "LMSTUDIO_MODEL",
            resolve_lmstudio_model,
        );
        let ollama = resolve(
            methods::OLLAMA_LOCAL,
            "OLLAMA_API_BASE",
            "OLLAMA_MODEL",
            resolve_ollama_model,
        );
        let secrets = installation_secrets(existing)
            .map_err(|err| err.wrap("generate installation credentials"))?;
        Ok(Self {
            ollama_probe,
            lm_studio,
            ollama,
            settings: answers.settings(existing, &secrets),
        })
    }

    fn verdict(&self, answers: &Answers) -> Verdict {
        let (custom, ollama_cloud) = probe_endpoints(answers);
        evaluate(&GateInput {
            methods: &answers.methods.get(),
            env: &self.settings,
            home_dir: "",
            lm_studio: self.lm_studio.as_ref(),
            ollama_probe: Some(&self.ollama_probe),
            ollama: self.ollama.as_ref(),
            custom: custom.as_ref(),
            ollama_cloud: ollama_cloud.as_ref(),
        })
    }

    fn report(&self, verdict: &Verdict) {
        for found in [&self.lm_studio, &self.ollama].into_iter().flatten() {
            if !found.notice.is_empty() {
                ui::info(&found.notice);
            }
        }
        for warning in &verdict.warnings {
            ui::warning(warning);
        }
    }
}

type Resolve = fn(&platform::http::HttpClient, &str, &str) -> LocalModelResolution;

/// Without an answer in time Ollama counts as unreachable.
fn probe_ollama_in_time() -> OllamaProbe {
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        // Nobody listens any more once the time is over.
        drop(sender.send(probe_ollama_for_onboard(steps::DEFAULT_OLLAMA_API_BASE)));
    });
    receiver.recv_timeout(OLLAMA_BUDGET).unwrap_or_default()
}

/// Asks both at the same time, so that their timeouts do not add up.
fn probe_endpoints(answers: &Answers) -> (Option<EndpointProbe>, Option<EndpointProbe>) {
    let entered = |method, base, key| {
        let entered = (answers.text(base).get(), answers.text(key).get());
        answers.has(method).then_some(entered)
    };
    let custom = entered(
        methods::CUSTOM_OPENAI_API,
        "CUSTOM_OPENAI_API_BASE",
        "CUSTOM_OPENAI_API_KEY",
    );
    let ollama = entered(
        methods::OLLAMA_CLOUD,
        "OLLAMA_CLOUD_API_BASE",
        "OLLAMA_CLOUD_API_KEY",
    );
    let probe = |(base, key): (String, String)| probe_openai_endpoint(&base, &key);
    std::thread::scope(|scope| {
        let custom = custom.map(|entered| scope.spawn(move || probe(entered)));
        let ollama = ollama.map(probe);
        let custom = custom.map(|thread| {
            let answer = thread.join();
            answer.unwrap_or(EndpointProbe::Unreachable(None))
        });
        (custom, ollama)
    })
}

/// New credentials, except where the databases may already use old ones.
fn installation_secrets(existing: Option<&Env>) -> Result<InstallationSecrets> {
    let mut secrets = config::new_installation_secrets()?;
    let Some(existing) = existing else {
        return Ok(secrets);
    };
    let mut known = existing.clone();
    known.extend(bhce_credential_updates(existing, &secrets).updates);
    for (name, secret) in [
        ("LITELLM_MASTER_KEY", &mut secrets.litellm_master_key),
        ("LITELLM_SALT_KEY", &mut secrets.litellm_salt_key),
        (
            "DECEPTICON_QUANTUM_API_TOKEN",
            &mut secrets.quantum_api_token,
        ),
        ("POSTGRES_PASSWORD", &mut secrets.postgres_password),
        ("NEO4J_PASSWORD", &mut secrets.neo4j_password),
        (
            "BHCE_POSTGRES_PASSWORD",
            &mut secrets.bhce_postgres_password,
        ),
        ("BHCE_NEO4J_PASSWORD", &mut secrets.bhce_neo4j_password),
        (
            "BHCE_DEFAULT_ADMIN_PASSWORD",
            &mut secrets.bhce_default_admin_password,
        ),
        ("BHCE_JWT_SIGNING_KEY", &mut secrets.bhce_jwt_signing_key),
    ] {
        let value = known.get(name).map_or("", |value| value.trim());
        if !value.is_empty() {
            value.clone_into(secret);
        }
    }
    Ok(secrets)
}

/// Checks once more that the settings can work, whatever the wizard did.
fn save(settings: &Env) -> Result<()> {
    if !config::has_usable_provider(settings, "") {
        return Err(Error::new(
            "refusing to write .env: no usable model provider configured; run 'decepticon onboard' and complete at least one method",
        ));
    }
    if let Some(problem) = config::profile_coverage_problem(settings, "") {
        return Err(Error::new(format!("refusing to write .env: {problem}")));
    }
    config::write_env_from_embed(config::env_path(), settings)
        .map_err(|err| err.wrap("write .env"))?;
    // The user has just answered what a later start would otherwise ask.
    if let Err(err) = mark_acked(&config::decepticon_home(), TELEMETRY_POLICY_ID) {
        ui::warning(&format!("Could not record telemetry consent ack: {err}"));
    }
    Ok(())
}

fn print_summary(answers: &Answers) {
    let row = |label: &str, value: String| {
        let (bar, label) = (DIM.render("  │"), CYAN.render(label));
        ui::println(&format!("{bar}{label}{value}"));
    };
    ui::println("");
    ui::println(&GREEN.render("  ✓ Configuration saved"));
    ui::println("");
    ui::println(&DIM.render("  ┌──────────────────────────────────┐"));
    row("  Methods   ", DIM.render(&answers.priority().join(", ")));
    row("  Profile   ", DIM.render(answers.profile.get()));
    row("  Language  ", DIM.render(answers.language.get()));
    if answers.use_langsmith.get() {
        row("  LangSmith ", GREEN.render("enabled"));
    }
    if answers.telemetry.get() != "off" {
        row("  Telemetry ", GREEN.render(answers.telemetry.get()));
    }
    ui::println(&DIM.render("  │"));
    let path = DIM.render(&config::env_path().to_string_lossy());
    ui::println(&format!("{}{path}", DIM.render("  │  ")));
    ui::println(&DIM.render("  └──────────────────────────────────┘"));
    ui::println("");
}
