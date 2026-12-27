use std::collections::BTreeMap;
use std::io::Write;

use serde::Deserialize;

use super::{golden, golden_path};
use crate::internal::platform::testenv::TestEnv;
use crate::internal::ui::ansi::Color;
use crate::internal::ui::profile::{Environ, Profile};
use crate::internal::ui::{self, NeutralWriter};

#[derive(Deserialize)]
struct Detected {
    #[serde(rename = "Env")]
    env: Vec<String>,
    #[serde(rename = "Profile")]
    profile: String,
}

#[derive(Deserialize)]
struct ProfileCases {
    text: String,
    steps: Vec<u8>,
    converted: BTreeMap<String, String>,
    detected: Vec<Detected>,
}

fn profile(name: &str) -> Profile {
    match name {
        "NoTTY" => Profile::NoTty,
        "Ascii" => Profile::Ascii,
        "ANSI" => Profile::Ansi,
        "ANSI256" => Profile::Ansi256,
        "TrueColor" => Profile::TrueColor,
        other => panic!("no profile {other}"),
    }
}

#[test]
fn output_is_reduced_to_the_profile_as_in_go() {
    let cases: ProfileCases = golden("profile.json");
    for (name, want) in &cases.converted {
        let got = profile(name).apply(cases.text.as_bytes());
        assert_eq!(&String::from_utf8(got).unwrap(), want, "{name}");
    }
    let mut palette = String::new();
    for &r in &cases.steps {
        for &g in &cases.steps {
            for &b in &cases.steps {
                let Color::Indexed(index) = Color::Rgb(r, g, b).to_256() else {
                    panic!("not a palette colour");
                };
                palette.push_str(&format!("{index:02x}"));
            }
            palette.push('\n');
        }
    }
    let want = std::fs::read_to_string(golden_path("palette.txt")).unwrap();
    assert_eq!(palette, want);
}

#[test]
fn profile_is_detected_as_in_go() {
    let mut env = TestEnv::lock();
    env.set("TERMINFO", golden_path("terminfo"));
    let cases: ProfileCases = golden("profile.json");
    for case in &cases.detected {
        assert_eq!(
            Profile::detect(false, &Environ::new(&case.env)),
            profile(&case.profile),
            "{:?}",
            case.env
        );
    }
}

#[test]
fn a_surrounding_tmux_decides_about_true_colour() {
    let mut env = TestEnv::lock();
    let bin = tempfile::tempdir().unwrap();
    env.set("PATH", bin.path());
    let environ = ["TERM=zz-none", "TMUX=/tmp/x,1,0"].map(String::from);
    let detect = || Profile::detect(true, &Environ::new(&environ));
    assert_eq!(detect(), Profile::Ansi256);
    #[cfg(unix)]
    for (line, want) in [
        ("RGB: (flag) true", Profile::TrueColor),
        ("RGB: [missing]", Profile::Ansi256),
    ] {
        let script = format!("#!/bin/sh\n[ \"$1\" = info ] && echo '{line}'\n");
        crate::internal::platform::testenv::write_script(bin.path(), "tmux", &script);
        assert_eq!(detect(), want);
    }
}

#[test]
fn messages_and_banner_match_go() {
    let want: BTreeMap<String, String> = golden("messages.json");
    assert_eq!(ui::banner_for(165), want["full"]);
    assert_eq!(ui::banner_for(164), want["logo"]);
    assert_eq!(ui::banner_for(60), want["logo"]);
    assert_eq!(ui::banner_for(59), want["text"]);

    let mut env = TestEnv::lock();
    for name in ["TMUX", "COLORTERM", "NO_COLOR", "WT_SESSION"] {
        env.unset(name);
    }
    env.set("CLICOLOR_FORCE", "1");
    let styles = [
        &ui::RED,
        &ui::GREEN,
        &ui::YELLOW,
        &ui::CYAN,
        &ui::DIM,
        &ui::TEXT,
        &ui::BOLD,
        &ui::BANNER_BOLD,
    ];
    for term in ["xterm-kitty", "xterm-256color", "xterm", "dumb"] {
        env.set("TERM", term);
        let mut out = Vec::new();
        let mut writer = NeutralWriter::new(&mut out);
        for style in styles {
            writeln!(writer, "{}", style.render("✓ message")).unwrap();
        }
        assert_eq!(writer.write(b"raw\tout\r\n\xff\xe2\x9c").unwrap(), 12);
        let got: String = out.utf8_chunks().fold(String::new(), |mut text, chunk| {
            text.push_str(chunk.valid());
            text.push_str(if chunk.invalid().is_empty() { "" } else { "?" });
            text
        });
        assert_eq!(got.replace("??", "?"), want[&format!("bytes-{term}")]);
    }
}

#[test]
fn human_output_preserves_newlines_without_color_or_padding() {
    let mut env = TestEnv::lock();
    env.set("NO_COLOR", "1").unset("TTY_FORCE");
    let mut out = Vec::new();
    let mut writer = NeutralWriter::new(&mut out);
    for chunk in ["first\nsecond\n", "third", "\n"] {
        assert_eq!(writer.write(chunk.as_bytes()).unwrap(), chunk.len());
    }
    assert_eq!(out, b"first\nsecond\nthird\n");
}
