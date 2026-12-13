//! Opt-in live check for the scanner-artifact response limit.

use std::collections::HashMap;
use std::time::Duration;

use decepticon_quantum_runtime::sandbox::local::LocalBindingResolver;
use decepticon_quantum_runtime::sandbox::roe::{
    PolicyOptions, read_workspace_policy, sandbox_name,
};
use openshell_sdk::{ClientConfig, DeleteOptions, OpenShellClient};

/// Run with an isolated OpenShell gateway and a current-source sandbox image.
/// The artifact is larger than the ordinary 8 MiB JSON response ceiling after
/// base64 encoding. Only /download_files has the larger bounded allowance.
#[tokio::test]
#[ignore = "requires an OpenShell gateway and current-source Decepticon sandbox image"]
async fn live_openshell_downloads_seven_mib_artifact() {
    const ARTIFACT_BYTES: usize = 7 * 1024 * 1024;
    let endpoint =
        std::env::var("DECEPTICON_OPENSHELL_ENDPOINT").expect("set DECEPTICON_OPENSHELL_ENDPOINT");
    let image =
        std::env::var("DECEPTICON_OPENSHELL_IMAGE").expect("set DECEPTICON_OPENSHELL_IMAGE");
    let client = OpenShellClient::connect(ClientConfig::new(endpoint))
        .await
        .expect("connect to isolated OpenShell gateway");
    let fixture = tempfile::tempdir().expect("unique host workspace");
    std::fs::create_dir(fixture.path().join("plan")).expect("plan directory");
    std::fs::write(
        fixture.path().join("plan/roe.json"),
        br#"{"machine_enforcement":{"in_scope":["192.0.2.1/32"]}}"#,
    )
    .expect("synthetic TEST-NET RoE");
    let path = fixture.path().to_str().expect("UTF-8 workspace path");
    let options = PolicyOptions::from_values(&HashMap::from([(
        "DECEPTICON_OSINT_EGRESS_HOSTS".into(),
        String::new(),
    )]))
    .expect("local policy options");
    let policy = read_workspace_policy(path, &options).expect("approved fixture policy");
    let name = sandbox_name(path, &policy.compiled.canonical_hash, &policy.approval_hash)
        .expect("sandbox name");
    let scoped = client.workspace("default");

    let result: Result<(), String> = async {
        let resolver = LocalBindingResolver::new(
            client.clone(),
            "default".into(),
            Some(image),
            options,
        )?;
        let binding = resolver.resolve(path).await?;
        let command = format!(
            "python3 -c 'from pathlib import Path; Path(\"/workspace/large.bin\").write_bytes(b\"K\" * {ARTIFACT_BYTES})'"
        );
        let written = binding.daemon.execute(&command, Some(60)).await?;
        if written.exit_code != Some(0) {
            return Err(format!("fixture write failed: {}", written.output));
        }
        let files = binding
            .daemon
            .download_files(&["/workspace/large.bin".into()])
            .await?;
        let file = files
            .into_iter()
            .next()
            .ok_or("download returned no file")?;
        if let Some(error) = file.error {
            return Err(format!("download failed: {error}"));
        }
        let bytes = file.content.ok_or("download returned no content")?;
        if bytes.len() != ARTIFACT_BYTES || bytes.iter().any(|byte| *byte != b'K') {
            return Err("download content differs from seven MiB fixture".into());
        }
        Ok(())
    }
    .await;

    let deletion = scoped
        .delete_sandbox(
            &name,
            DeleteOptions {
                allow_missing: true,
            },
        )
        .await
        .expect("delete only fixture sandbox");
    scoped
        .wait_deleted(
            &name,
            Duration::from_secs(120),
            deletion.sandbox_id.as_deref(),
        )
        .await
        .expect("wait for fixture sandbox deletion");
    result.expect("admitted seven MiB artifact download");
}
