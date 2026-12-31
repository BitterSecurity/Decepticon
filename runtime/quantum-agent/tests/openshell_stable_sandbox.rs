//! Opt-in live checks for one stable OpenShell sandbox per engagement.
//!
//! Needs a dedicated gateway with no sandboxes and a Decepticon sandbox image.
//! Each check sends a GET to example.com or example.org from inside a sandbox.
//!
//! DECEPTICON_OPENSHELL_ENDPOINT=127.0.0.1:8080 \
//! DECEPTICON_OPENSHELL_TLS_DIR=/path/to/mtls \
//! DECEPTICON_OPENSHELL_IMAGE=decepticon-sandbox:current-source \
//! cargo test --locked --test openshell_stable_sandbox -- --ignored --nocapture

use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::path::Path;
use std::time::Duration;

use decepticon_quantum_runtime::sandbox::gateway::client_config;
use decepticon_quantum_runtime::sandbox::local::{LocalBinding, LocalBindingResolver};
use decepticon_quantum_runtime::sandbox::policy::compiled_to_proto;
use decepticon_quantum_runtime::sandbox::roe::{
    PolicyOptions, read_workspace_policy, sandbox_binding_digest,
};
use openshell_sdk::raw::proto::{self, sandbox::v1::SandboxPolicy};
use openshell_sdk::{DeleteOptions, ListOptions, OpenShellClient};

const WORKSPACE: &str = "default";
const WAIT: Duration = Duration::from_secs(120);
const ONE_HOST: &[&str] = &["example.com"];
const TWO_HOSTS: &[&str] = &["example.com", "example.org"];

static GATEWAY: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn environment(name: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| panic!("set {name}"))
}

async fn dedicated_gateway() -> OpenShellClient {
    let config = client_config(&environment("DECEPTICON_OPENSHELL_ENDPOINT")).expect("gateway TLS");
    let client = OpenShellClient::connect(config)
        .await
        .expect("connect to the OpenShell gateway");
    assert!(
        inventory(&client).await.is_empty(),
        "these checks delete every sandbox and need an empty gateway"
    );
    client
}

/// Sandbox name to sandbox id.
async fn inventory(client: &OpenShellClient) -> BTreeMap<String, String> {
    client
        .workspace(WORKSPACE)
        .list_all_sandboxes(ListOptions::default())
        .await
        .expect("list sandboxes")
        .into_iter()
        .map(|sandbox| (sandbox.name, sandbox.id))
        .collect()
}

fn only(sandboxes: &BTreeMap<String, String>) -> Result<String, String> {
    match sandboxes.keys().collect::<Vec<_>>()[..] {
        [name] => Ok(name.clone()),
        _ => Err(format!("expected one sandbox, found {sandboxes:?}")),
    }
}

async fn delete(client: &OpenShellClient, name: &str) {
    let scoped = client.workspace(WORKSPACE);
    let deletion = scoped
        .delete_sandbox(
            name,
            DeleteOptions {
                allow_missing: true,
            },
        )
        .await
        .expect("delete the sandbox");
    scoped
        .wait_deleted(name, WAIT, deletion.sandbox_id.as_deref())
        .await
        .expect("sandbox deletion");
}

async fn cleanup(client: &OpenShellClient) {
    for name in inventory(client).await.keys() {
        delete(client, name).await;
    }
}

fn approve(workspace: &Path, hosts: &[&str]) {
    let roe = serde_json::json!({"machine_enforcement":{"in_scope":hosts}});
    std::fs::create_dir_all(workspace.join("plan")).expect("plan directory");
    std::fs::write(workspace.join("plan/roe.json"), roe.to_string()).expect("approved RoE");
}

fn options() -> PolicyOptions {
    PolicyOptions::from_values(&HashMap::new()).expect("local policy options")
}

fn resolver(client: &OpenShellClient) -> LocalBindingResolver {
    resolver_for(client, environment("DECEPTICON_OPENSHELL_IMAGE"))
}

