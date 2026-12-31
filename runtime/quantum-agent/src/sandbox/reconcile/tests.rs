use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::Mutex;

use openshell_sdk::raw::proto::{
    ObjectMeta, SandboxPolicyRevision, SandboxSpec, SandboxStatus, SandboxTemplate,
};
use serde_json::json;

use super::*;
use crate::sandbox::policy::compiled_to_proto;
use crate::sandbox::roe::{PolicyOptions, compile_openshell_policy};

const NAME: &str = "dcpt-engagement";
const OWNER: &str = "engagement-digest";
const IMAGE: &str = "registry.example/decepticon:tag";

#[derive(Clone, Copy)]
enum Update {
    Apply,
    Conflict,
    Fail,
    /// Accepted, but with a hash the sandbox then does not report.
    Diverge,
}

#[derive(Clone, Copy)]
enum Create {
    Ready,
    Refused,
    /// The sandbox exists but never becomes ready.
    Unready,
}

#[derive(Default)]
struct State {
    sandboxes: Vec<Sandbox>,
    live: HashMap<String, SandboxPolicy>,
    calls: Vec<String>,
    requests: Vec<UpdateConfigRequest>,
    /// Listed, then deleted before it is read.
    vanishes: bool,
    creates: VecDeque<Create>,
    updates: VecDeque<Update>,
    loads: VecDeque<PolicyStatus>,
    created: u32,
}

/// An in-memory gateway. `calls` records every mutation in order.
struct Fake {
    state: Mutex<State>,
    timeout: Duration,
    workspace: tempfile::TempDir,
}

impl Fake {
    fn new() -> Self {
        Self {
            state: Mutex::default(),
            timeout: Duration::from_secs(5),
            workspace: tempfile::tempdir().expect("engagement workspace"),
        }
    }

    fn record(&self) -> PathBuf {
        self.workspace.path().join("record")
    }

