use decepticon_quantum_runtime::operator_api;
use serde_json::json;
use sha2::{Digest, Sha256};
use tokio::process::Command;

const ROE_FIXTURE: &[u8] =
    include_bytes!("../../../clients/tui/src/commands/__fixtures__/roe.json");
const GO_DIRECT_ROE_FIXTURE: &[u8] =
    include_bytes!("../../../packages/decepticon-core/tests/testdata/go-direct-roe.json");
const MAX_ROE_BYTES: usize = 1_048_576;

#[tokio::test]
#[ignore = "requires Node.js 24 for the actual TypeScript CLI commands"]
async fn live_cli_plugins_reads_rust_inventory() {
    let roster = decepticon_quantum_runtime::roles::builtin_roster();
    let standard = std::iter::once("decepticon".to_owned())
        .chain(["soundwave", "autohunt"].map(str::to_owned))
        .chain(
            decepticon_quantum_runtime::roles::for_parent(
                &roster.specs,
                "decepticon",
                &["standard"],
            )
            .into_iter()
            .map(|spec| spec.name.clone()),
        )
        .collect::<Vec<_>>();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, operator_api::routes(standard))
            .await
            .unwrap();
    });
    let repository = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let loader = workspace.path().join("ts-loader.mjs");
    std::fs::write(
        &loader,
        "import { registerHooks } from 'node:module'; registerHooks({ resolve(specifier, context, nextResolve) { if (specifier.startsWith('.') && specifier.endsWith('.js') && context.parentURL?.includes('/clients/tui/src/')) return nextResolve(`${specifier.slice(0, -3)}.ts`, context); return nextResolve(specifier, context); } });",
    )
    .unwrap();
    let output = Command::new("node")
        .arg("--experimental-transform-types")
        .arg("--import")
        .arg(&loader)
        .arg("--input-type=module")
        .arg("-e")
        .arg(r#"
            import plugins from './clients/tui/src/commands/plugins.ts';
            import { readSessionDoctor } from './clients/tui/src/commands/sessionDoctor.ts';
            const events = [];
            const context = { addSystemEvent: value => events.push(value) };
            async function run(args) {
                plugins.execute(args, context);
                for (let i = 0; i < 100 && !events.length; i++)
                    await new Promise(resolve => setTimeout(resolve, 10));
                if (events.length !== 1) throw new Error(JSON.stringify(events));
                return events.pop();
            }
            const list = await run('');
            if (!list.includes('[on]  standard  (21 graphs)') ||
                !list.includes('[off] plugins  (6 graphs)') ||
                !list.includes('Bundle changes are unavailable') ||
                list.includes('/plugins enable <name>')) throw new Error(list);
            const blocked = await run('enable plugins');
            if (!blocked.startsWith('Bundle changes are unavailable')) throw new Error(blocked);
            const doctor = await readSessionDoctor(null);
            if (doctor.bundles !== 'standard: enabled, plugins: disabled') throw new Error(JSON.stringify(doctor));
            process.stdout.write(JSON.stringify({ list, blocked, doctor: doctor.bundles }));
        "#)
        .current_dir(repository)
        .env("DECEPTICON_API_URL", format!("http://{address}"))
        .env("DECEPTICON_WORKSPACE_PATH", workspace.path())
        .output()
        .await
        .unwrap();
    server.abort();
    assert!(
        output.status.success(),
        "CLI inventory failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("standard  (21 graphs)"));
}

#[tokio::test]
async fn bundle_inventory_reflects_the_registered_graphs() {
    let roster = decepticon_quantum_runtime::roles::builtin_roster();
    let standard: Vec<String> = std::iter::once("decepticon".to_owned())
        .chain(["soundwave", "autohunt"].map(str::to_owned))
        .chain(
            decepticon_quantum_runtime::roles::for_parent(
                &roster.specs,
                "decepticon",
                &["standard"],
            )
            .into_iter()
            .map(|spec| spec.name.clone()),
        )
        .collect();
    assert_eq!(standard.len(), 21);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let partial_standard = standard
        .iter()
        .filter(|id| id.as_str() != "recon")
        .cloned()
        .chain(std::iter::once("unrelated".to_owned()))
        .collect::<Vec<_>>();
    let server = tokio::spawn(async move {
        axum::serve(listener, operator_api::routes(standard))
            .await
            .unwrap();
    });
    let client = reqwest::Client::new();
    let response = client
        .get(format!("http://{address}/_decepticon/bundles"))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let actual = response.json::<serde_json::Value>().await.unwrap();
    assert_eq!(actual["toggle_supported"], false);
    assert_eq!(
        actual["resolution"],
        serde_json::to_value(
            decepticon_quantum_runtime::runtime_bundles::selected_plugin_resolution().unwrap()
        )
        .unwrap()
    );
    assert_eq!(actual["bundles"][0]["name"], "standard");
    assert_eq!(actual["bundles"][0]["enabled"], true);
    assert_eq!(actual["bundles"][0]["graphs"].as_array().unwrap().len(), 21);
    assert_eq!(actual["bundles"][1]["name"], "plugins");
    assert_eq!(actual["bundles"][1]["enabled"], false);
    assert_eq!(
        actual["bundles"][1]["graphs"],
        json!([
            "vulnresearch",
            "scanner",
            "detector",
            "verifier",
            "patcher",
            "exploiter"
        ])
    );
    server.abort();

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, operator_api::routes(partial_standard))
            .await
            .unwrap();
    });
    let actual = client
        .get(format!("http://{address}/_decepticon/bundles"))
        .send()
        .await
        .unwrap()
        .json::<serde_json::Value>()
        .await
        .unwrap();
    assert_eq!(actual["bundles"][0]["enabled"], false);
    assert_eq!(actual["bundles"][1]["enabled"], false);
    server.abort();

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(
            listener,
            operator_api::routes(
                [
                    "vulnresearch",
                    "scanner",
                    "detector",
                    "verifier",
                    "patcher",
                    "exploiter",
                ]
                .map(str::to_owned),
            ),
        )
        .await
        .unwrap();
    });
    let actual = client
        .get(format!("http://{address}/_decepticon/bundles"))
        .send()
        .await
        .unwrap()
        .json::<serde_json::Value>()
        .await
        .unwrap();
    assert_eq!(actual["bundles"][0]["enabled"], false);
    assert_eq!(actual["bundles"][1]["enabled"], true);
    server.abort();
}