fn resolver_for(client: &OpenShellClient, image: String) -> LocalBindingResolver {
    LocalBindingResolver::new(client.clone(), WORKSPACE.into(), Some(image), options())
        .expect("binding resolver")
}

async fn effective(client: &OpenShellClient, name: &str) -> (u32, SandboxPolicy) {
    let config = client
        .raw_grpc_fresh()
        .await
        .expect("gateway channel")
        .get_sandbox_config(proto::GetSandboxConfigRequest {
            workspace_scope: Some(proto::workspace_selector(WORKSPACE)),
            name: name.into(),
            supported_capabilities: Vec::new(),
        })
        .await
        .expect("sandbox config")
        .into_inner();
    (config.version, config.policy.expect("effective policy"))
}

/// A policy write that no operator approved.
async fn write_policy(client: &OpenShellClient, name: &str, policy: SandboxPolicy) {
    client
        .raw_grpc_fresh()
        .await
        .expect("gateway channel")
        .update_config(proto::UpdateConfigRequest {
            workspace_scope: Some(proto::workspace_selector(WORKSPACE)),
            sandbox: name.into(),
            policy: Some(policy),
            ..Default::default()
        })
        .await
        .expect("write the sandbox policy");
}

async fn get(binding: &LocalBinding, host: &str) -> String {
    let command = format!(
        "curl -sS -o /dev/null -w 'http=%{{http_code}} connect=%{{http_connect}}' \
         --max-time 30 https://{host}/ 2>&1; echo \" exit=$?\""
    );
    match binding.daemon.execute(&command, Some(60)).await {
        Ok(response) => response.output.trim().replace('\n', " "),
        Err(error) => format!("operation refused: {error}"),
    }
}

/// OpenShell refuses an unlisted destination when curl connects.
fn blocked(output: &str) -> bool {
    output.contains("http=000") && output.contains("exit=7")
}

/// The largest number of sandboxes that existed at once while `work` ran.
async fn peak<T>(client: &OpenShellClient, work: impl Future<Output = T>) -> (usize, T) {
    tokio::pin!(work);
    let mut most = 0;
    loop {
        tokio::select! {
            output = &mut work => return (most.max(inventory(client).await.len()), output),
            count = async {
                tokio::time::sleep(Duration::from_millis(100)).await;
                inventory(client).await.len()
            } => most = most.max(count),
        }
    }
}

fn check(condition: bool, message: &str) -> Result<(), String> {
    if condition {
        Ok(())
    } else {
        Err(message.into())
    }
}

#[tokio::test]
#[ignore = "requires a dedicated OpenShell gateway and a Decepticon sandbox image"]
async fn live_approved_network_change_updates_the_same_sandbox() {
    let _serial = GATEWAY.lock().await;
    let client = dedicated_gateway().await;
    let workspace = tempfile::tempdir().expect("engagement workspace");
    let path = workspace.path().to_str().expect("UTF-8 workspace");
    let result: Result<(), String> = async {
        let resolver = resolver(&client);
        approve(workspace.path(), ONE_HOST);
        let first = resolver.resolve(path).await?;
        let created = inventory(&client).await;
        let name = only(&created)?;
        let version = effective(&client, &name).await.0;
        let allowed = get(&first, "example.com").await;
        let refused = get(&first, "example.org").await;
        eprintln!("before approval: {created:?} policy version {version}");
        eprintln!("  example.com: {allowed}\n  example.org: {refused}");

        approve(workspace.path(), TWO_HOSTS);
        let (most, second) = peak(&client, resolver.resolve(path)).await;
        let second = second?;
        let updated = inventory(&client).await;
        for name in updated.keys() {
            let version = effective(&client, name).await.0;
            eprintln!("after approval: {name} policy version {version}");
        }
        let opened = get(&second, "example.org").await;
        let stale = first.daemon.execute("true", Some(30)).await.err();
        let restarted = self::resolver(&client).resolve(path).await.err();
        eprintln!("after approval: {updated:?}, most at once {most}");
        eprintln!("  example.org: {opened}\n  previous binding: {stale:?}");
        eprintln!("  restart: {restarted:?}");

        check(updated == created && most == 1, "the sandbox was not kept")?;
        check(restarted.is_none(), "a restart refused the updated sandbox")?;
        check(
            effective(&client, &name).await.0 > version,
            "the sandbox did not get a new policy revision",
        )?;
        check(blocked(&refused), "example.org was open")?;
        check(opened.contains("http=200"), "example.org stayed closed")?;
        check(stale.is_some(), "the previous binding still operates")
    }
    .await;
    cleanup(&client).await;
    result.expect("approved network change");
}

