//! The pages of the setup wizard.

use super::answers::Answers;
use super::methods::CHOICES;
use super::steps::{DEFAULT_OLLAMA_API_BASE, LANGSMITH_KEY, Question, STEPS, Step};
use crate::cmd::ollama_models::OllamaProbe;
use crate::internal::migrate::{TELEMETRY_CONSENT_BLURB, TELEMETRY_CONSENT_TITLE};
use crate::internal::platform::SystemInfo;
use crate::internal::ui::decepticon_theme;
use crate::internal::ui::form::{
    Choice, Confirm, EchoMode, Field, Form, Group, Input, MultiSelect, Note, Select, Value,
};

const PROFILES: [(&str, &str); 3] = [
    ("eco", "eco  — per-agent tier (recommended)"),
    ("max", "max  — every agent on HIGH (expensive)"),
    ("test", "test — every agent on LOW (development)"),
];

const LANGUAGES: [(&str, &str); 39] = [
    ("en", "en     — English (default)"),
    ("no", "no     — Norwegian"),
    ("da", "da     — Danish"),
    ("sv", "sv     — Swedish"),
    ("fi", "fi     — Finnish"),
    ("is", "is     — Icelandic"),
    ("ko", "ko     — Korean"),
    ("ja", "ja     — Japanese"),
    ("zh", "zh     — Chinese"),
    ("zh-tw", "zh-tw  — Traditional Chinese"),
    ("es", "es     — Spanish"),
    ("pt", "pt     — Portuguese"),
    ("pt-br", "pt-br  — Brazilian Portuguese"),
    ("de", "de     — German"),
    ("fr", "fr     — French"),
    ("nl", "nl     — Dutch"),
    ("it", "it     — Italian"),
    ("pl", "pl     — Polish"),
    ("cs", "cs     — Czech"),
    ("uk", "uk     — Ukrainian"),
    ("ro", "ro     — Romanian"),
    ("hr", "hr     — Croatian"),
    ("bg", "bg     — Bulgarian"),
    ("ru", "ru     — Russian"),
    ("el", "el     — Greek"),
    ("hu", "hu     — Hungarian"),
    ("tr", "tr     — Turkish"),
    ("ar", "ar     — Arabic"),
    ("fa", "fa     — Persian"),
    ("he", "he     — Hebrew"),
    ("hi", "hi     — Hindi"),
    ("th", "th     — Thai"),
    ("vi", "vi     — Vietnamese"),
    ("id", "id     — Indonesian"),
    ("ms", "ms     — Malay"),
    ("tl", "tl     — Filipino"),
    ("sw", "sw     — Swahili"),
    ("af", "af     — Afrikaans"),
    ("wenyan", "wenyan — 文言文 + English technical terms"),
];

/// The wizard with the answers so far.
pub fn build(system: &SystemInfo, answers: &Answers, ollama: &OllamaProbe) -> Form {
    let mut groups = vec![
        page("System Check", &system_check(system)),
        page(
            "Decepticon Setup",
            "Configure auth methods, model profile, and\nobservability.\n\nUse ↑↓ to navigate, space to toggle, Enter to confirm.",
        ),
        methods(answers),
    ];
    groups.extend(STEPS.iter().map(|step| provider(step, answers, ollama)));
    groups.push(profile(answers));
    groups.push(language(answers));
    groups.extend(langsmith(answers));
    groups.push(
        Group::new(vec![Box::new(telemetry(&answers.telemetry))])
            .title("5 / 5  ·  Usage telemetry"),
    );
    Form::new(groups).with_theme(decepticon_theme)
}

fn page(title: &str, text: &str) -> Group {
    Group::new(vec![note(title, text)])
}

fn note(title: &str, text: &str) -> Box<dyn Field> {
    Box::new(Note::new().title(title).description(text))
}

/// Whether this machine can run the stack, and what is missing if not. The
/// wizard goes on either way.
pub fn system_check(system: &SystemInfo) -> String {
    let wsl = if system.is_wsl { " · WSL2" } else { "" };
    let mut engine = "unavailable".to_owned();
    if !system.runtime.name.is_empty() {
        engine = format!("{} · running", system.runtime.name);
        if system.compose_available {
            engine.push_str(" · compose");
        }
    }
    let verdict = if system.ready() {
        "This system is ready to run Decepticon.".to_owned()
    } else {
        format!(
            "{}\nYou can still configure credentials now and sort out the container runtime before launching.",
            system.runtime_hint()
        )
    };
    let (os, arch) = (system.os_label(), &system.arch);
    format!("OS       {os}  ({arch}){wsl}\nRuntime  {engine}\n\n{verdict}")
}

