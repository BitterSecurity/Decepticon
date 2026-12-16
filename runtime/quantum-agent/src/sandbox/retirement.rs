//! Gateway inventory is the durable source of engagement generations.
use super::provision::{ENGAGEMENT_KIND, KIND_LABEL, WORK_LABEL};
use openshell_sdk::{DeleteOptions, OpenShellClient, raw};
use raw::proto::Sandbox;
use std::{collections::HashSet, future::Future, time::Duration};

const BINDING_LABEL: &str = "decepticon-binding";
const RPC_TIMEOUT: Duration = Duration::from_secs(30);
const DELETE_TIMEOUT: Duration = Duration::from_secs(120);

async fn inventory(client: &OpenShellClient, workspace: &str) -> Result<Vec<Sandbox>, String> {
    let mut grpc = client
        .raw_grpc_fresh()
        .await
        .map_err(|_| "OpenShell inventory authentication unavailable")?;
    let mut token = String::new();
    let mut result = Vec::new();
    for _ in 0..10 {
        let response = tokio::time::timeout(
            RPC_TIMEOUT,
            grpc.list_sandboxes(raw::ListSandboxesRequest {
                workspace_scope: Some(raw::proto::workspace_selector(workspace)),
                page_size: 1000,
                page_token: token,
                label_selector: String::new(),
            }),
        )
        .await
        .map_err(|_| "OpenShell inventory timed out")?
        .map_err(|_| "OpenShell inventory failed")?
        .into_inner();
        result.extend(response.sandboxes);
        token = response.next_page_token;
        if token.is_empty() {
            return Ok(result);
        }
    }
    Err("OpenShell inventory exceeds bounded pagination".into())
}

fn owned_sandboxes<'a>(
    sandboxes: &'a [Sandbox],
    workspace: &str,
    owner: &str,
    desired: &str,
    binding: &str,
) -> Result<Vec<&'a Sandbox>, String> {
    let mut owned = Vec::new();
    let mut names = HashSet::new();
    let mut ids = HashSet::new();
    for sandbox in sandboxes {
        let metadata = sandbox
            .metadata
            .as_ref()
            .ok_or("OpenShell inventory has missing metadata")?;
        if metadata.workspace != workspace || metadata.name.is_empty() || metadata.id.is_empty() {
            return Err("OpenShell inventory has inconsistent sandbox identity".into());
        }
        if !names.insert(&metadata.name) || !ids.insert(&metadata.id) {
            return Err("OpenShell inventory has duplicate sandbox identity".into());
        }
        let labels = &metadata.labels;
        if metadata.name.starts_with("dcpt-")
            && labels.contains_key(BINDING_LABEL)
            && !labels.contains_key(WORK_LABEL)
        {
            // Retire provably owned generations first. Report this ambiguity
            // after reconciliation, before admitting any replacement.
            continue;
        }
        if metadata.name == desired && labels.get(WORK_LABEL).map(String::as_str) != Some(owner) {
            return Err("OpenShell desired sandbox name belongs to another owner".into());
        }
        if metadata.name == desired
            && labels.get(BINDING_LABEL).map(String::as_str) != Some(binding)
        {
            return Err("OpenShell desired sandbox name has a conflicting binding".into());
        }
        if labels.get(WORK_LABEL).map(String::as_str) != Some(owner) {
            continue;
        }
        if labels.get(KIND_LABEL).map(String::as_str) != Some(ENGAGEMENT_KIND)
            || !labels.contains_key(BINDING_LABEL)
            || metadata.id.is_empty()
        {
            return Err("OpenShell owned sandbox has incomplete identity".into());
        }
        owned.push(sandbox);
    }
    Ok(owned)
}

pub(crate) async fn reconcile(
    client: &OpenShellClient,
    workspace: &str,
    owner: &str,
    desired: &str,
    binding: &str,
) -> Result<Option<String>, String> {
    reconcile_gateway(
        &SdkGateway { client, workspace },
        workspace,
        owner,
        desired,
        binding,
    )
    .await
}

pub(crate) async fn retire_all(
    client: &OpenShellClient,
    workspace: &str,
    owner: &str,
) -> Result<(), String> {
    retire_all_gateway(&SdkGateway { client, workspace }, workspace, owner).await
}

trait Gateway: Sync {
    fn list(&self) -> impl Future<Output = Result<Vec<Sandbox>, String>> + Send;
    fn delete(&self, name: &str) -> impl Future<Output = Result<Option<String>, String>> + Send;
    fn wait_deleted(&self, name: &str) -> impl Future<Output = Result<(), String>> + Send;
}

struct SdkGateway<'a> {
    client: &'a OpenShellClient,
    workspace: &'a str,
}

