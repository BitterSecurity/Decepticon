use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;

use openshell_sdk::raw::proto::{ObjectMeta, SandboxPolicyRevision, SandboxSpec, SandboxStatus};
use serde_json::json;

use super::*;
use crate::sandbox::policy::compiled_to_proto;
use crate::sandbox::roe::{PolicyOptions, compile_openshell_policy};

const NAME: &str = "dcpt-engagement";
const OWNER: &str = "engagement-digest";

#[derive(Clone, Copy)]
enum Update {
    Apply,
    Conflict,
    Fail,
    /// Accepted, but with a hash the sandbox then does not report.
    Diverge,
}

#[derive(Default)]
struct State {
    sandboxes: Vec<Sandbox>,
    live: HashMap<String, SandboxPolicy>,
    calls: Vec<String>,
    requests: Vec<UpdateConfigRequest>,
    delete_fails: bool,
    updates: VecDeque<Update>,
    loads: VecDeque<PolicyStatus>,
    created: u32,
}

/// An in-memory gateway. `calls` records every mutation in order.
#[derive(Default)]
struct Fake {
    state: Mutex<State>,
    timeout: Duration,
}

impl Fake {
    fn new() -> Self {
        Self {
            state: Mutex::default(),
            timeout: Duration::from_secs(5),
        }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().expect("fake gateway state")
    }

    fn add(&self, name: &str, labels: &[(&str, &str)], policy: SandboxPolicy) {
        let mut state = self.state();
        state.created += 1;
        let id = format!("id-{}", state.created);
        state.live.insert(name.into(), policy);
        state.sandboxes.push(Sandbox {
            metadata: Some(ObjectMeta {
                id,
                name: name.into(),
                workspace: "default".into(),
                labels: labels
                    .iter()
                    .map(|(key, value)| ((*key).into(), (*value).into()))
                    .collect(),
                resource_version: 1,
                ..Default::default()
            }),
            spec: Some(SandboxSpec::default()),
            status: Some(SandboxStatus {
                phase: SandboxPhase::Ready as i32,
                current_policy_version: 1,
                ..Default::default()
            }),
            ..Default::default()
        });
    }

    fn metadata(&self, name: &str) -> ObjectMeta {
        self.state()
            .sandboxes
            .iter()
            .filter_map(|sandbox| sandbox.metadata.clone())
            .find(|metadata| metadata.name == name)
            .expect("sandbox")
    }

    fn names(&self) -> Vec<String> {
        self.state()
            .sandboxes
            .iter()
            .filter_map(|sandbox| sandbox.metadata.as_ref())
            .map(|metadata| metadata.name.clone())
            .collect()
    }

    fn calls(&self) -> Vec<String> {
        std::mem::take(&mut self.state().calls)
    }
}

impl Gateway for Fake {
    async fn list(&self) -> Result<Vec<Listed>, String> {
        Ok(self
            .state()
            .sandboxes
            .iter()
            .filter_map(|sandbox| sandbox.metadata.as_ref())
            .map(|metadata| Listed {
                name: metadata.name.clone(),
                id: metadata.id.clone(),
                labels: metadata.labels.clone(),
            })
            .collect())
    }

    async fn get(&self, name: &str) -> Result<Option<Sandbox>, String> {
        Ok(self
            .state()
            .sandboxes
            .iter()
            .find(|sandbox| {
                sandbox
                    .metadata
                    .as_ref()
                    .is_some_and(|metadata| metadata.name == name)
            })
            .cloned())
    }

    async fn delete(&self, name: &str, id: &str) -> Result<(), String> {
        let mut state = self.state();
        state.calls.push(format!("delete {name}"));
        if state.delete_fails {
            return Err("OpenShell sandbox deletion is unconfirmed".into());
        }
        state.sandboxes.retain(|sandbox| {
            sandbox
                .metadata
                .as_ref()
                .is_none_or(|metadata| metadata.id != id)
        });
        Ok(())
    }

