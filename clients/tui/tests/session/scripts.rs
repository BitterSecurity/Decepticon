//! The sessions.

use regex::Regex;
use rustix::process::Signal;
use serde_json::json;

use crate::play::Step::{Busy, Command, Exit, Gone, Keys, Line, Resize, Screen, See, Terminate};
use crate::play::{Script, check, play};

const INLINE: (&str, &str) = ("DECEPTICON_TUI", "inline");
const DOWN: &str = "\x1b[B";

#[test]
fn whole_session_in_fullscreen() {
    check(&Script {
        name: "fullscreen",
        size: (90, 26),
        args: &[],
        env: &[],
        steps: &[
            See("shortcuts"),
            Screen("start"),
            Line("scan"),
            See("esc: cancel"),
            Screen("question"),
            Keys(DOWN),
            See("▸ 2. beta"),
            Keys("\r"),
            See("port 80"),
            Screen("answered"),
            Line("hold"),
            See("Working on it"),
            Busy("running"),
            Line("later"),
            See("Queued: later"),
            Busy("queued"),
            Keys("\x03"),
            Busy("cancelled"),
            Command("/tui x"),
            See("Terminal: fullscreen"),
            Screen("command"),
            Keys("\x0f"),
            See("Transcript"),
            Screen("transcript"),
            Keys("\x1b"),
            Gone("Transcript"),
            Keys("\x03"),
            Screen("ended"),
            Keys("draft"),
            See("› draft"),
            Keys("\x03"),
            Gone("› draft"),
            Keys("\x03"),
            Exit(0),
        ],
    });
}

#[test]
fn whole_session_inline() {
    check(&Script {
        name: "inline",
        size: (90, 40),
        args: &[],
        env: &[INLINE],
        steps: &[
            See("shortcuts"),
            Screen("start"),
            Line("scan"),
            See("esc: cancel"),
            Screen("question"),
            Keys("\x1b"),
            Screen("discarded"),
            Command("/answer"),
            See("esc: cancel"),
            Keys(DOWN),
            See("▸ 2. beta"),
            Keys("\r"),
            See("port 80"),
            Screen("answered"),
            Line("delegate"),
            See("Delegation finished"),
            Screen("delegated"),
            Line("hold"),
            See("Working on it"),
            Busy("running"),
            Keys("\x03"),
            Busy("cancelled"),
            Line("fail"),
            See("overloaded"),
            Screen("failed"),
            Keys("\x0f"),
            Screen("transcript"),
            Keys("\x1b"),
            Screen("back"),
            Keys("/quit"),
            Screen("typed"),
            Keys("\r"),
            Exit(0),
        ],
    });
}

#[test]
fn switches_modes_and_sizes() {
    check(&Script {
        name: "modes",
        size: (80, 24),
        args: &[],
        env: &[("DECEPTICON_INITIAL_MESSAGE", "hello")],
        steps: &[
            See("You said"),
            Screen("start"),
            Command("/tui inline"),
            Screen("inline"),
            Resize(60, 24),
            Screen("narrow"),
            Resize(100, 30),
            Screen("wide"),
            Line("long"),
            See("line 60"),
            Screen("long"),
            Command("/mouse off"),
            Screen("mouse"),
            Command("/tui fullscreen"),
            Screen("fullscreen"),
            Resize(50, 14),
            Screen("small"),
            Keys("\x1b[5~"),
            Screen("scrolled"),
            Terminate(Signal::TERM),
            Exit(143),
        ],
    });
}

#[test]
fn outgrows_the_terminal_inline() {
    check(&Script {
        name: "tall",
        size: (80, 14),
        args: &["--no-alt-screen", "--no-mouse"],
        env: &[],
        steps: &[
            See("shortcuts"),
            Screen("start"),
            Line("scan"),
            See("esc: cancel"),
            Screen("question"),
            Keys("\r"),
            Screen("answered"),
            Keys("/"),
            Screen("menu"),
            Keys("\x15"),
            Screen("cleared"),
            Terminate(Signal::HUP),
            Exit(129),
        ],
    });
}

#[test]
fn restores_a_saved_session() {
    check(&Script {
        name: "resume",
        size: (100, 30),
        args: &["--resume", "thread-1"],
        env: &[],
        steps: &[
            See("shortcuts"),
            Screen("restored"),
            Terminate(Signal::INT),
            Exit(-2),
        ],
    });
}

#[test]
fn opens_the_session_list() {
    check(&Script {
        name: "picker",
        size: (100, 30),
        args: &["-r"],
        env: &[INLINE],
        steps: &[
            See("Earlier"),
            Screen("list"),
            Keys("\r"),
            See("Session restored."),
            Screen("chosen"),
            Keys("\x04"),
            See("again within 800ms"),
            Keys("\x04"),
            Exit(0),
        ],
    });
}

/// The editor gets the terminal, and the full screen comes back after it.
#[test]
fn edits_the_draft_in_an_editor() {
    const EDITOR: &str = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/bin/editor --wait"
    );
    check(&Script {
        name: "editor",
        size: (80, 24),
        args: &[],
        env: &[("EDITOR", EDITOR)],
        steps: &[
            See("shortcuts"),
            Keys("draft"),
            See("› draft"),
            Keys("\x07"),
            See("from the editor"),
            Screen("edited"),
            Terminate(Signal::TERM),
            Exit(143),
        ],
    });
}

