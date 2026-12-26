//! Editing behavior of the prompt.

use std::rc::Rc;

use decepticon_tui::composer::keys::Press;
use decepticon_tui::composer::storage::{Memory, composer_path, load};
use decepticon_tui::composer::{Action, Composer};
use decepticon_tui::env::Env;
use decepticon_tui::host::Host;
use decepticon_tui::terminal::Key;
use decepticon_tui::ui::{Level, draw};

struct Prompt {
    composer: Composer,
    host: Rc<Host>,
    submitted: Vec<String>,
    raw: String,
    _root: tempfile::TempDir,
}

fn prompt() -> Prompt {
    let root = tempfile::tempdir().expect("directory");
    let state = root.path().to_str().expect("path").to_owned();
    let env = Env::from_pairs([("DECEPTICON_STATE_DIR".to_owned(), state)]);
    let host = Host::new(env).expect("host");
    Prompt {
        composer: Composer::new(host.clone(), "test"),
        host,
        submitted: Vec::new(),
        raw: String::new(),
        _root: root,
    }
}

impl Prompt {
    fn press(&mut self, input: &str, set: fn(&mut Key)) -> &mut Self {
        let mut key = Key::default();
        set(&mut key);
        let raw = std::mem::take(&mut self.raw);
        if let Some(Action::Submit(text)) = self.composer.key(Press {
            input,
            key,
            raw: &raw,
        }) {
            self.submitted.push(text);
        }
        self
    }

    fn text(&mut self, input: &str) -> &mut Self {
        self.press(input, |_| {})
    }

    fn enter(&mut self) -> &mut Self {
        self.press("", |key| key.enter = true)
    }

    fn shown(&self) -> String {
        let lines = draw(self.composer.node(80, None), 80, Level::None).lines();
        let lines = lines
            .iter()
            .map(|line| line.trim_matches(['│', ' ']).trim_end());
        lines.collect::<Vec<_>>().join("\n")
    }

    fn draft(&self) -> &str {
        self.composer.draft.text()
    }

    fn saved(self) -> Memory {
        drop(self.composer);
        load(&composer_path(&self.host.env, "test")).expect("saved")
    }
}

#[test]
fn uses_the_latest_slash_selection() {
    let mut prompt = prompt();
    prompt.text("/m").press("", |key| key.down = true);
    prompt.press("", |key| key.tab = true);
    assert_eq!(prompt.draft(), "/mode ");
}

#[test]
fn keeps_a_rapid_history_search_query_intact() {
    let mut prompt = prompt();
    prompt.text("one").enter().text("two").enter().text("draft");
    prompt.press("r", |key| key.ctrl = true);
    prompt.text("t").text("w").enter();
    assert_eq!(prompt.draft(), "two");
}

#[test]
fn deletes_when_backspace_arrives_with_text() {
    for erase in ["\u{7f}", "\u{8}"] {
        let mut prompt = prompt();
        prompt.text(&format!("한글👩‍💻{erase}끝"));
        assert_eq!(prompt.draft(), "한글끝");
    }
}

#[test]
fn walks_through_command_history_and_back_to_the_draft() {
    let mut prompt = prompt();
    prompt.text("/help").enter().text("/model clear").enter();
    prompt.text("unfinished draft");
    for _ in 0..2 {
        prompt.press("", |key| key.up = true);
    }
    assert_eq!(prompt.draft(), "/help");
    for _ in 0..2 {
        prompt.press("", |key| key.down = true);
    }
    assert_eq!(prompt.draft(), "unfinished draft");
}

#[test]
fn inserts_a_newline_without_submitting() {
    let none: fn(&mut Key) = |_| {};
    let shift_enter: fn(&mut Key) = |key| (key.enter, key.shift) = (true, true);
    let enter: fn(&mut Key) = |key| key.enter = true;
    for (text, raw, input, key) in [
        ("first", "", "", shift_enter),
        ("first", "\u{1b}[27;2;13~", "[27;2;13~", none),
        ("first\\", "", "", enter),
    ] {
        let mut prompt = prompt();
        prompt.text(text).raw = raw.into();
        prompt.press(input, key).text("second");
        assert_eq!(prompt.draft(), "first\nsecond");
        assert!(prompt.submitted.is_empty());
        assert!(prompt.shown().contains("› first\nsecond"));
    }
}