    async fn create(&self, request: raw::CreateSandboxRequest) -> Result<(), String> {
        let policy = request.spec.and_then(|spec| spec.policy).expect("policy");
        self.state().calls.push(format!("create {}", request.name));
        self.add(&request.name, &[], policy);
        let mut state = self.state();
        let metadata = state
            .sandboxes
            .last_mut()
            .and_then(|sandbox| sandbox.metadata.as_mut())
            .expect("created sandbox");
        metadata.labels = request.labels;
        metadata.annotations = request.annotations;
        Ok(())
    }

    async fn effective_policy(&self, name: &str) -> Result<SandboxPolicy, String> {
        Ok(self.state().live[name].clone())
    }

    async fn update(&self, request: UpdateConfigRequest) -> Result<Revision, UpdateError> {
        let mut state = self.state();
        state.calls.push(format!("update {}", request.sandbox));
        state.requests.push(request.clone());
        let outcome = state.updates.pop_front().unwrap_or(Update::Apply);
        if matches!(outcome, Update::Fail) {
            return Err(UpdateError::Failed("gateway refused".into()));
        }
        let metadata = state
            .sandboxes
            .iter_mut()
            .filter_map(|sandbox| sandbox.metadata.as_mut())
            .find(|metadata| metadata.name == request.sandbox)
            .expect("updated sandbox");
        if matches!(outcome, Update::Conflict) {
            metadata.resource_version += 1;
            return Err(UpdateError::Conflict);
        }
        assert_eq!(request.expected_resource_version, metadata.resource_version);
        metadata.resource_version += 1;
        metadata.annotations.extend(request.annotations);
        state
            .live
            .insert(request.sandbox, request.policy.expect("policy"));
        let hash = match outcome {
            Update::Diverge => "another-hash",
            _ => "hash",
        };
        Ok(Revision {
            version: 2,
            hash: hash.into(),
        })
    }

    async fn revision(
        &self,
        _name: &str,
        _version: u32,
    ) -> Result<GetSandboxPolicyStatusResponse, String> {
        let status = self
            .state()
            .loads
            .pop_front()
            .unwrap_or(PolicyStatus::Loaded);
        Ok(GetSandboxPolicyStatusResponse {
            active_version: if status == PolicyStatus::Loaded { 2 } else { 1 },
            revision: Some(SandboxPolicyRevision {
                version: 2,
                policy_hash: "hash".into(),
                status: status as i32,
                load_error: "supervisor rejected it".into(),
                ..Default::default()
            }),
        })
    }

    fn load_timeout(&self) -> Duration {
        self.timeout
    }
}

fn policy(host: &str) -> SandboxPolicy {
    let options = PolicyOptions::from_values(&HashMap::new()).expect("options");
    compiled_to_proto(&compile_openshell_policy(
        &json!({"in_scope":[host]}),
        &options,
    ))
    .expect("compiled policy")
}

async fn apply(gateway: &Fake, binding: &str, policy: &SandboxPolicy) -> Result<(), String> {
    let approved = Approved {
        workspace: "default",
        name: NAME,
        engagement: OWNER,
        binding,
        approval: binding,
        image: "registry.example/decepticon:tag",
        policy,
    };
    reconcile(gateway, &approved).await
}

/// A gateway that already holds the engagement's sandbox at `first`.
async fn running(first: &SandboxPolicy) -> Fake {
    let gateway = Fake::new();
    apply(&gateway, "first", first)
        .await
        .expect("first sandbox");
    assert_eq!(gateway.calls(), [format!("create {NAME}")]);
    gateway
}