impl Gateway for SdkGateway<'_> {
    async fn list(&self) -> Result<Vec<Sandbox>, String> {
        inventory(self.client, self.workspace).await
    }

    async fn delete(&self, name: &str) -> Result<Option<String>, String> {
        let scoped = self.client.workspace(self.workspace);
        let deleted = tokio::time::timeout(
            RPC_TIMEOUT,
            scoped.delete_sandbox(
                name,
                DeleteOptions {
                    allow_missing: true,
                },
            ),
        )
        .await
        .map_err(|_| "OpenShell deletion timed out; outcome unknown")?
        .map_err(|_| "OpenShell deletion failed; outcome unknown")?;
        Ok(deleted.sandbox_id)
    }

    async fn wait_deleted(&self, name: &str) -> Result<(), String> {
        let scoped = self.client.workspace(self.workspace);
        tokio::time::timeout(
            DELETE_TIMEOUT,
            scoped.wait_deleted(name, DELETE_TIMEOUT, None),
        )
        .await
        .map_err(|_| "OpenShell sandbox deletion was not observed")?
        .map_err(|_| "OpenShell sandbox deletion was not observed".to_string())
    }
}

async fn reconcile_gateway<G: Gateway>(
    gateway: &G,
    workspace: &str,
    owner: &str,
    desired: &str,
    binding: &str,
) -> Result<Option<String>, String> {
    for _ in 0..3 {
        let observed = gateway.list().await?;
        let owned = owned_sandboxes(&observed, workspace, owner, desired, binding)?;
        if owned
            .iter()
            .filter(|sandbox| sandbox.metadata.as_ref().unwrap().name == desired)
            .count()
            > 1
        {
            return Err("OpenShell inventory has duplicate desired sandboxes".into());
        }
        let stale: Vec<_> = owned
            .into_iter()
            .filter(|sandbox| {
                sandbox.metadata.as_ref().unwrap().name != desired
                    || sandbox
                        .metadata
                        .as_ref()
                        .unwrap()
                        .labels
                        .get(BINDING_LABEL)
                        .map(String::as_str)
                        != Some(binding)
            })
            .collect();
        if stale.is_empty() {
            if let Some(legacy) = observed.iter().find_map(|sandbox| {
                let meta = sandbox.metadata.as_ref()?;
                (meta.name.starts_with("dcpt-")
                    && meta.labels.contains_key(BINDING_LABEL)
                    && !meta.labels.contains_key(WORK_LABEL))
                .then_some(meta.name.as_str())
            }) {
                return Err(format!(
                    "Legacy OpenShell engagement sandbox {legacy} lacks work ownership; operator cleanup is required"
                ));
            }
            return Ok(observed
                .iter()
                .find(|sandbox| {
                    sandbox
                        .metadata
                        .as_ref()
                        .is_some_and(|meta| meta.name == desired)
                })
                .and_then(|sandbox| sandbox.metadata.as_ref().map(|meta| meta.id.clone())));
        }
        let mut failures = Vec::new();
        for sandbox in stale {
            let id = &sandbox.metadata.as_ref().unwrap().id;
            let name = &sandbox.metadata.as_ref().unwrap().name;
            match gateway.delete(name).await {
                Ok(deleted) if deleted.as_deref().is_some_and(|actual| actual != id) => {
                    failures
                        .push("OpenShell deletion targeted another sandbox generation".to_string());
                }
                Ok(_) => {
                    if let Err(error) = gateway.wait_deleted(name).await {
                        failures.push(error);
                    }
                }
                Err(error) => failures.push(error),
            }
        }
        if let Some(first) = failures.first() {
            return Err(format!(
                "OpenShell retirement failed for {} owned sandbox(es): {first}",
                failures.len()
            ));
        }
    }
    Err("OpenShell owned sandbox inventory did not converge".into())
}