/// A new approval whose compiled policy is identical still moves the binding.
#[tokio::test]
#[ignore = "requires a dedicated OpenShell gateway and a Decepticon sandbox image"]
async fn live_reapproval_with_the_same_rules_keeps_the_sandbox() {
    let _serial = GATEWAY.lock().await;
    let client = dedicated_gateway().await;
    let workspace = tempfile::tempdir().expect("engagement workspace");
    let path = workspace.path().to_str().expect("UTF-8 workspace");
    let result: Result<(), String> = async {
        let resolver = resolver(&client);
        approve(workspace.path(), ONE_HOST);
        let first = resolver.resolve(path).await?;
        let created = inventory(&client).await;
        let name = only(&created)?;
        let version = effective(&client, &name).await.0;

        let roe = workspace.path().join("plan/roe.json");
        let mut bytes = std::fs::read(&roe).map_err(|error| error.to_string())?;
        bytes.push(b'\n');
        std::fs::write(&roe, bytes).map_err(|error| error.to_string())?;
        let second = resolver.resolve(path).await?;
        let updated = inventory(&client).await;
        let written = effective(&client, &name).await.0;
        let allowed = get(&second, "example.com").await;
        let stale = first.daemon.execute("true", Some(30)).await.err();
        eprintln!("same rules: {updated:?}, policy version {version} to {written}");
        eprintln!("  example.com: {allowed}\n  previous binding: {stale:?}");

        check(updated == created, "the sandbox was not kept")?;
        check(written == version + 1, "the approval was not recorded")?;
        check(
            allowed.contains("http=200"),
            "the new binding does not operate",
        )?;
        check(stale.is_some(), "the previous binding still operates")
    }
    .await;
    cleanup(&client).await;
    result.expect("same-rules approval");
}

/// Two calls on one host and one call from a second process apply one approval.
#[tokio::test]
#[ignore = "requires a dedicated OpenShell gateway and a Decepticon sandbox image"]
async fn live_concurrent_resolves_keep_one_sandbox() {
    let _serial = GATEWAY.lock().await;
    let client = dedicated_gateway().await;
    let workspace = tempfile::tempdir().expect("engagement workspace");
    let path = workspace.path().to_str().expect("UTF-8 workspace");
    let result: Result<(), String> = async {
        let host = resolver(&client);
        approve(workspace.path(), ONE_HOST);
        host.resolve(path).await?;
        let created = inventory(&client).await;
        let name = only(&created)?;
        let version = effective(&client, &name).await.0;

        approve(workspace.path(), TWO_HOSTS);
        let other = resolver(&client);
        let (most, (first, second, third)) = peak(&client, async {
            tokio::join!(host.resolve(path), host.resolve(path), other.resolve(path))
        })
        .await;
        let updated = inventory(&client).await;
        let written = effective(&client, &name).await.0;
        let errors = [
            first.as_ref().err(),
            second.as_ref().err(),
            third.as_ref().err(),
        ];
        eprintln!("concurrent: {updated:?}, most at once {most}");
        eprintln!("  policy version {version} to {written}, errors {errors:?}");

        check(updated == created && most == 1, "the sandbox was not kept")?;
        check(written == version + 1, "the approval was written twice")?;
        check(
            std::sync::Arc::ptr_eq(&first?, &second?),
            "one host admitted two bindings",
        )?;
        third.map(drop)
    }
    .await;
    cleanup(&client).await;
    result.expect("concurrent resolve");
}