#[test]
fn uses_word_boundaries() {
    type Case = (&'static str, fn(&mut Key), &'static str);
    let cases: [Case; 4] = [
        ("", |key| (key.left, key.ctrl) = (true, true), "src/foo.Xts"),
        ("b", |key| key.meta = true, "src/foo.Xts"),
        (
            "",
            |key| (key.backspace, key.meta) = (true, true),
            "src/foo.X",
        ),
        (
            "",
            |key| (key.backspace, key.ctrl) = (true, true),
            "src/foo.X",
        ),
    ];
    for (input, key, expected) in cases {
        let mut prompt = prompt();
        prompt.text("src/foo.ts").press(input, key).text("X");
        assert_eq!(prompt.draft(), expected);
    }
}

#[test]
fn restores_killed_text() {
    let mut prompt = prompt();
    prompt
        .text("first second")
        .press("w", |key| key.ctrl = true);
    assert_eq!(prompt.draft(), "first ");
    prompt.press("y", |key| key.ctrl = true);
    assert_eq!(prompt.draft(), "first second");
}

#[test]
fn undoes_a_deletion_and_restores_its_cursor() {
    let none: fn(&mut Key) = |_| {};
    let ctrl: fn(&mut Key) = |key| key.ctrl = true;
    for (input, key) in [("_", ctrl), ("\u{1f}", none)] {
        let mut prompt = prompt();
        prompt.text("abc").press("", |key| key.left = true);
        prompt.press("", |key| key.backspace = true);
        prompt.press(input, key).text("X");
        assert_eq!(prompt.draft(), "abXc");
    }
}

#[test]
fn opens_and_closes_the_shortcut_help() {
    let mut prompt = prompt();
    assert!(prompt.text("?").shown().contains("Keyboard shortcuts"));
    prompt.press("", |key| key.escape = true).text("why?");
    assert_eq!(prompt.draft(), "why?");
    assert!(!prompt.shown().contains("Keyboard shortcuts"));
}

#[test]
fn keeps_question_marks_in_a_history_query() {
    let mut prompt = prompt();
    prompt.press("r", |key| key.ctrl = true).text("?");
    assert!(prompt.shown().contains("History search: ?"));
    assert!(!prompt.shown().contains("Keyboard shortcuts"));
}

#[test]
fn preserves_text_that_looks_like_a_key_sequence() {
    let mut prompt = prompt();
    prompt.raw = "[27;2;13~".into();
    prompt.text("[27;2;13~");
    assert_eq!(prompt.draft(), "[27;2;13~");
}

#[test]
fn removes_terminal_controls_from_pasted_text() {
    let mut prompt = prompt();
    prompt.text("[200~").text("plain\u{1b}[<0;12;6Mtext");
    prompt.text("[201~");
    assert_eq!(prompt.draft(), "plaintext");
}

#[test]
fn does_not_restore_a_submitted_command_after_its_picker_opened() {
    let mut prompt = prompt();
    prompt.composer.draft.replace("/mode".into());
    prompt.composer.draft.remember("/mode");
    let expected = Memory {
        draft: String::new(),
        history: vec!["/mode".into()],
    };
    assert_eq!(prompt.saved(), expected);
}

#[test]
fn preserves_the_latest_unsent_draft() {
    let mut prompt = prompt();
    prompt.composer.draft.replace("보존할 초안".into());
    assert_eq!(prompt.saved().draft, "보존할 초안");
}

#[test]
fn applies_rapid_edits_to_the_latest_draft() {
    let mut prompt = prompt();
    let draft = &mut prompt.composer.draft;
    draft.replace("abc".into());
    draft.move_to(2);
    draft.cut(2, 3);
    assert_eq!((draft.text(), draft.cursor()), ("ab", 2));
}

#[tokio::test(start_paused = true)]
async fn saves_a_draft_shortly_after_the_last_change() {
    let mut prompt = prompt();
    prompt.text("unsent");
    let path = composer_path(&prompt.host.env, "test");
    let due = prompt.composer.deadline().expect("deadline");
    assert_eq!(
        due - tokio::time::Instant::now(),
        std::time::Duration::from_millis(200)
    );
    assert!(!path.exists());
    prompt.composer.tick(due);
    assert_eq!(load(&path).expect("saved").draft, "unsent");
    assert_eq!(prompt.composer.deadline(), None);
}

#[test]
fn keeps_200_history_entries_and_100_edits() {
    let mut prompt = prompt();
    for index in 0..205 {
        prompt.text(&format!("message {index}")).enter();
    }
    for index in 0..105 {
        prompt.text(&(index % 10).to_string());
    }
    for _ in 0..200 {
        prompt.press("_", |key| key.ctrl = true);
    }
    assert_eq!(prompt.draft(), "01234");
    let history = prompt.saved().history;
    assert_eq!((history.len(), history[0].as_str()), (200, "message 5"));
}
