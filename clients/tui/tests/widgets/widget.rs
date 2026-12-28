//! One prompt, picker or conversation driven by recorded steps.

use std::rc::Rc;

use decepticon_tui::commands::types::{Picker, PickerOption};
use decepticon_tui::components::Look;
use decepticon_tui::composer::keys::Press;
use decepticon_tui::composer::{Action, Composer, storage};
use decepticon_tui::env::Env;
use decepticon_tui::host::Host;
use decepticon_tui::pickers::{CommandPicker, PickerAction, QuestionAction, QuestionPicker};
use decepticon_tui::terminal::keypress::parse_keypress;
use decepticon_tui::terminal::{Input, InputReader, Key, MouseEvent};
use decepticon_tui::ui::ansi::strip;
use decepticon_tui::ui::{BoxNode, Frame, Level, column, draw};
use decepticon_tui::utils::markdown;
use decepticon_tui::viewport::{Screen, Viewport};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::{Cell, CellDiffOption};
use serde_json::{Value, json};

use crate::records::{events, question, text};
use crate::{inputs, list};

enum Widget {
    Prompt(Box<Composer>),
    Command(CommandPicker),
    Question(QuestionPicker),
    Viewport(Box<Viewport>),
}

struct Stage {
    widget: Widget,
    reader: InputReader,
    props: Value,
    columns: usize,
    rows: usize,
    now: i64,
}

fn number(value: &Value) -> usize {
    value.as_u64().expect("number") as usize
}

fn picker(props: &Value) -> CommandPicker {
    let option = |value: &Value| {
        let option = PickerOption::new(text(&value["label"]), text(&value["value"]));
        match value["description"].as_str() {
            Some(description) => option.describe(description),
            None => option,
        }
    };
    CommandPicker::new(Rc::new(Picker {
        title: text(&props["title"]),
        options: list(&props["options"]).iter().map(option).collect(),
        on_select: Rc::new(|_| Box::pin(std::future::ready(Ok(())))),
    }))
}

fn picked(action: PickerAction) -> Vec<Value> {
    let mut actions = vec![json!(["close", null])];
    if let PickerAction::Choose(value) = action {
        actions.push(json!(["select", value]));
    }
    actions
}

fn answered(action: QuestionAction) -> Vec<Value> {
    vec![match action {
        QuestionAction::Answer(value) => json!(["answer", value]),
        QuestionAction::Cancel => json!(["cancel", null]),
    }]
}

impl Stage {
    fn submitted(&self, action: Action) -> Vec<Value> {
        let Action::Submit(text) = action else {
            return Vec::new();
        };
        let waits = self.props["runState"] == "streaming" && !text.starts_with('/');
        vec![json!([if waits { "queue" } else { "submit" }, text])]
    }

    fn key(&mut self, raw: &str) -> Vec<Value> {
        let (input, key): (String, Key) = parse_keypress(raw);
        let rows = self.rows;
        match &mut self.widget {
            Widget::Prompt(prompt) => {
                let input = &input;
                let action = prompt.key(Press { input, key, raw });
                action.map(|action| self.submitted(action))
            }
            Widget::Command(picker) => picker.key(&input, key, rows).map(picked),
            Widget::Question(picker) => picker.key(&input, key).map(answered),
            Widget::Viewport(viewport) => {
                viewport.key(&key);
                None
            }
        }
        .unwrap_or_default()
    }

    fn mouse(&mut self, event: &MouseEvent) -> Vec<Value> {
        match &mut self.widget {
            Widget::Prompt(prompt) => {
                prompt.mouse(event, self.columns);
                None
            }
            Widget::Command(picker) => picker.mouse(event, self.rows).map(picked),
            Widget::Question(picker) => picker.mouse(event, self.rows).map(answered),
            Widget::Viewport(viewport) => {
                let copied = viewport.mouse(event);
                copied.map(|text| vec![json!(["copy", text])])
            }
        }
        .unwrap_or_default()
    }

    fn apply(&mut self, step: &Value) -> Vec<Value> {
        if let Some(props) = step.get("props") {
            self.props = props.clone();
        }
        if let Some(size) = step.get("size") {
            (self.columns, self.rows) = (number(&size[0]), number(&size[1]));
        }
        let sequence = step["key"].as_str().unwrap_or_default();
        let inputs = inputs(&mut self.reader, sequence);
        let react = |input| match input {
            Input::Key(raw) => self.key(&raw),
            Input::Mouse(event) if event.shift || event.ctrl || event.alt => Vec::new(),
            Input::Mouse(event) => self.mouse(&event),
        };
        inputs.into_iter().flat_map(react).collect()
    }

