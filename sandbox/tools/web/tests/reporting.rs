use decepticon_sandbox_web::reporting::{
    Attempt, ObservedResponse, ReportProgress, ResponseSnapshot, ResponseUrl, build_result,
    format_summary, give_up, untried_routes, winning_route,
};
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Deserialize)]
struct FixtureFile {
    sparse_attempt_input: Value,
    sparse_attempt_expected: Value,
    cases: Vec<Case>,
}

#[derive(Deserialize)]
struct Case {
    name: String,
    mode: String,
    progress: ReportProgress,
    success: Option<ObservedResponse>,
    expected: Value,
    expected_content: String,
    expected_winning_route: Value,
    expected_summary: String,
    expected_untried: Value,
}

#[test]
fn python_report_fixtures_match() {
    let fixtures: FixtureFile =
        serde_json::from_str(include_str!("fixtures/reporting.json")).expect("source fixture JSON");
    assert_eq!(fixtures.cases.len(), 16);

    let sparse: Attempt = serde_json::from_value(fixtures.sparse_attempt_input.clone()).unwrap();
    assert_eq!(sparse.to_dict(), fixtures.sparse_attempt_expected);
    for required in [
        "phase",
        "executor",
        "url",
        "url_transform",
        "impersonate",
        "referer",
    ] {
        let mut input = fixtures.sparse_attempt_input.clone();
        input.as_object_mut().unwrap().remove(required);
        assert!(
            serde_json::from_value::<Attempt>(input).is_err(),
            "{required} must be present"
        );
    }

    for case in fixtures.cases {
        let progress = case.progress;
        assert_eq!(
            format_summary(
                &progress.trace,
                progress.profile_used.as_deref(),
                &progress.stop_reason
            ),
            case.expected_summary,
            "{}: summary",
            case.name
        );
        let (routes, needs_browser) =
            untried_routes(&progress.stop_reason, progress.grid_exhausted);
        assert_eq!(
            json!([routes, needs_browser]),
            case.expected_untried,
            "{}: untried routes",
            case.name
        );

        let result = match case.mode.as_str() {
            "success" => {
                let observation = case.success.expect("success observation");
                build_result(&observation, progress)
            }
            "failure" => give_up(progress),
            mode => panic!("unknown fixture mode: {mode}"),
        };
        assert_eq!(
            result.content, case.expected_content,
            "{}: content",
            case.name
        );
        assert_eq!(result.to_dict(), case.expected, "{}: dictionary", case.name);
        assert_eq!(
            serde_json::to_value(winning_route(&result)).expect("route JSON"),
            case.expected_winning_route,
            "{}: winning route",
            case.name
        );
        assert_eq!(
            result.trace.first().map(Attempt::to_dict),
            case.expected
                .get("trace")
                .and_then(Value::as_array)
                .and_then(|trace| trace.first())
                .cloned(),
            "{}: attempt dictionary",
            case.name
        );
    }
}

#[test]
fn missing_response_attributes_use_attempt_url_and_empty_content() {
    let attempt: Attempt = serde_json::from_value(json!({
        "phase": "grid", "executor": "curl_cffi", "url": "https://example.test/",
        "url_transform": "original", "impersonate": null, "referer": "",
        "status": 200, "body_size": 0, "verdict": "weak_ok", "reasons": [],
        "elapsed_s": 0.0, "error": null
    }))
    .unwrap();
    let progress = ReportProgress {
        trace: vec![attempt.clone()],
        profile_used: None,
        planned_attempts: 0,
        executed_attempts: 1,
        grid_exhausted: false,
        stop_reason: "success".to_owned(),
        last: None,
        best_suspect: None,
    };
    let response = ResponseSnapshot {
        text: None,
        url: ResponseUrl::Missing,
    };
    let result = build_result(
        &ObservedResponse {
            response: Some(response),
            attempt: attempt.clone(),
        },
        progress,
    );
    assert_eq!(result.content, "");
    assert_eq!(result.final_url, attempt.url);
    assert!(result.summary.contains("curl_cffi None + original"));
}

#[test]
fn response_url_attribute_shapes_round_trip() {
    for (input, expected) in [
        (json!({"text": "body"}), ResponseUrl::Missing),
        (json!({"text": "body", "url": null}), ResponseUrl::Null),
        (
            json!({"text": "body", "url": "https://example.test/final"}),
            ResponseUrl::Text("https://example.test/final".to_owned()),
        ),
    ] {
        let response: ResponseSnapshot = serde_json::from_value(input.clone()).unwrap();
        assert_eq!(response.url, expected);
        assert_eq!(serde_json::to_value(response).unwrap(), input);
    }
}