/// Not recorded: the original asks before its first frame, and on this machine
/// that frame took longer than the 200 ms it waits for the reply.
#[test]
fn uses_the_kitty_keyboard_protocol_once_the_terminal_replies() {
    if std::env::var("RECORD").is_ok() {
        return;
    }
    let shown = play(&Script {
        name: "kitty",
        size: (80, 24),
        args: &["--no-mouse"],
        env: &[("KITTY_WINDOW_ID", "1")],
        steps: &[
            See("shortcuts"),
            Keys("a"),
            // Shift+Enter
            Keys("\x1b[13;2u"),
            Keys("b"),
            Screen("typed"),
            // Ctrl+C twice
            Keys("\x1b[99;5u"),
            Screen("cleared"),
            Keys("\x1b[99;5u"),
            Exit(0),
        ],
    });
    let typed = shown["typed"]["rows"].to_string();
    let draft = Regex::new(r#""› ","[^"]*","a".*"   ","[^"]*","b""#).expect("pattern");
    assert!(draft.is_match(&typed), "{typed}");
    assert!(!typed.contains("?0u"), "{typed}");
    assert_eq!(shown["typed"]["commands"], json!(["?u", ">1u"]));
    assert_eq!(shown["end"]["commands"], json!(["?u", ">1u", "<u"]));
}

#[test]
fn prints_only_finished_lines_in_ci() {
    check(&Script {
        name: "ci",
        size: (80, 30),
        args: &["--no-alt-screen"],
        env: &[("CI", "true"), ("DECEPTICON_INITIAL_MESSAGE", "hello")],
        steps: &[
            See("You said: hello"),
            Screen("replied"),
            Keys("\x03"),
            Exit(0),
        ],
    });
}

#[test]
fn runs_local_commands() {
    check(&Script {
        name: "commands",
        size: (110, 50),
        args: &[],
        env: &[INLINE],
        steps: &[
            See("shortcuts"),
            Command("/status"),
            See("Leaving the chat"),
            Screen("status"),
            Command("/modle"),
            See("Did you mean"),
            Line("hold"),
            See("Working on it"),
            Line("later"),
            See("Queued: later"),
            Command("/queue edit 1 much later"),
            See("Queued: much later"),
            Command("/queue edit 9 x"),
            See("No queued message"),
            Command("/queue nope"),
            See("Usage: /queue"),
            Command("/sessions"),
            See("Pause or finish"),
            Command("/queue"),
            See("Waiting messages"),
            Busy("queue"),
            Keys("\r"),
            Gone("Waiting messages"),
            Command("/queue"),
            See("No waiting messages."),
            Keys("\x1b"),
            See("Paused."),
            Screen("paused"),
            Command("/doctor"),
            See("decepticon doctor --deep"),
            Screen("doctor"),
            Command("/sessions nope"),
            See("Usage: /sessions"),
            Command("/export notes"),
            See("exported to"),
            Screen("exported"),
            Command("/sessions all"),
            See("Earlier"),
            Screen("sessions"),
            Keys("\x1b"),
            Gone("Earlier"),
            Keys("\x0f"),
            See("TRANSCRIPT"),
            Command("words"),
            See("Use a /command here"),
            Command("/tui x"),
            See("Terminal: inline"),
            Screen("transcript"),
            Terminate(Signal::TERM),
            Exit(143),
        ],
    });
}

/// A hidden question comes back when the next one arrives.
#[test]
fn shows_a_new_question_after_a_hidden_one() {
    check(&Script {
        name: "questions",
        size: (90, 40),
        args: &[],
        env: &[INLINE],
        steps: &[
            See("shortcuts"),
            Line("scan"),
            See("esc: cancel"),
            Keys("\x1b"),
            Gone("esc: cancel"),
            Line("ask"),
            See("esc: cancel"),
            Screen("again"),
            Terminate(Signal::TERM),
            Exit(143),
        ],
    });
}

#[test]
fn follows_the_mouse() {
    check(&Script {
        name: "mouse",
        size: (90, 26),
        args: &[],
        env: &[],
        steps: &[
            See("shortcuts"),
            // The session in the footer, with Shift and without.
            Keys("\x1b[<4;42;25M"),
            Screen("held"),
            Keys("\x1b[<0;42;25M"),
            See("Earlier"),
            Screen("clicked"),
            Keys("\x1b"),
            Gone("Earlier"),
            Line("long"),
            See("line 60"),
            Keys("\x1b[<64;10;10M"),
            See("Reviewing"),
            Screen("scrolled"),
            Keys("\x1b[<0;6;5M"),
            Screen("pressed"),
            Keys("\x1b[<32;14;7M"),
            Screen("dragged"),
            Keys("\x1b[<0;14;7m"),
            See("Copied"),
            Busy("copied"),
            Terminate(Signal::TERM),
            Exit(143),
        ],
    });
}

#[test]
fn shows_the_blue_status_line() {
    check(&Script {
        name: "blue",
        size: (110, 30),
        args: &[],
        env: &[INLINE, ("DECEPTICON_ASSISTANT_ID", "autobot")],
        steps: &[
            See("Blue · unavailable"),
            Screen("start"),
            Command("/alerts"),
            Screen("alerts"),
            Terminate(Signal::TERM),
            Exit(143),
        ],
    });
}
