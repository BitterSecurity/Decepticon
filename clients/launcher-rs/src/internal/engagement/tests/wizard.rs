use std::collections::VecDeque;
use std::io::{self, Read};
use std::path::Path;

use serde_json::Value;

use super::super::direct_scope::ScopeOptions;
use super::super::discovery::DiscoveryConfig;
use super::super::picker::PickerItem;
use super::super::scope_preview::render_scope_preview;
use super::super::scope_targets::{ScopeLists, build_scope_lists};
use super::super::select::open;
use super::super::wizard::{Console, Wizard, merge_recommendations};
use super::super::{Choice, engagement_dir, mark_started};
use super::{APPROVED, rows, strings, write_roe};
use crate::internal::inventory::Store;
use crate::internal::platform::go::Error;
use crate::internal::platform::http::HttpClient;
use crate::internal::platform::testenv::TestEnv;
use crate::internal::platform::testserver::{reply, serve};
use crate::internal::ui::ansi::strip;
use crate::internal::ui::form::{self, Answers, Field as _, Form, Note};
use crate::internal::ui::tea::{Cmd, Key, Msg};

fn text(value: &Value) -> String {
    value.as_str().unwrap().to_owned()
}

/// Certificate logs and passive DNS; an empty answer is a failure.
fn fake_sources(certificates: String, dns: String) -> DiscoveryConfig {
    let base = serve(move |request| {
        let is_dns = request.line.starts_with("GET /dns");
        let body = if is_dns { &dns } else { &certificates };
        reply(if body.is_empty() { 503 } else { 200 }, body.as_str())
    });
    DiscoveryConfig {
        ct_base_url: format!("{base}/ct"),
        dns_base_url: format!("{base}/dns"),
        client: HttpClient::default(),
    }
}

/// A terminal gives one line per read.
struct Lines(VecDeque<String>);

impl Read for Lines {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let line = self.0.pop_front().map(|line| line + "\n");
        line.unwrap_or_default().as_bytes().read(buffer)
    }
}

struct LineConsole {
    input: Lines,
    output: Vec<u8>,
}

impl LineConsole {
    fn new(lines: Vec<String>) -> Self {
        Self {
            input: Lines(lines.into()),
            output: Vec::new(),
        }
    }
}

impl Console for LineConsole {
    fn ask(&mut self, mut form: Form) -> Result<(), form::Error> {
        form.run_accessible(&mut self.output, &mut Answers::reader(&mut self.input))
            .map_err(|error| form::Error::Failed(error.to_string()))
    }

    fn info(&mut self, message: &str) {
        self.output.extend(format!("● {message}\n").bytes());
    }
}

fn run_script(home: &Path, script: &Value, console: &mut dyn Console) -> Result<Scope, Error> {
    let discovery = fake_sources(text(&script["ct"]), text(&script["dns"]));
    let mut wizard = Wizard {
        home,
        inventory: &Store::default(),
        discovery: &discovery,
        console,
    };
    let document = text(&script["roe"]);
    if document.is_empty() {
        return wizard.new_engagement();
    }
    write_roe(&engagement_dir(home, "draft"), document);
    let (lists, options) = wizard.edit_draft("draft")?;
    Ok(("draft".to_owned(), lists, options))
}

type Scope = (String, ScopeLists, ScopeOptions);