    fn node(&mut self) -> BoxNode {
        let (columns, rows) = (self.columns, self.rows);
        let props = &self.props;
        match &mut self.widget {
            Widget::Prompt(prompt) => {
                let streaming = props["runState"] == "streaming";
                prompt.node(columns, props["queued"].as_str().filter(|_| streaming))
            }
            Widget::Command(picker) => picker.node(rows),
            Widget::Question(picker) => picker.node(columns, rows),
            Widget::Viewport(viewport) => {
                let screen = Screen {
                    look: look(columns, self.now),
                    level: Level::TrueColor,
                    columns,
                    expand_all: props["all"] == true,
                    session: &text(&props["session"]),
                };
                viewport.update(&events(props), &screen);
                column().height(rows).child(viewport.node())
            }
        }
    }

    fn frame(&mut self) -> String {
        let columns = self.columns;
        let mut frame = draw(self.node(), columns, Level::TrueColor);
        if let Widget::Viewport(viewport) = &mut self.widget
            && viewport.measure()
        {
            frame = draw(self.node(), columns, Level::TrueColor);
        }
        let lines = frame.lines();
        // The recording is compared with `lines`, so ratatui must show the same.
        let plain: Vec<String> = lines
            .iter()
            .map(|line| strip(line).trim_end().to_owned())
            .collect();
        assert_eq!(on_test_terminal(&frame), plain.join("\n"));
        lines.join("\n")
    }

    fn is_modal(&self) -> bool {
        matches!(&self.widget, Widget::Prompt(prompt) if prompt.is_modal())
    }
}

/// The text that ratatui puts on a terminal of the frame's size.
fn on_test_terminal(frame: &Frame) -> String {
    let size = |value: usize| u16::try_from(value).expect("size");
    let backend = TestBackend::new(size(frame.width), size(frame.rows.len()));
    let mut terminal = Terminal::new(backend).expect("terminal");
    let shown = terminal
        .draw(|target| target.render_widget(frame, target.area()))
        .expect("frame");
    let cells = shown.buffer.content().chunks(frame.width.max(1));
    let rows = cells.map(|row| {
        let text: String = row
            .iter()
            .filter(|cell| cell.diff_option != CellDiffOption::Skip)
            .map(Cell::symbol)
            .collect();
        text.trim_end().to_owned()
    });
    rows.collect::<Vec<_>>().join("\n")
}

fn look(columns: usize, now: i64) -> Look {
    Look {
        now,
        markdown: markdown::Options {
            columns: Some(columns),
            styles: true,
            headings: true,
            tables: true,
            links: false,
            tmux: false,
        },
        ..Look::default()
    }
}

fn stage(case: &Value, host: &Rc<Host>, now: i64) -> Stage {
    let props = &case["props"];
    Stage {
        widget: match case["widget"].as_str() {
            Some("prompt") => Widget::Prompt(Box::new(Composer::new(host.clone(), "e"))),
            Some("command") => Widget::Command(picker(props)),
            Some("question") => Widget::Question(QuestionPicker::new(question(props))),
            _ => Widget::Viewport(Box::new(Viewport::new())),
        },
        reader: InputReader::default(),
        props: props.clone(),
        columns: number(&case["columns"]),
        rows: number(&case["rows"]),
        now,
    }
}

/// Run every step; the first difference ends the case.
pub fn replay(case: &Value, now: i64) -> Result<(), String> {
    let root = tempfile::tempdir().expect("directory");
    let state = root.path().to_str().expect("path").to_owned();
    let pairs = [("DECEPTICON_STATE_DIR".to_owned(), state)];
    let host = Host::new(Env::from_pairs(pairs)).expect("host");
    let mut stage = stage(case, &host, now);
    let name = case["widget"].as_str().unwrap_or_default();
    let mut history = Vec::new();
    let mut expected = String::new();
    for step in list(&case["steps"]) {
        history.push(step["key"].to_string());
        let actions = stage.apply(step);
        let frame = stage.frame();
        // Only changed frames are recorded.
        if let Some(frame) = step["frame"].as_str() {
            expected = frame.into();
        }
        let same = frame == expected
            && actions == list(&step["actions"])
            && stage.is_modal() == (step["modal"] == true);
        if !same {
            let steps = history.join("\n");
            let (expected, modal) = (Value::from(expected), stage.is_modal());
            return Err(format!(
                "{name} {}x{} {}\n{steps}\n{expected}\n{}\n{} {} {actions:?} {modal}",
                stage.columns,
                stage.rows,
                case["props"],
                Value::from(frame),
                step["actions"],
                step["modal"]
            ));
        }
    }
    drop(stage);
    if name == "prompt" {
        let memory = storage::load(&storage::composer_path(&host.env, "e")).expect("saved");
        let saved = json!({ "draft": memory.draft, "history": memory.history });
        if saved != case["saved"] {
            return Err(format!("{history:?}: saved {saved} not {}", case["saved"]));
        }
    }
    Ok(())
}