#[tokio::test]
#[ignore = "requires a dedicated OpenShell gateway and a Decepticon sandbox image"]
async fn live_filesystem_difference_is_refused_and_keeps_the_sandbox() {
    let _serial = GATEWAY.lock().await;
    let client = dedicated_gateway().await;
    let workspace = tempfile::tempdir().expect("engagement workspace");
    let path = workspace.path().to_str().expect("UTF-8 workspace");
    let result: Result<(), String> = async {
        let resolver = resolver(&client);
        approve(workspace.path(), ONE_HOST);
        resolver.resolve(path).await?;
        let created = inventory(&client).await;
        let name = only(&created)?;
        // Filesystem rules are fixed at sandbox start, so the next approval
        // cannot be applied to a sandbox whose filesystem rules differ.
        let mut policy = effective(&client, &name).await.1;
        policy
            .filesystem
            .as_mut()
            .ok_or("no filesystem policy")?
            .read_only
            .push("/opt".into());
        write_policy(&client, &name, policy).await;
        let drifted = resolver.resolve(path).await.err();
        let version = effective(&client, &name).await.0;
        eprintln!("before approval: {created:?}\n  drifted filesystem: {drifted:?}");

        approve(workspace.path(), TWO_HOSTS);
        let refused = resolver.resolve(path).await.err();
        let kept = inventory(&client).await;
        let written = effective(&client, &name).await.0;
        eprintln!("after approval: {kept:?} policy version {version} to {written}");
        eprintln!("  refused: {refused:?}");

        check(drifted.is_some(), "the drifted filesystem was admitted")?;
        check(
            refused.is_some_and(|error| error.contains("outside its network rules")),
            "the approval was not refused",
        )?;
        check(
            kept == created && written == version,
            "the sandbox was changed",
        )
    }
    .await;
    cleanup(&client).await;
    result.expect("startup-only difference");
}

#[tokio::test]
#[ignore = "requires a dedicated OpenShell gateway and a Decepticon sandbox image"]
async fn live_different_image_is_refused_and_keeps_the_sandbox() {
    let _serial = GATEWAY.lock().await;
    let client = dedicated_gateway().await;
    let workspace = tempfile::tempdir().expect("engagement workspace");
    let path = workspace.path().to_str().expect("UTF-8 workspace");
    let result: Result<(), String> = async {
        approve(workspace.path(), ONE_HOST);
        resolver(&client).resolve(path).await?;
        let created = inventory(&client).await;
        let other = format!("{}-next", environment("DECEPTICON_OPENSHELL_IMAGE"));
        let refused = resolver_for(&client, other).resolve(path).await.err();
        let kept = inventory(&client).await;
        eprintln!("other image: {refused:?}\n  {created:?}\n  {kept:?}");

        check(
            refused.is_some_and(|error| error.contains("runs image")),
            "the other image was not refused",
        )?;
        check(kept == created, "the sandbox was changed")?;
        resolver(&client).resolve(path).await.map(drop)
    }
    .await;
    cleanup(&client).await;
    result.expect("image difference");
}

#[tokio::test]
#[ignore = "requires a dedicated OpenShell gateway and a Decepticon sandbox image"]
async fn live_deleted_sandbox_is_not_created_again() {
    let _serial = GATEWAY.lock().await;
    let client = dedicated_gateway().await;
    let workspace = tempfile::tempdir().expect("engagement workspace");
    let path = workspace.path().to_str().expect("UTF-8 workspace");
    let result: Result<(), String> = async {
        let original = resolver(&client);
        approve(workspace.path(), ONE_HOST);
        let binding = original.resolve(path).await?;
        let name = only(&inventory(&client).await)?;
        delete(&client, &name).await;

        let operation = binding.daemon.execute("true", Some(30)).await.err();
        let again = original.resolve(path).await.err();
        let restarted = resolver(&client).resolve(path).await.err();
        approve(workspace.path(), TWO_HOSTS);
        let approved = original.resolve(path).await.err();
        let after = inventory(&client).await;
        eprintln!("deleted {name}\n  operation: {operation:?}\n  resolve: {again:?}");
        eprintln!("  restart: {restarted:?}\n  new approval: {approved:?}\n  {after:?}");

        check(operation.is_some(), "the deleted sandbox ran an operation")?;
        check(
            [again, restarted, approved].iter().all(|error| {
                error
                    .as_ref()
                    .is_some_and(|error| error.contains("is gone"))
            }),
            "a missing sandbox was not refused",
        )?;
        check(after.is_empty(), "the sandbox was created again")
    }
    .await;
    cleanup(&client).await;
    result.expect("deleted sandbox");
}