#[tokio::test]
async fn roe_preflight_reconciles_direct_and_reviewed_documents() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, operator_api::routes([]))
            .await
            .unwrap();
    });
    let client = reqwest::Client::new();
    let url = format!("http://{address}/_decepticon/roe/preflight");
    let direct: serde_json::Value = serde_json::from_slice(GO_DIRECT_ROE_FIXTURE).unwrap();
    let raw = GO_DIRECT_ROE_FIXTURE;
    let response = client.post(&url).body(raw).send().await.unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let result = response.json::<serde_json::Value>().await.unwrap();
    assert_eq!(result["document_kind"], "direct_machine");
    assert_eq!(result["engagement_name"], "work-123");
    assert_eq!(result["sha256"], format!("{:x}", Sha256::digest(raw)));
    assert_eq!(result["authorized_window_count"], 1);
    assert_eq!(
        result["in_scope"],
        json!(["example.test", "app.example.test"])
    );
    assert_eq!(result["out_of_scope"], json!(["admin.example.test"]));
    assert_eq!(result["policy_sha256"].as_str().unwrap().len(), 64);
    assert_eq!(result["notices"], json!([]));

    let mut wildcard = direct.clone();
    wildcard["machine_enforcement"]["in_scope"] = json!(["*.corp.example", "10.0.0.0/8"]);
    let response = client.post(&url).json(&wildcard).send().await.unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let result = response.json::<serde_json::Value>().await.unwrap();
    assert_eq!(result["notices"].as_array().unwrap().len(), 1);

    let mut reviewed = direct.clone();
    reviewed["client"] = json!("Synthetic local operator");
    reviewed["start_date"] = json!("2026-12-15");
    reviewed["end_date"] = json!("2026-12-22");
    reviewed["engagement_type"] = json!("external");
    reviewed["testing_window"] = json!("UTC window in machine_enforcement");
    reviewed["authorization_reference"] = json!("Synthetic authorization fixture");
    reviewed["in_scope"] = json!([
        {"target":"example.test","type":"domain"},
        {"target":"https://app.example.test/path","type":"application"}
    ]);
    reviewed["out_of_scope"] = json!([{"target":"admin.example.test","type":"domain"}]);
    let response = client.post(&url).json(&reviewed).send().await.unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    assert_eq!(
        response.json::<serde_json::Value>().await.unwrap()["document_kind"],
        "reviewed_operator"
    );
    let mut inclusive_end_date = reviewed.clone();
    inclusive_end_date["end_date"] = json!("2026-12-21");
    let response = client
        .post(&url)
        .json(&inclusive_end_date)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);

    let mut invalid = Vec::new();
    let mut no_windows = direct.clone();
    no_windows["machine_enforcement"]
        .as_object_mut()
        .unwrap()
        .remove("authorized_windows");
    invalid.push(("missing execution window", no_windows));
    let mut backwards = direct.clone();
    backwards["machine_enforcement"]["authorized_windows"][0]["end"] =
        json!("2026-12-14T00:00:00Z");
    invalid.push(("backwards window", backwards));
    let mut unsupported = direct.clone();
    unsupported["machine_enforcement"]["forbidden_command_patterns"] = json!(["rm"]);
    invalid.push(("unenforced field", unsupported));
    let mut object_rule = direct.clone();
    object_rule["machine_enforcement"]["out_of_scope"] =
        json!([{"target":"admin.example.test","type":"unknown"}]);
    invalid.push(("ambiguous machine rule kind", object_rule));
    let mut mismatch = reviewed.clone();
    mismatch["machine_enforcement"]["in_scope"] = json!(["example.test", "other.example.test"]);
    invalid.push(("human and machine scope mismatch", mismatch));
    let mut invalid_dates = reviewed.clone();
    invalid_dates["start_date"] = json!("2026-12-23");
    invalid.push(("reviewed date order", invalid_dates));
    let mut window_before_review = reviewed.clone();
    window_before_review["start_date"] = json!("2026-12-16");
    invalid.push((
        "machine window starts before reviewed dates",
        window_before_review,
    ));
    let mut offset_before_review = reviewed.clone();
    offset_before_review["machine_enforcement"]["authorized_windows"][0]["start"] =
        json!("2026-12-15T00:30:00+09:00");
    invalid.push((
        "offset window starts before reviewed UTC date",
        offset_before_review,
    ));
    let mut window_after_review = reviewed.clone();
    window_after_review["end_date"] = json!("2026-12-20");
    invalid.push((
        "machine window ends after reviewed dates",
        window_after_review,
    ));
    let mut blank_exclusion = reviewed.clone();
    blank_exclusion["out_of_scope"] = json!([{"target":" ","type":"domain"}]);
    invalid.push(("blank human exclusion", blank_exclusion));
    let mut missing_machine = reviewed;
    missing_machine
        .as_object_mut()
        .unwrap()
        .remove("machine_enforcement");
    invalid.push(("human document without machine scope", missing_machine));
    for (label, candidate) in invalid {
        let response = client.post(&url).json(&candidate).send().await.unwrap();
        assert_eq!(
            response.status(),
            reqwest::StatusCode::UNPROCESSABLE_ENTITY,
            "{label}"
        );
    }
    server.abort();
}

