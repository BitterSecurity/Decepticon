use std::cell::RefCell;
use std::path::PathBuf;

use super::*;
use crate::internal::platform::go::Error;
use crate::internal::platform::testenv::{TestEnv, write_script};

/// Answers as told and records what happened.
struct Stub {
    interactive: bool,
    gh_ready: bool,
    status: StarStatus,
    answer: bool,
    fails: bool,
    calls: RefCell<Vec<&'static str>>,
    question: RefCell<String>,
}

fn stub() -> Stub {
    Stub {
        interactive: true,
        gh_ready: true,
        status: StarStatus::NotStarred,
        answer: true,
        fails: false,
        calls: RefCell::new(Vec::new()),
        question: RefCell::new(String::new()),
    }
}

impl Stub {
    fn call(&self, name: &'static str) -> Result<()> {
        self.calls.borrow_mut().push(name);
        if self.fails {
            return Err(Error::new("no"));
        }
        Ok(())
    }

    /// The calls that the prompt made, and whether it recorded an answer.
    fn run(&self) -> (Vec<&'static str>, bool) {
        let mut env = TestEnv::lock();
        let home = tempfile::tempdir().unwrap();
        env.set("DECEPTICON_HOME", home.path());
        prompt(self);
        let acked = home.path().join(ACK_FILE_NAME).exists();
        (self.calls.take(), acked)
    }
}

impl Host for Stub {
    fn is_interactive(&self) -> bool {
        self.interactive
    }

    fn confirm(&self, question: &Question<'_>) -> bool {
        self.calls.borrow_mut().push("confirm");
        let texts = [
            question.title,
            question.description,
            question.affirmative,
            question.negative,
        ];
        self.question.replace(texts.join("|"));
        self.answer
    }

    fn gh_ready(&self) -> bool {
        self.gh_ready
    }

    fn star_status(&self) -> StarStatus {
        assert!(self.gh_ready, "asked gh although it is not ready");
        self.status
    }

    fn star_via_gh(&self) -> Result<()> {
        self.call("star")
    }

    fn open_browser(&self) -> Result<()> {
        self.call("open")
    }
}

#[test]
fn an_earlier_answer_stops_the_prompt() {
    let mut env = TestEnv::lock();
    let home = tempfile::tempdir().unwrap();
    env.set("DECEPTICON_HOME", home.path());
    std::fs::write(home.path().join(ACK_FILE_NAME), "").unwrap();
    let stub = stub();
    prompt(&stub);
    assert!(stub.calls.take().is_empty());
}

#[test]
fn without_a_terminal_nothing_is_recorded() {
    let stub = Stub {
        interactive: false,
        ..stub()
    };
    assert_eq!(stub.run(), (vec![], false));
}

#[test]
fn an_existing_star_is_recorded_silently() {
    let stub = Stub {
        status: StarStatus::Starred,
        ..stub()
    };
    assert_eq!(stub.run(), (vec![], true));
}

#[test]
fn yes_stars_in_place() {
    let stub = stub();
    assert_eq!(stub.run(), (vec!["confirm", "star"], true));
    let want = "★ Star Decepticon on GitHub?|Detected gh CLI — we can star the repo in-place.\nhttps://github.com/BitterSecurity/Decepticon|Yes, star now|Skip";
    assert_eq!(stub.question.take(), want);
}

#[test]
fn skip_is_final() {
    for gh_ready in [true, false] {
        let stub = Stub {
            gh_ready,
            answer: false,
            ..stub()
        };
        assert_eq!(stub.run(), (vec!["confirm"], true));
    }
}

#[test]
fn a_failed_star_opens_the_browser() {
    let stub = Stub {
        fails: true,
        ..stub()
    };
    assert_eq!(stub.run(), (vec!["confirm", "star", "open"], true));
}

#[test]
fn without_a_usable_gh_the_browser_opens() {
    for (gh_ready, fails) in [(true, false), (false, false), (false, true)] {
        let stub = Stub {
            gh_ready,
            fails,
            status: StarStatus::Unknown,
            ..stub()
        };
        assert_eq!(stub.run(), (vec!["confirm", "open"], true));
        let want = "★ Star Decepticon on GitHub?|Opens https://github.com/BitterSecurity/Decepticon in your browser.|Yes, open|Skip";
        assert_eq!(stub.question.take(), want);
    }
}

/// A directory that is the whole `PATH` and has one program, which records its
/// arguments.
fn program(env: &mut TestEnv, name: &str, body: &str) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("log");
    let script = format!("#!/bin/sh\necho \"$*\" >> '{}'\n{body}\n", log.display());
    write_script(dir.path(), name, &script);
    env.set("PATH", dir.path());
    (dir, log)
}

#[test]
fn gh_calls_and_their_results() {
    let mut env = TestEnv::lock();
    for (code, ok, status) in [
        (0, true, StarStatus::Starred),
        (1, false, StarStatus::NotStarred),
        (4, false, StarStatus::Unknown),
    ] {
        let (_dir, log) = program(&mut env, "gh", &format!("exit {code}"));
        assert_eq!(gh::ready(), ok);
        assert_eq!(gh::star_status(), status);
        assert_eq!(gh::star().is_ok(), ok);
        let want = "auth status --hostname github.com\n\
            api /user/starred/BitterSecurity/Decepticon --silent\n\
            api -X PUT /user/starred/BitterSecurity/Decepticon --silent\n";
        assert_eq!(std::fs::read_to_string(log).unwrap(), want);
    }
    let empty = tempfile::tempdir().unwrap();
    env.set("PATH", empty.path());
    assert!(!gh::ready());
    assert_eq!(gh::star_status(), StarStatus::Unknown);
}

#[test]
fn a_hanging_gh_is_unknown() {
    let mut env = TestEnv::lock();
    let (_dir, _log) = program(&mut env, "gh", "exec /bin/sleep 30");
    let start = std::time::Instant::now();
    assert_eq!(gh::star_status(), StarStatus::Unknown);
    assert!(start.elapsed().as_secs() < 10);
}

#[test]
fn the_browser_gets_the_repository() {
    let mut env = TestEnv::lock();
    let name = browser::opener().0;
    let (_dir, log) = program(&mut env, name, "");
    browser::open_repo().unwrap();
    let written = || std::fs::read_to_string(&log).unwrap_or_default();
    for _ in 0..200 {
        if written().ends_with('\n') {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(written().ends_with("https://github.com/BitterSecurity/Decepticon\n"));
    let empty = tempfile::tempdir().unwrap();
    env.set("PATH", empty.path());
    assert!(browser::open_repo().is_err());
}