#[tokio::test]
async fn a_network_change_updates_the_running_sandbox() {
    let gateway = running(&policy("example.com")).await;
    let before = gateway.metadata(NAME);
    let second = policy("example.org");

    apply(&gateway, "second", &second).await.expect("updated");

    assert_eq!(gateway.calls(), [format!("update {NAME}")]);
    let after = gateway.metadata(NAME);
    assert_eq!(after.id, before.id);
    assert_eq!(after.labels, before.labels);
    assert_eq!(after.annotations[BINDING_LABEL], "second");
    assert_eq!(after.annotations[APPROVAL_ANNOTATION], "second");
    let state = gateway.state();
    assert_eq!(state.live[NAME].network_policies, second.network_policies);
    let request = &state.requests[0];
    assert_eq!(request.expected_resource_version, before.resource_version);
    assert!(uuid::Uuid::parse_str(&request.request_id).is_ok());
}

#[tokio::test]
async fn a_static_change_deletes_before_it_creates() {
    let gateway = running(&policy("example.com")).await;
    let before = gateway.metadata(NAME);
    let mut second = policy("example.com");
    second.process.as_mut().expect("process").run_as_user = "1001".into();

    apply(&gateway, "second", &second).await.expect("replaced");

    assert_eq!(
        gateway.calls(),
        [format!("delete {NAME}"), format!("create {NAME}")]
    );
    assert_eq!(gateway.names(), [NAME]);
    assert_ne!(gateway.metadata(NAME).id, before.id);
}

#[tokio::test]
async fn an_unconfirmed_deletion_creates_nothing() {
    let gateway = running(&policy("example.com")).await;
    gateway.state().delete_fails = true;
    let mut second = policy("example.com");
    second.process.as_mut().expect("process").run_as_user = "1001".into();

    let error = apply(&gateway, "second", &second).await.unwrap_err();

    assert!(error.contains("unconfirmed"), "{error}");
    assert_eq!(gateway.calls(), [format!("delete {NAME}")]);
    assert_eq!(gateway.metadata(NAME).annotations[BINDING_LABEL], "first");
}

#[tokio::test]
async fn a_refused_update_changes_nothing() {
    let gateway = running(&policy("example.com")).await;
    gateway.state().updates.push_back(Update::Fail);

    let error = apply(&gateway, "second", &policy("example.org"))
        .await
        .unwrap_err();

    assert!(error.contains("gateway refused"), "{error}");
    assert_eq!(gateway.calls(), [format!("update {NAME}")]);
    assert_eq!(gateway.metadata(NAME).annotations[BINDING_LABEL], "first");
}

#[tokio::test]
async fn a_revision_that_does_not_load_is_an_error() {
    for (status, timeout, expected) in [
        (
            PolicyStatus::Failed,
            Duration::from_secs(5),
            "supervisor rejected it",
        ),
        (PolicyStatus::Pending, Duration::ZERO, "before timeout"),
    ] {
        let mut gateway = running(&policy("example.com")).await;
        gateway.timeout = timeout;
        gateway.state().loads.push_back(status);

        let error = apply(&gateway, "second", &policy("example.org"))
            .await
            .unwrap_err();

        assert!(error.contains(expected), "{error}");
        assert_eq!(gateway.calls(), [format!("update {NAME}")]);
    }
}

#[tokio::test]
async fn a_loaded_revision_with_another_hash_is_an_error() {
    let gateway = running(&policy("example.com")).await;
    gateway.state().updates.push_back(Update::Diverge);

    let error = apply(&gateway, "second", &policy("example.org"))
        .await
        .unwrap_err();

    assert!(error.contains("different policy"), "{error}");
}

#[tokio::test]
async fn a_dead_sandbox_is_replaced_and_a_starting_one_is_left_alone() {
    let replaced = vec![format!("delete {NAME}"), format!("create {NAME}")];
    for (phase, expected) in [
        (SandboxPhase::Error, replaced),
        (SandboxPhase::Provisioning, Vec::new()),
    ] {
        let gateway = running(&policy("example.com")).await;
        gateway.state().sandboxes[0]
            .status
            .as_mut()
            .expect("status")
            .phase = phase as i32;

        let outcome = apply(&gateway, "second", &policy("example.org")).await;

        assert_eq!(outcome.is_err(), expected.is_empty(), "{outcome:?}");
        assert_eq!(gateway.calls(), expected);
    }
}