#[tokio::test]
#[ignore = "requires a dedicated OpenShell gateway and a Decepticon sandbox image"]
async fn live_operator_reset_takes_effect_without_a_restart() {
    let _serial = GATEWAY.lock().await;
    let client = dedicated_gateway().await;
    let workspace = tempfile::tempdir().expect("engagement workspace");
    let path = workspace.path().to_str().expect("UTF-8 workspace");
    let result: Result<(), String> = async {
        let running = resolver(&client);
        approve(workspace.path(), ONE_HOST);
        running.resolve(path).await?;
        let before = inventory(&client).await;
        let name = only(&before)?;
        delete(&client, &name).await;
        std::fs::remove_file(workspace.path().join(format!(".openshell-sandbox.{name}")))
            .map_err(|error| format!("remove the sandbox record: {error}"))?;

        let binding = running.resolve(path).await?;
        let after = inventory(&client).await;
        let reached = get(&binding, "example.com").await;
        eprintln!("reset {name}: {before:?} to {after:?}\n  example.com: {reached}");

        check(only(&after)? == name && after != before, "no new sandbox")?;
        check(reached.contains("http=200"), "the new sandbox cannot run")
    }
    .await;
    cleanup(&client).await;
    result.expect("operator reset");
}

#[tokio::test]
#[ignore = "requires a dedicated OpenShell gateway and a Decepticon sandbox image"]
async fn live_unapproved_gateway_change_is_refused() {
    let _serial = GATEWAY.lock().await;
    let client = dedicated_gateway().await;
    let workspace = tempfile::tempdir().expect("engagement workspace");
    let path = workspace.path().to_str().expect("UTF-8 workspace");
    let result: Result<(), String> = async {
        let original = resolver(&client);
        approve(workspace.path(), ONE_HOST);
        let binding = original.resolve(path).await?;
        let created = inventory(&client).await;
        let name = only(&created)?;
        let (version, mut policy) = effective(&client, &name).await;
        let rule = policy
            .network_policies
            .get_mut("roe_in_scope")
            .ok_or("no RoE network rule")?;
        let mut endpoint = rule.endpoints.first().ok_or("no endpoint")?.clone();
        endpoint.host = "example.org".into();
        rule.endpoints.push(endpoint);
        write_policy(&client, &name, policy).await;

        let operation = binding.daemon.execute("true", Some(30)).await.err();
        let again = original.resolve(path).await.err();
        let restarted = resolver(&client).resolve(path).await.err();
        let written = effective(&client, &name).await.0;
        eprintln!("unapproved write: policy version {version} to {written}");
        eprintln!("  operation: {operation:?}\n  resolve: {again:?}\n  restart: {restarted:?}");

        check(
            operation.is_some() && again.is_some() && restarted.is_some(),
            "the unapproved policy was admitted",
        )?;
        check(
            inventory(&client).await == created && written == version + 1,
            "admission changed the gateway state",
        )
    }
    .await;
    cleanup(&client).await;
    result.expect("unapproved change");
}