#[tokio::test]
async fn local_protocol_reports_only_implemented_read_only_contracts() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, operator_api::routes([]))
            .await
            .unwrap();
    });
    let response = reqwest::get(format!("http://{address}/_decepticon/local/protocol"))
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    assert_eq!(
        response.json::<serde_json::Value>().await.unwrap(),
        json!({
            "schemaVersion": 1,
            "runtime": "quantum-rust",
            "capabilities": ["role-purpose", "roe-validate", "bundle-inventory", "roe-preflight"]
        })
    );
    server.abort();
}

#[tokio::test]
#[ignore = "requires Node.js 24 and a built @decepticon/streaming for the actual TypeScript CLI command"]
async fn live_cli_scope_import_uses_rust_roe_preflight() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, operator_api::routes([]))
            .await
            .unwrap();
    });
    let repository = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap();
    let workspace = tempfile::tempdir().unwrap();
    std::fs::write(workspace.path().join("candidate.json"), ROE_FIXTURE).unwrap();
    let loader = workspace.path().join("ts-loader.mjs");
    std::fs::write(
        &loader,
        "import { registerHooks } from 'node:module'; registerHooks({ resolve(specifier, context, nextResolve) { if (context.parentURL?.endsWith('.ts') && specifier.startsWith('.') && specifier.endsWith('.js')) return nextResolve(`${specifier.slice(0, -3)}.ts`, context); return nextResolve(specifier, context); } });",
    )
    .unwrap();
    let output = Command::new("node")
        .arg("--experimental-strip-types")
        .arg("--import")
        .arg(&loader)
        .arg("--input-type=module")
        .arg("-e")
        .arg("import { scope } from './clients/tui/src/commands/scope.ts'; const events = []; await scope.execute('import candidate.json --confirm', { addSystemEvent: value => events.push(value), clearEvents() {}, submit() {}, resume() {}, exit() {}, mutateWorkspace: async commit => { await commit(); return true; } }); if (events.at(-1) !== 'Scope imported to plan/roe.json. Red enforces this scope.') throw new Error(JSON.stringify(events));")
        .current_dir(repository)
        .env("DECEPTICON_API_URL", format!("http://{address}"))
        .env("DECEPTICON_ENGAGEMENT", "synthetic-local-test")
        .env("DECEPTICON_WORKSPACE_PATH", workspace.path())
        .output()
        .await
        .unwrap();
    server.abort();
    assert!(
        output.status.success(),
        "CLI validation failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        std::fs::read(workspace.path().join("plan/roe.json")).unwrap(),
        ROE_FIXTURE
    );
}