/// A process that stopped between the write and the acknowledgement.
#[tokio::test]
async fn a_written_revision_is_awaited_and_not_written_again() {
    let gateway = running(&policy("example.com")).await;
    gateway
        .state()
        .loads
        .extend([PolicyStatus::Pending, PolicyStatus::Pending]);

    apply(&gateway, "first", &policy("example.com"))
        .await
        .expect("loaded");

    assert!(gateway.calls().is_empty());
    assert!(gateway.state().loads.is_empty());
}

#[tokio::test]
async fn a_conflicting_write_is_read_again() {
    let gateway = running(&policy("example.com")).await;
    gateway.state().updates.push_back(Update::Conflict);

    apply(&gateway, "second", &policy("example.org"))
        .await
        .expect("retried");

    assert_eq!(gateway.calls().len(), 2);
    let state = gateway.state();
    assert_ne!(state.requests[0].request_id, state.requests[1].request_id);
    assert_eq!(
        state.requests[1].expected_resource_version,
        state.requests[0].expected_resource_version + 1
    );
}

#[tokio::test]
async fn endless_conflicts_give_up() {
    let gateway = running(&policy("example.com")).await;
    gateway
        .state()
        .updates
        .extend([Update::Conflict; UPDATE_ATTEMPTS]);

    let error = apply(&gateway, "second", &policy("example.org"))
        .await
        .unwrap_err();

    assert!(error.contains("kept changing"), "{error}");
    assert_eq!(gateway.calls().len(), UPDATE_ATTEMPTS);
}

#[tokio::test]
async fn provably_stale_sandboxes_are_retired_first() {
    let first = policy("example.com");
    for labels in [
        // Named after the policy hash, before engagement ownership.
        [(BINDING_LABEL, "first")],
        [(ENGAGEMENT_LABEL, OWNER)],
    ] {
        let gateway = Fake::new();
        gateway.add("dcpt-older", &labels, first.clone());

        apply(&gateway, "first", &first).await.expect("reconciled");

        assert_eq!(
            gateway.calls(),
            ["delete dcpt-older".to_string(), format!("create {NAME}")]
        );
        assert_eq!(gateway.names(), [NAME]);
    }
}

#[tokio::test]
async fn unproven_ownership_blocks_the_engagement() {
    let first = policy("example.com");
    for (name, labels) in [
        ("dcpt-older", vec![(BINDING_LABEL, "another")]),
        (NAME, vec![(BINDING_LABEL, "first")]),
        (NAME, vec![(ENGAGEMENT_LABEL, "another-engagement")]),
        (NAME, vec![]),
    ] {
        let gateway = Fake::new();
        gateway.add(name, &labels, first.clone());

        let error = apply(&gateway, "first", &first).await.unwrap_err();

        assert!(error.contains(name), "{error}");
        assert!(gateway.calls().is_empty(), "{name}");
    }
}

#[tokio::test]
async fn other_owners_are_left_alone() {
    let first = policy("example.com");
    let gateway = Fake::new();
    gateway.add(
        "dcpt-neighbour",
        &[(ENGAGEMENT_LABEL, "another-engagement")],
        first.clone(),
    );
    gateway.add("dcptw-public", &[(BINDING_LABEL, "first")], first.clone());
    gateway.add("work-sandbox", &[(BINDING_LABEL, "first")], first.clone());
    gateway.add("dcpt-unlabelled", &[], first.clone());

    apply(&gateway, "first", &first).await.expect("created");

    assert_eq!(gateway.calls(), [format!("create {NAME}")]);
    assert_eq!(gateway.names().len(), 5);
}