async fn retire_all_gateway<G: Gateway>(
    gateway: &G,
    workspace: &str,
    owner: &str,
) -> Result<(), String> {
    reconcile_gateway(gateway, workspace, owner, "", "").await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use openshell_sdk::raw::proto::ObjectMeta;
    use std::{collections::HashMap, sync::Arc};
    use tokio::sync::{Mutex, Semaphore};

    fn sandbox(name: &str, id: &str, owner: Option<&str>) -> Sandbox {
        let mut labels = HashMap::from([(BINDING_LABEL.into(), "old".into())]);
        if let Some(owner) = owner {
            labels.insert(WORK_LABEL.into(), owner.into());
            labels.insert(KIND_LABEL.into(), ENGAGEMENT_KIND.into());
        }
        Sandbox {
            metadata: Some(ObjectMeta {
                id: id.into(),
                name: name.into(),
                workspace: "default".into(),
                labels,
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    #[test]
    fn defers_legacy_report_but_rejects_collisions_and_ambiguity() {
        assert!(
            owned_sandboxes(
                &[sandbox("dcpt-old", "1", None)],
                "default",
                "work",
                "dcpt-new",
                "desired"
            )
            .unwrap()
            .is_empty()
        );
        assert!(
            owned_sandboxes(
                &[sandbox("dcpt-new", "2", Some("other"))],
                "default",
                "work",
                "dcpt-new",
                "desired"
            )
            .is_err()
        );
        assert!(
            owned_sandboxes(
                &[sandbox("dcpt-new", "2", Some("work"))],
                "default",
                "work",
                "dcpt-new",
                "desired"
            )
            .is_err()
        );
        let duplicate = sandbox("dcpt-old", "1", Some("work"));
        assert!(
            owned_sandboxes(
                &[duplicate.clone(), duplicate],
                "default",
                "work",
                "dcpt-new",
                "desired"
            )
            .is_err()
        );
        assert_eq!(
            owned_sandboxes(
                &[sandbox("dcptw-public", "3", None)],
                "default",
                "work",
                "dcpt-new",
                "desired"
            )
            .unwrap()
            .len(),
            0
        );
    }

    struct FakeGateway {
        sandboxes: Mutex<Vec<Sandbox>>,
        accepted: Mutex<Vec<String>>,
        accepted_gate: Arc<Semaphore>,
        deletion_gate: Arc<Semaphore>,
        fail_wait: bool,
        fail_wait_name: Option<&'static str>,
    }

    impl FakeGateway {
        fn new(sandboxes: Vec<Sandbox>, fail_wait: bool) -> Self {
            Self {
                sandboxes: Mutex::new(sandboxes),
                accepted: Mutex::new(Vec::new()),
                accepted_gate: Arc::new(Semaphore::new(0)),
                deletion_gate: Arc::new(Semaphore::new(0)),
                fail_wait,
                fail_wait_name: None,
            }
        }
    }

    impl Gateway for FakeGateway {
        async fn list(&self) -> Result<Vec<Sandbox>, String> {
            Ok(self.sandboxes.lock().await.clone())
        }
        async fn delete(&self, name: &str) -> Result<Option<String>, String> {
            self.accepted.lock().await.push(name.into());
            self.accepted_gate.add_permits(1);
            Ok(self
                .sandboxes
                .lock()
                .await
                .iter()
                .find(|item| item.metadata.as_ref().is_some_and(|meta| meta.name == name))
                .and_then(|item| item.metadata.as_ref().map(|meta| meta.id.clone())))
        }
        async fn wait_deleted(&self, name: &str) -> Result<(), String> {
            if self.fail_wait || self.fail_wait_name == Some(name) {
                return Err("deletion was not observed".into());
            }
            let permit = self
                .deletion_gate
                .acquire()
                .await
                .map_err(|_| "test gate closed")?;
            permit.forget();
            self.sandboxes
                .lock()
                .await
                .retain(|item| item.metadata.as_ref().is_none_or(|meta| meta.name != name));
            Ok(())
        }
    }

    #[tokio::test]
    async fn accepted_deletion_does_not_admit_until_both_generations_disappear() {
        let gateway = Arc::new(FakeGateway::new(
            vec![
                sandbox("dcpt-old-a", "old-a", Some("work")),
                sandbox("dcpt-old-b", "old-b", Some("work")),
                sandbox("dcptw-public", "public", None),
                sandbox("dcpt-other", "other", Some("other")),
            ],
            false,
        ));
        let controller = async {
            tokio::time::timeout(Duration::from_secs(2), gateway.accepted_gate.acquire())
                .await
                .unwrap()
                .unwrap()
                .forget();
            assert_eq!(gateway.accepted.lock().await.len(), 1);
            assert_eq!(
                gateway.sandboxes.lock().await.len(),
                4,
                "accepted deletion remains live"
            );
            gateway.deletion_gate.add_permits(1);
            tokio::time::timeout(Duration::from_secs(2), gateway.accepted_gate.acquire())
                .await
                .unwrap()
                .unwrap()
                .forget();
            assert_eq!(gateway.accepted.lock().await.len(), 2);
            assert_eq!(
                gateway.sandboxes.lock().await.len(),
                3,
                "second generation remains live"
            );
            gateway.deletion_gate.add_permits(1);
        };
        let (result, ()) = tokio::join!(
            reconcile_gateway(gateway.as_ref(), "default", "work", "dcpt-new", "desired"),
            controller
        );
        assert_eq!(result.unwrap(), None);
        let remaining = gateway.sandboxes.lock().await.clone();
        assert_eq!(
            remaining.len(),
            2,
            "foreign and public-web sandboxes survive"
        );
        assert_eq!(
            gateway.accepted.lock().await.as_slice(),
            ["dcpt-old-a", "dcpt-old-b"]
        );
        // Re-entry uses gateway state alone, with no local binding cache.
        assert_eq!(
            reconcile_gateway(gateway.as_ref(), "default", "work", "dcpt-new", "desired")
                .await
                .unwrap(),
            None
        );
    }

    #[tokio::test]
    async fn uncertain_deletion_blocks_replacement_and_preserves_old_generation() {
        let gateway = FakeGateway::new(vec![sandbox("dcpt-old", "old", Some("work"))], true);
        assert!(
            reconcile_gateway(&gateway, "default", "work", "dcpt-new", "desired")
                .await
                .is_err()
        );
        assert_eq!(gateway.accepted.lock().await.as_slice(), ["dcpt-old"]);
        assert_eq!(gateway.sandboxes.lock().await.len(), 1);
    }

    #[tokio::test]
    async fn invalid_policy_retires_all_owned_even_with_unrelated_legacy() {
        let gateway = FakeGateway::new(
            vec![
                sandbox("dcpt-owned-a", "a", Some("work")),
                sandbox("dcpt-owned-b", "b", Some("work")),
                sandbox("dcpt-legacy", "legacy", None),
                sandbox("dcptw-public", "public", None),
                sandbox("dcpt-foreign", "foreign", Some("other")),
            ],
            false,
        );
        gateway.deletion_gate.add_permits(2);
        let error = retire_all_gateway(&gateway, "default", "work")
            .await
            .unwrap_err();
        assert!(error.contains("dcpt-legacy"));
        assert_eq!(
            gateway.accepted.lock().await.as_slice(),
            ["dcpt-owned-a", "dcpt-owned-b"]
        );
        let remaining = gateway.sandboxes.lock().await.clone();
        assert_eq!(
            remaining.len(),
            3,
            "legacy, public-web and foreign remain untouched"
        );
        assert!(remaining.iter().all(|item| {
            item.metadata
                .as_ref()
                .is_some_and(|meta| meta.name != "dcpt-owned-a" && meta.name != "dcpt-owned-b")
        }));
    }

    #[tokio::test]
    async fn invalid_policy_with_uncertain_delete_never_reports_retirement() {
        let gateway = FakeGateway::new(vec![sandbox("dcpt-owned", "old", Some("work"))], true);
        assert!(
            retire_all_gateway(&gateway, "default", "work")
                .await
                .is_err()
        );
        assert_eq!(gateway.sandboxes.lock().await.len(), 1);
    }

    #[tokio::test]
    async fn invalid_policy_retires_owned_generation_without_legacy() {
        let gateway = FakeGateway::new(
            vec![
                sandbox("dcpt-owned", "old", Some("work")),
                sandbox("dcpt-foreign", "foreign", Some("other")),
            ],
            false,
        );
        gateway.deletion_gate.add_permits(1);
        retire_all_gateway(&gateway, "default", "work")
            .await
            .unwrap();
        let remaining = gateway.sandboxes.lock().await.clone();
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].metadata.as_ref().unwrap().name, "dcpt-foreign");
    }

    #[tokio::test]
    async fn normal_rotation_retires_owned_before_reporting_unrelated_legacy() {
        let gateway = FakeGateway::new(
            vec![
                sandbox("dcpt-owned-old", "old", Some("work")),
                sandbox("dcpt-unrelated-legacy", "legacy", None),
                sandbox("dcptw-public", "public", None),
            ],
            false,
        );
        gateway.deletion_gate.add_permits(1);
        let error = reconcile_gateway(&gateway, "default", "work", "dcpt-new", "desired")
            .await
            .unwrap_err();
        assert!(error.contains("dcpt-unrelated-legacy"));
        assert_eq!(gateway.accepted.lock().await.as_slice(), ["dcpt-owned-old"]);
        let remaining = gateway.sandboxes.lock().await.clone();
        assert_eq!(remaining.len(), 2);
        assert!(remaining.iter().all(|item| {
            item.metadata
                .as_ref()
                .is_some_and(|meta| meta.name != "dcpt-owned-old")
        }));
    }

    #[tokio::test]
    async fn failed_first_wait_does_not_skip_other_owned_generation() {
        let mut gateway = FakeGateway::new(
            vec![
                sandbox("dcpt-old-a", "a", Some("work")),
                sandbox("dcpt-old-b", "b", Some("work")),
            ],
            false,
        );
        gateway.fail_wait_name = Some("dcpt-old-a");
        gateway.deletion_gate.add_permits(1);
        let error = retire_all_gateway(&gateway, "default", "work")
            .await
            .unwrap_err();
        assert!(error.contains("1 owned sandbox"));
        assert_eq!(
            gateway.accepted.lock().await.as_slice(),
            ["dcpt-old-a", "dcpt-old-b"]
        );
        let remaining = gateway.sandboxes.lock().await.clone();
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].metadata.as_ref().unwrap().name, "dcpt-old-a");
    }
}