/// Earlier builds named sandboxes after the policy hash. This sends the create
/// request that they sent.
async fn create_policy_hash_sandbox(client: &OpenShellClient, path: &str) -> String {
    let policy = read_workspace_policy(path, &options()).expect("approved RoE");
    let digest =
        sandbox_binding_digest(path, &policy.compiled.canonical_hash, &policy.approval_hash)
            .expect("binding digest");
    let name = format!("dcpt-{}", &digest[..14]);
    client
        .raw_grpc_fresh()
        .await
        .expect("gateway channel")
        .create_sandbox(proto::CreateSandboxRequest {
            workspace_scope: Some(proto::workspace_selector(WORKSPACE)),
            name: name.clone(),
            labels: HashMap::from([("decepticon-binding".into(), digest)]),
            spec: Some(proto::SandboxSpec {
                template: Some(proto::SandboxTemplate {
                    image: environment("DECEPTICON_OPENSHELL_IMAGE"),
                    ..Default::default()
                }),
                policy: Some(compiled_to_proto(&policy.compiled).expect("policy")),
                ..Default::default()
            }),
            ..Default::default()
        })
        .await
        .expect("create the policy-hash sandbox");
    client
        .workspace(WORKSPACE)
        .wait_ready(&name, WAIT)
        .await
        .expect("policy-hash sandbox ready");
    name
}

#[tokio::test]
#[ignore = "requires a dedicated OpenShell gateway and a Decepticon sandbox image"]
async fn live_restart_refuses_the_policy_hash_sandbox_and_leaves_it() {
    let _serial = GATEWAY.lock().await;
    let client = dedicated_gateway().await;
    let workspace = tempfile::tempdir().expect("engagement workspace");
    let path = workspace.path().to_str().expect("UTF-8 workspace");
    let result: Result<(), String> = async {
        approve(workspace.path(), ONE_HOST);
        let legacy = create_policy_hash_sandbox(&client, path).await;
        let before = inventory(&client).await;
        // First with a binding that matches the approved RoE, then one that
        // matches no RoE this process can read.
        for hosts in [ONE_HOST, TWO_HOSTS] {
            approve(workspace.path(), hosts);
            let refused = resolver(&client).resolve(path).await.err();
            let after = inventory(&client).await;
            eprintln!("refused: {refused:?}\n  before {before:?}\n  after {after:?}");
            check(
                refused.is_some_and(|error| error.contains(&legacy)) && after == before,
                "the policy-hash sandbox was not kept and named",
            )?;
        }

        delete(&client, &legacy).await;
        resolver(&client).resolve(path).await?;
        only(&inventory(&client).await).map(drop)
    }
    .await;
    cleanup(&client).await;
    result.expect("policy-hash sandbox");
}

#[tokio::test]
#[ignore = "requires a dedicated OpenShell gateway and a Decepticon sandbox image"]
async fn live_engagements_stay_isolated() {
    let _serial = GATEWAY.lock().await;
    let client = dedicated_gateway().await;
    let first_workspace = tempfile::tempdir().expect("first engagement");
    let second_workspace = tempfile::tempdir().expect("second engagement");
    let first_path = first_workspace.path().to_str().expect("UTF-8 workspace");
    let second_path = second_workspace.path().to_str().expect("UTF-8 workspace");
    let result: Result<(), String> = async {
        let resolver = resolver(&client);
        approve(first_workspace.path(), ONE_HOST);
        approve(second_workspace.path(), ONE_HOST);
        resolver.resolve(first_path).await?;
        let first_name = only(&inventory(&client).await)?;
        let second = resolver.resolve(second_path).await?;
        let created = inventory(&client).await;
        let second_name = created
            .keys()
            .find(|name| **name != first_name)
            .ok_or("the engagements share a sandbox")?
            .clone();
        let version = effective(&client, &second_name).await.0;

        approve(first_workspace.path(), TWO_HOSTS);
        let first = resolver.resolve(first_path).await?;
        let updated = inventory(&client).await;
        let opened = get(&first, "example.org").await;
        let closed = get(&second, "example.org").await;
        let untouched = effective(&client, &second_name).await.0;
        eprintln!("before: {created:?}\nafter: {updated:?}");
        eprintln!("  first example.org: {opened}\n  second example.org: {closed}");
        eprintln!("  second policy version {version} to {untouched}");

        check(updated == created, "a sandbox was added or replaced")?;
        check(
            opened.contains("http=200"),
            "the first engagement is closed",
        )?;
        check(
            blocked(&closed) && untouched == version,
            "the approval reached the second engagement",
        )
    }
    .await;
    cleanup(&client).await;
    result.expect("engagement isolation");
}