    /// Deletion by anything other than reconciliation, which never deletes.
    fn remove(&self, name: &str) {
        self.state().sandboxes.retain(|sandbox| {
            sandbox
                .metadata
                .as_ref()
                .is_none_or(|metadata| metadata.name != name)
        });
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
            spec: Some(SandboxSpec {
                template: Some(SandboxTemplate {
                    image: IMAGE.into(),
                    ..Default::default()
                }),
                ..Default::default()
            }),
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
                labels: metadata.labels.clone(),
            })
            .collect())
    }

    async fn get(&self, name: &str) -> Result<Option<Sandbox>, String> {
        let state = self.state();
        if state.vanishes {
            return Ok(None);
        }
        Ok(state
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

    async fn create(&self, request: raw::CreateSandboxRequest) -> Result<(), String> {
        let policy = request.spec.and_then(|spec| spec.policy).expect("policy");
        self.state().calls.push(format!("create {}", request.name));
        let outcome = self.state().creates.pop_front().unwrap_or(Create::Ready);
        if matches!(outcome, Create::Refused) {
            return Err("gateway refused".into());
        }
        self.add(&request.name, &[], policy);
        let mut state = self.state();
        let metadata = state
            .sandboxes
            .last_mut()
            .and_then(|sandbox| sandbox.metadata.as_mut())
            .expect("created sandbox");
        metadata.labels = request.labels;
        metadata.annotations = request.annotations;
        match outcome {
            Create::Unready => Err("did not become ready".into()),
            _ => Ok(()),
        }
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
    apply_image(gateway, binding, policy, IMAGE).await
}

async fn apply_image(
    gateway: &Fake,
    binding: &str,
    policy: &SandboxPolicy,
    image: &str,
) -> Result<(), String> {
    let record = gateway.record();
    let approved = Approved {
        workspace: "default",
        name: NAME,
        engagement: OWNER,
        binding,
        approval: binding,
        image,
        policy,
        record: &record,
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
    assert!(gateway.record().exists());
    gateway
}

fn set_phase(gateway: &Fake, phase: SandboxPhase) {
    gateway.state().sandboxes[0]
        .status
        .as_mut()
        .expect("status")
        .phase = phase as i32;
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
async fn a_difference_outside_the_network_rules_is_refused_and_the_sandbox_kept() {
    let gateway = running(&policy("example.com")).await;
    let before = gateway.metadata(NAME);
    let mut second = policy("example.com");
    second.process.as_mut().expect("process").run_as_user = "1001".into();

    let error = apply(&gateway, "second", &second).await.unwrap_err();

    assert!(error.contains("outside its network rules"), "{error}");
    assert!(error.contains("explicit operator reset"), "{error}");
    assert!(gateway.calls().is_empty());
    let after = gateway.metadata(NAME);
    assert_eq!(after.id, before.id);
    assert_eq!(after.annotations, before.annotations);
}

/// The unchanged approval matters too, since an upgrade changes only the image.
#[tokio::test]
async fn a_different_image_is_refused_and_the_sandbox_kept() {
    let first = policy("example.com");
    let gateway = running(&first).await;
    let before = gateway.metadata(NAME);

    for binding in ["first", "second"] {
        let error = apply_image(
            &gateway,
            binding,
            &first,
            "registry.example/decepticon:next",
        )
        .await
        .unwrap_err();

        assert!(error.contains("runs image"), "{error}");
    }

    assert!(gateway.calls().is_empty());
    assert_eq!(gateway.metadata(NAME).id, before.id);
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
async fn a_dead_sandbox_is_refused_and_kept() {
    for phase in [
        SandboxPhase::Error,
        SandboxPhase::Deleting,
        SandboxPhase::Stopped,
        SandboxPhase::Completed,
    ] {
        let gateway = running(&policy("example.com")).await;
        set_phase(&gateway, phase);

        for (binding, host) in [("first", "example.com"), ("second", "example.org")] {
            let error = apply(&gateway, binding, &policy(host)).await.unwrap_err();

            assert!(error.contains(&format!("{phase:?} phase")), "{error}");
        }

        assert!(gateway.calls().is_empty(), "{phase:?}");
        assert_eq!(gateway.names(), [NAME]);
    }
}

#[tokio::test]
async fn a_starting_sandbox_is_left_alone() {
    let gateway = running(&policy("example.com")).await;
    set_phase(&gateway, SandboxPhase::Provisioning);

    let error = apply(&gateway, "second", &policy("example.org"))
        .await
        .unwrap_err();

    assert!(error.contains("not ready"), "{error}");
    assert!(gateway.calls().is_empty());
}

#[tokio::test]
async fn a_missing_sandbox_is_not_created_again() {
    let gateway = running(&policy("example.com")).await;
    gateway.remove(NAME);

    for (binding, host) in [("first", "example.com"), ("second", "example.org")] {
        let error = apply(&gateway, binding, &policy(host)).await.unwrap_err();

        assert!(error.contains("is gone"), "{error}");
    }

    assert!(gateway.calls().is_empty());
    assert!(gateway.names().is_empty());
}

#[tokio::test]
async fn a_sandbox_deleted_while_being_revised_is_not_created_again() {
    let gateway = running(&policy("example.com")).await;
    gateway.state().vanishes = true;

    let error = apply(&gateway, "second", &policy("example.org"))
        .await
        .unwrap_err();

    assert!(error.contains("is gone"), "{error}");
    assert!(gateway.calls().is_empty());
}

/// The process stopped before it recorded the sandbox it had created.
#[tokio::test]
async fn an_unrecorded_sandbox_is_recorded_when_seen() {
    let first = policy("example.com");
    let gateway = Fake::new();
    gateway.add(NAME, &[(ENGAGEMENT_LABEL, OWNER)], first.clone());
    gateway.add("dcpt-older", &[(BINDING_LABEL, "first")], first.clone());

    apply(&gateway, "first", &first).await.unwrap_err();
    gateway.remove(NAME);
    gateway.remove("dcpt-older");
    let error = apply(&gateway, "first", &first).await.unwrap_err();

    assert!(error.contains("is gone"), "{error}");
    assert!(gateway.calls().is_empty());
}

#[tokio::test]
async fn only_a_sandbox_that_exists_stops_the_next_creation() {
    let first = policy("example.com");
    let gateway = Fake::new();
    gateway
        .state()
        .creates
        .extend([Create::Refused, Create::Unready]);

    apply(&gateway, "first", &first).await.unwrap_err();
    assert!(!gateway.record().exists());
    let error = apply(&gateway, "first", &first).await.unwrap_err();
    assert!(error.contains("did not become ready"), "{error}");
    gateway.remove(NAME);
    let error = apply(&gateway, "first", &first).await.unwrap_err();

    assert!(error.contains("is gone"), "{error}");
    assert_eq!(gateway.calls().len(), 2);
}

#[tokio::test]
async fn an_unwritable_record_is_an_error() {
    let gateway = Fake::new();
    std::fs::remove_dir(gateway.workspace.path()).expect("remove workspace");

    let error = apply(&gateway, "first", &policy("example.com"))
        .await
        .unwrap_err();

    assert!(error.contains("cannot be written"), "{error}");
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
async fn unproven_ownership_blocks_the_engagement() {
    let first = policy("example.com");
    for (name, labels) in [
        // Named after the policy hash, whether or not the binding is current.
        ("dcpt-older", vec![(BINDING_LABEL, "first")]),
        ("dcpt-older", vec![(BINDING_LABEL, "another")]),
        ("dcpt-older", vec![(ENGAGEMENT_LABEL, OWNER)]),
        (NAME, vec![(BINDING_LABEL, "first")]),
        (NAME, vec![(ENGAGEMENT_LABEL, "another-engagement")]),
        (NAME, vec![]),
    ] {
        let gateway = Fake::new();
        gateway.add(name, &labels, first.clone());

        let error = apply(&gateway, "first", &first).await.unwrap_err();

        assert!(error.contains(name), "{error}");
        assert!(error.contains("cannot be proven"), "{error}");
        assert!(gateway.calls().is_empty(), "{name}");
        assert_eq!(gateway.names(), [name]);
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
