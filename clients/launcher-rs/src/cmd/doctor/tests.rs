use super::*;
use crate::internal::platform::testenv::TestEnv;
use crate::internal::platform::testserver::{reply, serve};

fn refusal(flags: &[&str]) -> String {
    let root = command();
    match run(&Invocation::of(&root, flags)) {
        Err(Failure::Error(err)) => err.to_string(),
        other => panic!("{flags:?}: {other:?}"),
    }
}

#[test]
fn a_wrong_selection_is_refused_before_any_probe() {
    let long = "a".repeat(65);
    for value in [
        "../escape",
        "ab",
        "-abc",
        "abc-",
        "Abc",
        "a_b",
        "abc\n",
        &long,
    ] {
        for flags in [
            &["--engagement", value][..],
            &["--deep", "--engagement", value],
        ] {
            assert_eq!(refusal(flags), "invalid engagement slug", "{value:?}");
        }
    }
    let needs_deep = "--engagement requires --deep";
    for value in ["valid-name", "a-b", &long[1..]] {
        assert_eq!(refusal(&["--engagement", value]), needs_deep);
    }
    let conflict = "--share cannot be combined with --deep or --engagement";
    assert_eq!(refusal(&["--share", "--deep"]), conflict);
    assert_eq!(refusal(&["--share", "--engagement", "ab"]), conflict);
}

#[test]
fn only_a_successful_answer_is_healthy() {
    let _env = TestEnv::lock();
    let client = HttpClient::new(PROBE_TIMEOUT).without_redirects();
    let ctx = Context::background();
    for (status, healthy) in [
        (200, true),
        (204, true),
        (302, false),
        (401, false),
        (503, false),
    ] {
        let base = serve(move |_| reply(status, ""));
        assert_eq!(
            answers_with_success(&ctx, &client, &base),
            healthy,
            "{status}"
        );
    }
    let base = serve(|_| reply(200, ""));
    let (cancelled, cancel) = ctx.with_cancel();
    cancel.cancel();
    assert!(!answers_with_success(&cancelled, &client, &base));
}

#[test]
fn an_optional_failure_does_not_fail_the_report() {
    let mut report = DoctorReport::default();
    report.require("first", true, "fine", "unused");
    report.note("second", false, "a & b", "try <this>");
    assert!(report.ok);
    let shown = "first: ok — fine\nsecond: optional — a & b\n  Recovery: try <this>\n";
    assert_eq!(text(&report), shown);
    report.require("third", false, "gone", "");
    assert!(!report.ok);
    assert_eq!(text(&report), format!("{shown}third: failed — gone\n"));
    assert_eq!(
        marshal(&report).unwrap(),
        r#"{"ok":false,"checks":[{"name":"first","required":true,"ok":true,"detail":"fine"},{"name":"second","required":false,"ok":false,"detail":"a \u0026 b","recovery":"try \u003cthis\u003e"},{"name":"third","required":true,"ok":false,"detail":"gone"}]}"#
    );
}
