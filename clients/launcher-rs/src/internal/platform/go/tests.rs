use std::io;
use std::path::Path;
use std::time::{Duration, Instant};

use super::*;

#[cfg(unix)]
#[test]
fn file_errors_read_like_go() {
    let err = read_file("/no/such/file").unwrap_err();
    assert_eq!(
        err.to_string(),
        "open /no/such/file: no such file or directory"
    );
    assert!(err.is_not_found());
    let wrapped = err.wrap("open env file");
    assert_eq!(
        wrapped.to_string(),
        "open env file: open /no/such/file: no such file or directory"
    );
    assert!(wrapped.is_not_found());
    let denied = io::Error::from_raw_os_error(13);
    assert_eq!(
        Error::file("mkdir", Path::new("/x"), &denied).to_string(),
        "mkdir /x: permission denied"
    );
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("missing");
    let err = create_temp(&missing, ".env.tmp-*").unwrap_err();
    assert!(err.is_not_found());
    assert!(
        err.to_string().ends_with(": no such file or directory"),
        "{err}"
    );
}

#[test]
fn quote_escapes_like_go() {
    assert_eq!(quote("a\"b\\c\n\t\x01é✓"), "\"a\\\"b\\\\c\\n\\t\\x01é✓\"");
    assert_eq!(quote("\u{200b}\u{7f}"), "\"\\u200b\\x7f\"");
}

#[test]
fn scan_lines_drops_endings_and_rejects_long_lines() {
    assert_eq!(
        scan_lines(b"a\r\n\nb").unwrap(),
        vec![&b"a"[..], &b""[..], &b"b"[..]]
    );
    assert!(scan_lines(b"").unwrap().is_empty());
    let fits = [vec![b'x'; 65535], b"\n".to_vec()].concat();
    assert_eq!(scan_lines(&fits).unwrap()[0].len(), 65535);
    let err = scan_lines(&vec![b'x'; 65536]).unwrap_err();
    assert_eq!(err.to_string(), "bufio.Scanner: token too long");
}

#[test]
fn contexts_end_by_deadline_or_cancel() {
    let ctx = Context::background();
    assert!(ctx.err().is_none());
    let (child, cancel) = ctx.with_timeout(Duration::from_secs(60)).with_cancel();
    assert!(child.err().is_none());
    cancel.cancel();
    let err = child.sleep(Duration::from_secs(5)).unwrap_err();
    assert_eq!(
        (err.kind(), err.to_string().as_str()),
        (ErrorKind::Canceled, "context canceled")
    );
    let err = ctx.with_timeout(Duration::ZERO).err().unwrap();
    assert_eq!(err.to_string(), "context deadline exceeded");
    let nested = ctx
        .with_timeout(Duration::ZERO)
        .with_timeout(Duration::from_secs(60));
    assert!(nested.err().is_some());
}

#[cfg(unix)]
mod children {
    use super::*;

    fn sh(script: &str) -> Command {
        Command::new("/bin/sh", &["-c", script])
    }

    #[test]
    fn output_and_exit_status() {
        let ctx = Context::background();
        let done = sh("echo out; echo err >&2; exit 3").output(&ctx);
        assert_eq!(done.stdout, b"out\n");
        assert_eq!(done.stderr, b"err\n");
        let err = done.result.unwrap_err();
        assert_eq!(
            (err.to_string().as_str(), err.exit_code()),
            ("exit status 3", Some(3))
        );
        let both = sh("echo 1; echo 2 >&2; echo 3").combined_output(&ctx);
        assert_eq!(both.stdout, b"1\n2\n3\n");
        both.result.unwrap();
        let echoed = Command::new("/bin/cat", &[] as &[&str])
            .stdin_bytes("in")
            .output(&ctx);
        assert_eq!(echoed.stdout, b"in");
        let combined = sh("cat; echo done >&2")
            .stdin_bytes("in\n")
            .combined_output(&ctx);
        assert_eq!(combined.stdout, b"in\ndone\n");
    }

    #[test]
    fn env_replaces_and_last_value_wins() {
        let env = vec!["A=1".to_string(), "A=2".to_string()];
        let done = sh("echo $A:$HOME").env(env).output(&Context::background());
        assert_eq!(done.stdout, b"2:\n");
    }

    #[test]
    fn missing_programs_and_deadlines() {
        let ctx = Context::background();
        let err = Command::new("decepticon-no-such-program", &[] as &[&str])
            .run(&ctx)
            .unwrap_err();
        assert_eq!(
            err.to_string(),
            "exec: \"decepticon-no-such-program\": executable file not found in $PATH"
        );
        let err = Command::new("/no/program", &[] as &[&str])
            .run(&ctx)
            .unwrap_err();
        assert_eq!(
            err.to_string(),
            "fork/exec /no/program: no such file or directory"
        );
        let started = Instant::now();
        let ctx = ctx.with_timeout(Duration::from_millis(50));
        let err = Command::new("/bin/sleep", &["5"]).run(&ctx).unwrap_err();
        assert_eq!(err.to_string(), "signal: killed");
        assert!(started.elapsed() < Duration::from_secs(2));
        let err = sh("true").run(&ctx).unwrap_err();
        assert_eq!(err.to_string(), "context deadline exceeded");
    }
}

#[cfg(unix)]
#[test]
fn join_cleans_like_filepath() {
    let cases: [(&[&str], &str); 7] = [
        (&["/a//b/", "../c"], "/a/c"),
        (&["a", "/b"], "a/b"),
        (&["", "x"], "x"),
        (&["", ""], ""),
        (&["/", ".."], "/"),
        (&["../..", "a/.."], "../.."),
        (&["a", ".."], "."),
    ];
    for (parts, want) in cases {
        assert_eq!(join(parts), Path::new(want), "{parts:?}");
    }
}

#[test]
fn mkdir_all_names_the_part_that_failed() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("file");
    std::fs::write(&file, "").unwrap();
    let err = mkdir_all(file.join("a/b"), 0o755).unwrap_err();
    let want = format!("mkdir {}: not a directory", file.display());
    assert_eq!(err.to_string(), want);

    let nested = dir.path().join("x/y/z");
    mkdir_all(&nested, 0o755).unwrap();
    mkdir_all(&nested, 0o755).unwrap();
    assert!(nested.is_dir());
}