#[test]
fn questions_on_a_dumb_terminal_match_go() {
    let mut env = TestEnv::lock();
    env.set("TERM", "dumb");
    for script in rows("wizard.json") {
        let home = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(engagement_dir(home.path(), "taken")).unwrap();
        let mut console = LineConsole::new(strings(&script["lines"]));
        let result = run_script(home.path(), &script, &mut console);
        let output = String::from_utf8(console.output).unwrap();
        assert_eq!(strip(&output), text(&script["output"]), "{script}");
        let (slug, lists, options) = match result {
            Ok(scope) => scope,
            Err(error) => {
                assert_eq!(error.to_string(), script["error"], "{script}");
                continue;
            }
        };
        assert_eq!(script["error"], Value::Null, "{script}");
        assert_eq!(slug, script["slug"], "{script}");
        assert_eq!(lists.in_scope, strings(&script["in_scope"]), "{script}");
        let out_of_scope = strings(&script["out_of_scope"]);
        assert_eq!(lists.out_of_scope, out_of_scope, "{script}");
        assert_eq!(lists.dropped, strings(&script["dropped"]), "{script}");
        let expected = ScopeOptions {
            window_days: script["days"].as_i64().unwrap(),
            forbidden_destinations: strings(&script["forbidden"]),
            allow_cloud_metadata: script["cloud"] == true,
            allow_sensitive_tlds: script["tlds"] == true,
        };
        assert_eq!(options, expected, "{script}");
    }
}

/// Types the steps of a recorded session into the forms and compares each
/// screen with the one Go showed.
struct KeyConsole {
    steps: VecDeque<Value>,
}

impl KeyConsole {
    fn compare(&self, form: &mut Form) {
        let step = &self.steps[0];
        let view = strip(&form.view());
        let mut lines: Vec<_> = view.lines().map(str::trim_end).collect();
        while lines.last().is_some_and(|line| line.is_empty()) {
            lines.pop();
        }
        assert_eq!(lines, strings(&step["screen"]), "after {}", step["event"]);
    }
}

fn keys(step: &Value) -> Vec<Msg> {
    let event = text(&step["event"]);
    let Some(typed) = event.strip_prefix("text:") else {
        let key = match event.as_str() {
            "space" => Key::text(" "),
            "y" | "n" => Key::text(&event),
            _ => Key::named(&event),
        };
        return vec![Msg::Key(key)];
    };
    let key = |c: char| Msg::Key(Key::text(&c.to_string()));
    typed.chars().map(key).collect()
}

/// Whether the form ended, and how.
fn perform(form: &mut Form, command: Cmd) -> Option<Result<(), form::Error>> {
    match command {
        Cmd::Send(Msg::Quit) => Some(Ok(())),
        Cmd::Send(Msg::Interrupt) => Some(Err(form::Error::UserAborted)),
        Cmd::Send(msg) => {
            let next = form.update(&msg);
            perform(form, next)
        }
        Cmd::Batch(commands) => commands
            .into_iter()
            .fold(None, |end, command| end.or(perform(form, command))),
        _ => None,
    }
}

impl Console for KeyConsole {
    fn ask(&mut self, mut form: Form) -> Result<(), form::Error> {
        let start = form.init();
        assert!(perform(&mut form, start).is_none());
        form.update(&Msg::WindowSize {
            width: 120,
            height: 45,
        });
        self.compare(&mut form);
        loop {
            self.steps.pop_front();
            for msg in keys(&self.steps[0]) {
                let command = form.update(&msg);
                if let Some(end) = perform(&mut form, command) {
                    return end;
                }
            }
            self.compare(&mut form);
        }
    }

    fn info(&mut self, _: &str) {}
}

fn shown(result: Result<Choice, Error>) -> String {
    let (choice, error) = match result {
        Ok(choice) => (choice, "<nil>".to_owned()),
        Err(error) => (Choice::default(), error.to_string()),
    };
    format!(
        "{{AssistantID:{} Engagement:{} WorkspacePath:{} Mode:{} Target:{} AuthorizationConfirmed:{}}} {error}",
        choice.assistant_id,
        choice.engagement,
        choice.workspace_path.display(),
        choice.mode,
        choice.target,
        choice.authorization_confirmed
    )
}

/// The written scope, without the times of its window.
fn written(home: &Path, name: &str) -> Vec<String> {
    let document = std::fs::read_to_string(home.join(name)).unwrap();
    let is_time = |line: &&str| !line.contains("\"start\": \"") && !line.contains("\"end\": \"");
    document
        .lines()
        .filter(is_time)
        .map(str::to_owned)
        .collect()
}