fn choices(entries: &[(&'static str, &str)]) -> Vec<Choice<&'static str>> {
    let entries = entries.iter();
    entries
        .map(|(value, label)| Choice::new(*label, *value))
        .collect()
}

fn methods(answers: &Answers) -> Group {
    let field = MultiSelect::new()
        .title("Auth Methods")
        .description("Press SPACE to toggle, ENTER to confirm.\nUse ↑↓ to scroll, '/' to filter the list.\nPick every credential you have — each is an\nindependent fallback in priority order.")
        .filterable(true)
        .height(15)
        .options(choices(&CHOICES))
        .value(&answers.methods)
        .validate(|chosen| {
            if chosen.is_empty() {
                return Err("select at least one credential".to_owned());
            }
            Ok(())
        });
    Group::new(vec![Box::new(field)])
        .title("1 / 5  ·  Credentials")
        .description("Select all that apply")
}

fn provider(step: &'static Step, answers: &Answers, ollama: &OllamaProbe) -> Group {
    let explanation = step.note.map(|(title, text)| note(title, text));
    let mut fields: Vec<Box<dyn Field>> = explanation.into_iter().collect();
    for question in step.questions {
        let answer = answers.text(question.name);
        fields.push(match question.name {
            "OLLAMA_MODEL" => ollama_model(ollama, &answer),
            _ => Box::new(input(question, &answer)),
        });
    }
    let methods = answers.methods.clone();
    Group::new(fields)
        .title(&format!("2 / 5  ·  {}", step.title))
        .with_hide_func(move || !methods.get().contains(&step.method))
}

fn input(question: &'static Question, answer: &Value<String>) -> Input {
    let field = Input::new()
        .title(question.title)
        .description(question.description)
        .placeholder(question.placeholder)
        .value(answer)
        .validate(|text| question.check(text));
    if question.secret {
        field.echo_mode(EchoMode::Password)
    } else {
        field
    }
}

/// The models of the host that can call tools, which every agent does. Without
/// one there is only advice, and the wizard cannot be completed.
fn ollama_model(ollama: &OllamaProbe, answer: &Value<String>) -> Box<dyn Field> {
    let models = &ollama.tool_capable_models;
    if let Some(first) = models.first() {
        if !models.contains(&answer.get()) {
            answer.set(first.clone());
        }
        let options = models.iter().map(|name| Choice::new(name, name.clone()));
        let field = Select::new()
            .title("OLLAMA_MODEL")
            .description("Tool-capable models found on your host. Decepticon\nagents always emit tool calls — these are the only\nmodels the wizard will accept.")
            .options(options.collect())
            .value(answer);
        return Box::new(field);
    }
    const RECHECK: &str = "Fix it, finish the wizard, and it will re-check and\nreturn here until a tool-capable model is available\n(Ctrl+C cancels without writing .env).";
    if ollama.reachable {
        return note(
            "OLLAMA_MODEL — no tool-capable models found",
            &format!(
                "Ollama is reachable but none of your pulled models\nadvertise the 'tools' capability. Decepticon agents\nalways emit tool calls, so a model without tool\nsupport cannot power them.\n\n  ollama pull qwen3-coder:30b\n  ollama show qwen3-coder:30b   # capabilities should list 'tools'\n\n{RECHECK}"
            ),
        );
    }
    note(
        "OLLAMA_MODEL — Ollama not reachable",
        &format!(
            "Could not reach Ollama at {DEFAULT_OLLAMA_API_BASE}.\n\nMost likely Ollama isn't running or is bound to\n127.0.0.1 only (which the Decepticon container can't\nsee). Launch it on all interfaces, pull a tool-capable\nmodel, then re-run the wizard:\n\n  OLLAMA_HOST=0.0.0.0:11434 ollama serve\n  ollama pull qwen3-coder:30b\n  ollama show qwen3-coder:30b   # capabilities should list 'tools'\n\n{RECHECK}"
        ),
    )
}

fn profile(answers: &Answers) -> Group {
    let field = Select::new()
        .title("Model Profile")
        .description("eco  per-agent tier (recommended)\nmax  every agent on HIGH (expensive)\ntest every agent on LOW (development)")
        .options(choices(&PROFILES))
        .value(&answers.profile);
    Group::new(vec![Box::new(field)]).title("3 / 5  ·  Profile")
}

fn language(answers: &Answers) -> Group {
    let field = Select::new()
        .title("Agent Language")
        .description("Language for all agent prose output (menus, questions,\nsummaries, errors). Technical output stays in English.\nCountry codes (dk, se, jp, cn) are auto-resolved.")
        .options(choices(&LANGUAGES))
        .value(&answers.language);
    Group::new(vec![Box::new(field)]).title("4 / 5  ·  Language")
}

fn langsmith(answers: &Answers) -> [Group; 2] {
    let wanted = Confirm::new()
        .title("Enable LangSmith?")
        .description("LLM observability and trace collection")
        .affirmative("Yes")
        .negative("No")
        .value(&answers.use_langsmith);
    let key = input(&LANGSMITH_KEY, &answers.langsmith_key);
    let use_langsmith = answers.use_langsmith.clone();
    [
        Group::new(vec![Box::new(wanted)]).title("5 / 5  ·  Observability"),
        Group::new(vec![Box::new(key)])
            .title("5 / 5  ·  LangSmith")
            .with_hide_func(move || !use_langsmith.get()),
    ]
}

pub(super) fn telemetry(choice: &Value<&'static str>) -> Select<&'static str> {
    Select::new()
        .title(TELEMETRY_CONSENT_TITLE)
        .description(TELEMETRY_CONSENT_BLURB)
        .options(choices(&[
            ("off", "No, keep it off"),
            ("basic", "Basic: stats and masked reasoning (recommended)"),
        ]))
        .value(choice)
}
