use serde::Deserialize;

use super::{golden, messages, sent};
use crate::internal::platform::testenv::TestEnv;
use crate::internal::ui::decepticon_theme;
use crate::internal::ui::form::{
    Choice, Confirm, EchoMode, Form, Group, Input, MultiSelect, Note, Select, Value,
};
use crate::internal::ui::tea::Msg;

pub struct Answered {
    pub name: Value<String>,
    pub secret: Value<String>,
    pub choice: Value<String>,
    pub many: Value<Vec<String>>,
    pub bare: Value<Vec<String>>,
    pub yes: Value<bool>,
    pub sure: Value<bool>,
}

impl Answered {
    pub fn new() -> Self {
        Answered {
            name: Value::new("start".to_string()),
            secret: Value::default(),
            choice: Value::new("gamma".to_string()),
            many: Value::new(vec!["b.example".to_string(), "h.example".to_string()]),
            bare: Value::default(),
            yes: Value::default(),
            sure: Value::default(),
        }
    }

    pub fn dump(&self) -> Vec<String> {
        vec![
            self.name.get(),
            self.secret.get(),
            self.choice.get(),
            self.many.get().join("|"),
            self.bare.get().join("|"),
            self.yes.get().to_string(),
            self.sure.get().to_string(),
        ]
    }
}

pub fn choices(names: &str) -> Vec<Choice<String>> {
    names
        .split_whitespace()
        .map(|name| Choice::new(name, name.to_lowercase()))
        .collect()
}

pub fn required(text: &str) -> Result<(), String> {
    if text.trim().is_empty() {
        return Err(
            "a value is required here, please enter something that is not blank".to_string(),
        );
    }
    Ok(())
}

pub fn refuse(wrong: bool, message: &str) -> Result<(), String> {
    if wrong {
        return Err(message.to_string());
    }
    Ok(())
}

fn inputs(a: &Answered) -> Form {
    let secret = a.secret.clone();
    Form::new(vec![
        Group::new(vec![
            Box::new(
                Note::new()
                    .title("Welcome to the setup of this program")
                    .description(
                        "Some *bold* and _slanted_ words, a \\_ and a `code span that never ends",
                    ),
            ),
            Box::new(
                Input::new()
                    .title("Engagement name")
                    .description("Lowercase, hyphens allowed. Used as the workspace directory name (e.g., acme-external-2026).")
                    .placeholder("e.g., acme-external-2026")
                    .value(&a.name)
                    .validate(required),
            ),
            Box::new(
                Input::new()
                    .title("Key")
                    .placeholder("sk-ünïcode placeholder that is long")
                    .echo_mode(EchoMode::Password)
                    .value(&a.secret),
            ),
        ])
        .title("New engagement")
        .description("Two questions. They have a description that is long enough to wrap on small terminals."),
        Group::new(vec![Box::new(
            Confirm::new().title("Only with a secret").value(&a.yes),
        )])
        .with_hide_func(move || secret.get().is_empty()),
        Group::new(vec![Box::new(Input::new().value(&a.choice))]),
    ])
    .with_theme(decepticon_theme)
}

fn select(a: &Answered) -> Form {
    let letters = "Alpha Beta Gamma Delta Epsilon Zeta a-very-long-option-name-that-needs-to-wrap-on-narrow-terminals";
    Form::new(vec![Group::new(vec![
        Box::new(
            Select::new()
                .title("Pick a letter")
                .description("Greek only.")
                .options(choices(letters))
                .value(&a.choice)
                .height(6)
                .validate(|letter: &String| refuse(letter == "beta", "not beta")),
        ),
        Box::new(
            Select::new()
                .title("Update?")
                .options(vec![Choice::new("Yes", true), Choice::new("No", false)])
                .value(&a.sure),
        ),
    ])])
    .with_theme(decepticon_theme)
}

fn multi(a: &Answered) -> Form {
    let hosts = "a.example b.example c.example d.example e.example f.example g.example h.example j.example k.example";
    Form::new(vec![
        Group::new(vec![Box::new(
            MultiSelect::new()
                .title("Recommended")
                .description("SPACE toggles.\nENTER confirms.")
                .filterable(true)
                .height(7)
                .options(choices(hosts))
                .value(&a.many)
                .validate(|hosts| refuse(hosts.is_empty(), "select at least one")),
        )])
        .title("Scope"),
        Group::new(vec![Box::new(
            MultiSelect::new()
                .title("No height")
                .filterable(false)
                .options(choices("One Two Three Four"))
                .value(&a.bare),
        )]),
    ])
    .with_theme(decepticon_theme)
}

pub fn confirm(a: &Answered) -> Form {
    Form::new(vec![
        Group::new(vec![
            Box::new(
                Confirm::new()
                    .title("Delete everything?")
                    .description("This cannot be undone, so think about it for a while before you answer this question.")
                    .affirmative("Delete")
                    .negative("Keep")
                    .value(&a.yes)
                    .validate(|&yes| refuse(yes, "better not")),
            ),
            Box::new(
                Confirm::new()
                    .affirmative("Go on")
                    .negative("")
                    .value(&a.sure),
            ),
        ]),
        Group::new(vec![Box::new(
            Note::new().title("Done").description("Nothing else."),
        )]),
    ])
    .with_theme(decepticon_theme)
}

fn plain(a: &Answered) -> Form {
    Form::new(vec![Group::new(vec![
        Box::new(
            Input::new()
                .title("Name")
                .placeholder("name")
                .value(&a.name),
        ),
        Box::new(
            Select::new()
                .title("Letter")
                .options(choices("Alpha Beta Gamma"))
                .value(&a.choice),
        ),
        Box::new(
            MultiSelect::new()
                .title("Many")
                .options(choices("a.example b.example"))
                .value(&a.many),
        ),
        Box::new(Confirm::new().title("Sure?").value(&a.sure)),
        Box::new(Note::new().title("Note").description("text")),
    ])])
}

#[derive(Deserialize)]
struct Script {
    form: String,
    steps: Vec<Step>,
}

#[derive(Deserialize)]
struct Step {
    input: String,
    view: String,
    values: Vec<String>,
}

fn send(form: &mut Form, msg: &Msg) {
    let command = form.update(msg);
    for next in sent(command) {
        send(form, &next);
    }
}

#[test]
fn forms_show_and_answer_like_the_original() {
    let mut env = TestEnv::lock();
    env.set("TERM", "xterm");
    for (number, script) in golden::<Vec<Script>>("forms.json").iter().enumerate() {
        let answers = Answered::new();
        let mut form = match script.form.as_str() {
            "inputs" => inputs(&answers),
            "select" => select(&answers),
            "multi" => multi(&answers),
            "confirm" => confirm(&answers),
            _ => plain(&answers),
        };
        for msg in sent(form.init()) {
            send(&mut form, &msg);
        }
        for (index, step) in script.steps.iter().enumerate() {
            if index > 0 {
                for msg in messages(&step.input) {
                    send(&mut form, &msg);
                }
            }
            let place = format!("script {number}, step {index} ({})", step.input);
            let view = form.view();
            assert!(
                view == step.view,
                "{place}\ngot:\n{view}\nwant:\n{}\n{:?}\n{:?}",
                step.view,
                view,
                step.view
            );
            assert_eq!(answers.dump(), step.values, "{place}");
        }
    }
}