#[tokio::test]
async fn role_purpose_route_matches_the_existing_client_contract() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, operator_api::routes([]))
            .await
            .unwrap();
    });
    let client = reqwest::Client::new();

    for (role, purpose) in [
        ("soundwave", "planning"),
        ("blue_cell", "observation"),
        ("autobot", "observation"),
        ("recon", "execution"),
        ("autohunt", "execution"),
        ("unknown-plugin", "execution"),
    ] {
        let response = client
            .get(format!("http://{address}/_decepticon/roles/{role}/purpose"))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), reqwest::StatusCode::OK, "role {role}");
        assert_eq!(
            response.json::<serde_json::Value>().await.unwrap(),
            json!({"role": role, "purpose": purpose})
        );
    }

    for role in [
        "not%20valid".to_owned(),
        "a".repeat(129),
        "%C3%A9".to_owned(),
    ] {
        let response = client
            .get(format!("http://{address}/_decepticon/roles/{role}/purpose"))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), reqwest::StatusCode::UNPROCESSABLE_ENTITY);
    }
    server.abort();
}

#[tokio::test]
async fn roe_preflight_matches_the_cli_validation_contract() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, operator_api::routes([]))
            .await
            .unwrap();
    });
    let client = reqwest::Client::new();
    let url = format!("http://{address}/_decepticon/roe/validate");

    let mut valid: serde_json::Value = serde_json::from_slice(ROE_FIXTURE).unwrap();
    valid["machine_enforcement"] = json!({"in_scope":["192.0.2.1/32"]});
    let mut raw = serde_json::to_vec(&valid).unwrap();
    raw.push(b'\n');
    let response = client.post(&url).body(raw.clone()).send().await.unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    assert_eq!(
        response.json::<serde_json::Value>().await.unwrap(),
        json!({
            "sha256": format!("{:x}", Sha256::digest(&raw)),
            "engagement_name": "ACME Corp External Assessment 2026-Q1"
        })
    );

    let minimal = json!({
        "engagement_name": "local-review",
        "client": "Local operator",
        "start_date": "2026-10-17",
        "end_date": "2026-10-17",
        "engagement_type": "external",
        "testing_window": "09:00-17:00 UTC",
        "in_scope": [{"target": "192.0.2.1", "type": "ip-range"}],
        "authorization_reference": "Synthetic local fixture"
    });
    let response = client.post(&url).json(&minimal).send().await.unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);

    for value in [json!("false"), json!(0), json!(1.0)] {
        let mut candidate = minimal.clone();
        candidate["cleanup_required"] = value;
        let response = client.post(&url).json(&candidate).send().await.unwrap();
        assert_eq!(response.status(), reqwest::StatusCode::OK);
    }

    let mut exact_limit = ROE_FIXTURE.to_vec();
    exact_limit.resize(MAX_ROE_BYTES, b' ');
    let response = client
        .post(&url)
        .body(exact_limit.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    assert_eq!(
        response.json::<serde_json::Value>().await.unwrap()["sha256"],
        format!("{:x}", Sha256::digest(&exact_limit))
    );

    let oversized = vec![b' '; MAX_ROE_BYTES + 1];
    let response = client.post(&url).body(oversized).send().await.unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::PAYLOAD_TOO_LARGE);

    let response = client.post(&url).body("{not json").send().await.unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::UNPROCESSABLE_ENTITY);

    let base: serde_json::Value = serde_json::from_slice(ROE_FIXTURE).unwrap();
    let mut invalid_cases = Vec::new();

    let mut missing_client = base.clone();
    missing_client.as_object_mut().unwrap().remove("client");
    invalid_cases.push(("missing required field", missing_client));

    let mut invalid_type = base.clone();
    invalid_type["engagement_type"] = json!("unknown");
    invalid_cases.push(("invalid engagement type", invalid_type));

    let mut empty_name = base.clone();
    empty_name["engagement_name"] = json!("  ");
    invalid_cases.push(("empty engagement name", empty_name));

    let mut empty_authorization = base.clone();
    empty_authorization["authorization_reference"] = json!("  ");
    invalid_cases.push(("empty authorization reference", empty_authorization));

    let mut empty_scope = base.clone();
    empty_scope["in_scope"] = json!([]);
    invalid_cases.push(("empty scope", empty_scope));

    let mut blank_target = base.clone();
    blank_target["in_scope"] = json!([{"target":"  ","type":"domain"}]);
    invalid_cases.push(("blank scope target", blank_target));

    let mut malformed_scope = base.clone();
    malformed_scope["in_scope"] = json!([{"target":"example.com"}]);
    invalid_cases.push(("missing scope type", malformed_scope));

    let mut malformed_contact = base.clone();
    malformed_contact["escalation_contacts"] = json!([{"name":"Lead","role":"CISO"}]);
    invalid_cases.push(("missing contact channel", malformed_contact));

    let mut malformed_optional = base;
    malformed_optional["prohibited_actions"] = json!([5]);
    invalid_cases.push(("invalid optional field", malformed_optional));

    let mut invalid_legacy_bool: serde_json::Value = serde_json::from_slice(ROE_FIXTURE).unwrap();
    invalid_legacy_bool["cleanup_required"] = json!(2);
    invalid_cases.push(("invalid legacy boolean", invalid_legacy_bool));

    let mut sensitive_client: serde_json::Value = serde_json::from_slice(ROE_FIXTURE).unwrap();
    sensitive_client["client"] = json!({"sensitive":"do-not-reflect-this-value"});
    let response = client
        .post(&url)
        .json(&sensitive_client)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::UNPROCESSABLE_ENTITY);
    assert!(
        !response
            .text()
            .await
            .unwrap()
            .contains("do-not-reflect-this-value")
    );

    let mut sensitive_enum: serde_json::Value = serde_json::from_slice(ROE_FIXTURE).unwrap();
    sensitive_enum["engagement_type"] = json!("do-not-reflect-this-enum");
    let response = client
        .post(&url)
        .json(&sensitive_enum)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::UNPROCESSABLE_ENTITY);
    assert!(
        !response
            .text()
            .await
            .unwrap()
            .contains("do-not-reflect-this-enum")
    );

    for (label, candidate) in invalid_cases {
        let response = client.post(&url).json(&candidate).send().await.unwrap();
        assert_eq!(
            response.status(),
            reqwest::StatusCode::UNPROCESSABLE_ENTITY,
            "{label}"
        );
    }
    server.abort();
}