#[test]
fn forms_on_a_terminal_match_go() {
    let mut env = TestEnv::lock();
    env.set("TERM", "xterm-256color");
    for script in rows("screens.json") {
        let home = tempfile::tempdir().unwrap();
        let mut item = PickerItem::New;
        if script["roe"] != "" {
            write_roe(&engagement_dir(home.path(), "draft"), text(&script["roe"]));
            let slug = "draft".to_owned();
            item = PickerItem::InProgress { slug };
        }
        let discovery = fake_sources(
            text(&script["ct"]),
            "vpn.example.com,192.0.2.1\n".to_owned(),
        );
        let steps = script["steps"].as_array().unwrap().clone();
        let mut console = KeyConsole {
            steps: steps.into(),
        };
        let mut wizard = Wizard {
            home: home.path(),
            inventory: &Store::default(),
            discovery: &discovery,
            console: &mut console,
        };
        let result = shown(open(&mut wizard, &item));
        let result = result.replace(&*home.path().to_string_lossy(), "HOME");
        assert_eq!(result, script["result"], "{}", script["name"]);
        for (name, document) in script["files"].as_object().unwrap() {
            let expected = strings(document);
            assert_eq!(written(home.path(), name), expected, "{}", script["name"]);
        }
    }
}

#[test]
fn remembered_suggestions_come_first_and_only_once() {
    let cases: [(&[&str], &[&str], &[&str]); 5] = [
        (&["a", "b"], &["b", "c"], &["a", "b", "c"]),
        (&[" a ", "a"], &["", "a", "d"], &["a", "d"]),
        (&[], &["x", "x", "y"], &["x", "y"]),
        (&["m"], &[], &["m"]),
        (&[], &[], &[]),
    ];
    let owned = |hosts: &[&str]| {
        hosts
            .iter()
            .map(|&host| host.to_owned())
            .collect::<Vec<_>>()
    };
    for (remembered, live, expected) in cases {
        assert_eq!(
            merge_recommendations(&owned(remembered), &owned(live)),
            expected
        );
    }
}

#[test]
fn the_review_shows_the_exact_scope() {
    let options = ScopeOptions::default();
    let review = |targets: &str, out_of_scope: &str| {
        let lists = build_scope_lists(targets, out_of_scope).unwrap();
        let preview = render_scope_preview("acme-2026", &lists, &options);
        let mut note = Note::new().description(&preview);
        note.set_width(120);
        let rendered = strip(&note.view());
        for target in &lists.in_scope {
            assert!(rendered.contains(target), "{target} in {rendered}");
        }
        preview
    };
    let preview = review(
        "https://example.com/login, *.corp.example.com",
        "secret.corp.example.com",
    );
    for part in [
        "Engagement \"acme-2026\" scope",
        "In scope (2): example.com, \\*.corp.example.com",
        "Out of scope: secret.corp.example.com",
        "Red enforces this scope on every tool call.",
    ] {
        assert!(preview.contains(part), "{part} in {preview}");
    }
    assert!(!preview.contains("Dropped"));
    assert!(review("*. example.com", "").contains("Dropped (1): \\*."));
}

#[test]
fn a_started_engagement_opens_without_questions() {
    let home = tempfile::tempdir().unwrap();
    let root = engagement_dir(home.path(), "locked");
    write_roe(&root, APPROVED);
    mark_started(&root).unwrap();
    let mut console = LineConsole::new(Vec::new());
    let mut wizard = Wizard {
        home: home.path(),
        inventory: &Store::default(),
        discovery: &DiscoveryConfig::default(),
        console: &mut console,
    };
    let slug = "locked".to_owned();
    let choice = open(&mut wizard, &PickerItem::InProgress { slug }).unwrap();
    assert_eq!(choice.target, "example.com");
    assert!(console.output.is_empty());
}
