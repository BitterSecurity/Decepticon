use std::fs::File;
use std::os::fd::{AsFd, OwnedFd};
use std::time::{Duration, Instant};

use rustix::fs::{Mode, OFlags, open};
use rustix::pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt};
use rustix::termios::tcgetattr;

use super::*;
use crate::internal::ui::tests::golden;

#[test]
fn colours_are_judged_as_in_go() {
    let cases: Vec<(String, bool)> = golden("background.json");
    assert!(cases.len() > 20);
    for (text, dark) in cases {
        assert_eq!(is_dark_color(&text), dark, "{text}");
    }
}

/// A terminal, and the program that shows it.
fn terminal() -> (OwnedFd, OwnedFd) {
    let shown = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY).unwrap();
    grantpt(&shown).unwrap();
    unlockpt(&shown).unwrap();
    let name = ptsname(&shown, Vec::new()).unwrap();
    let inner = open(name, OFlags::RDWR | OFlags::NOCTTY, Mode::empty()).unwrap();
    (shown, inner)
}

/// Asks a terminal that answers with these pieces.
fn asked(pieces: &'static [&'static [u8]]) -> bool {
    use std::io::{Read, Write};

    let (shown, inner) = terminal();
    let earlier = tcgetattr(&inner).unwrap();
    let mut shown = File::from(shown);
    let answering = std::thread::spawn(move || {
        let mut question = [0; QUERY.len()];
        shown.read_exact(&mut question).unwrap();
        assert_eq!(question, *QUERY);
        for piece in pieces {
            shown.write_all(piece).unwrap();
            std::thread::sleep(Duration::from_millis(20));
        }
        shown
    });
    let dark = query::is_dark(&inner, &inner, Duration::from_secs(20));
    let shown = answering.join().unwrap();
    let later = tcgetattr(&inner).unwrap();
    assert_eq!(later.local_modes, earlier.local_modes);
    assert_eq!(later.output_modes, earlier.output_modes);
    drop(shown);
    dark
}

#[test]
fn the_terminal_tells_its_background() {
    const ATTRIBUTES: &[u8] = b"\x1b[?62;22c";
    assert!(asked(&[b"\x1b]11;rgb:1010/1010/1010\x1b\\", ATTRIBUTES]));
    assert!(!asked(&[b"\x1b]11;rgb:ffff/ffff/ffff\x07", ATTRIBUTES]));
    // In pieces, and after a key that the user has pressed.
    assert!(!asked(&[
        b"x\x1b]11;rgb:ff",
        b"ff/ffff/ffff\x1b",
        b"\\\x1b[?6",
        b"c"
    ]));
    // Knows no colours, or gives something else.
    assert!(asked(&[ATTRIBUTES]));
    assert!(asked(&[b"\x1b]11;white\x07", ATTRIBUTES]));
    assert!(!asked(&[b"\x1b]11;1;2\x07\x1b]11;#fff\x07", ATTRIBUTES]));
}

#[test]
fn a_silent_terminal_is_dark_after_a_while() {
    let (_shown, inner) = terminal();
    let start = Instant::now();
    assert!(query::is_dark(&inner, &inner, Duration::from_millis(50)));
    // Both files were tried.
    assert!(start.elapsed() >= Duration::from_millis(100));
}

#[test]
fn a_file_that_cannot_answer_leaves_it_to_the_other() {
    use std::io::{Read, Write};

    let (shown, inner) = terminal();
    let nothing = File::open("/dev/null").unwrap();
    let mut shown = File::from(shown);
    let answering = std::thread::spawn(move || {
        let mut question = [0; QUERY.len()];
        shown.read_exact(&mut question).unwrap();
        shown.write_all(b"\x1b]11;#ffffff\x07\x1b[?1c").unwrap();
        shown
    });
    let dark = query::is_dark(&nothing, &inner.as_fd(), Duration::from_secs(20));
    assert!(!dark);
    drop(answering.join().unwrap());
}

#[test]
fn endless_input_is_not_kept() {
    let mut reply = Reply::default();
    for _ in 0..1000 {
        assert_eq!(reply.add(&[b'x'; 256]), None);
        assert!(reply.0.len() <= REPLY_LIMIT);
    }
    assert_eq!(reply.add(b"\x1b]11;#ffffff\x07\x1b[?1c"), Some(false));
}
