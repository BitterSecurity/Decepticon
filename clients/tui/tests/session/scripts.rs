//! The sessions.

use rustix::process::Signal;

use crate::play::Step::{Busy, Command, Exit, Gone, Keys, Line, Resize, Screen, See, Terminate};
use crate::play::{Script, check};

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
