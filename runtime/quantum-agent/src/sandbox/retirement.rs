//! Gateway inventory is the durable source of engagement generations.
use super::provision::{ENGAGEMENT_KIND, KIND_LABEL, WORK_LABEL};
use openshell_sdk::{DeleteOptions, OpenShellClient, raw};
use raw::proto::Sandbox;
use std::{collections::HashSet, time::Duration};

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
            return Err(format!(
                "Legacy OpenShell engagement sandbox {} lacks work ownership; operator cleanup is required",
                metadata.name
            ));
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
    let scoped = client.workspace(workspace);
    for _ in 0..3 {
        let observed = inventory(client, workspace).await?;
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
        for sandbox in stale {
            let id = &sandbox.metadata.as_ref().unwrap().id;
            let deleted = tokio::time::timeout(
                RPC_TIMEOUT,
                scoped.delete_sandbox(
                    &sandbox.metadata.as_ref().unwrap().name,
                    DeleteOptions {
                        allow_missing: true,
                    },
                ),
            )
            .await
            .map_err(|_| "OpenShell deletion timed out; outcome unknown")?
            .map_err(|_| "OpenShell deletion failed; outcome unknown")?;
            if deleted
                .sandbox_id
                .as_deref()
                .is_some_and(|actual| actual != id)
            {
                return Err("OpenShell deletion targeted another sandbox generation".into());
            }
            tokio::time::timeout(
                DELETE_TIMEOUT,
                scoped.wait_deleted(
                    &sandbox.metadata.as_ref().unwrap().name,
                    DELETE_TIMEOUT,
                    None,
                ),
            )
            .await
            .map_err(|_| "OpenShell sandbox deletion was not observed")?
            .map_err(|_| "OpenShell sandbox deletion was not observed")?;
        }
    }
    Err("OpenShell owned sandbox inventory did not converge".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use openshell_sdk::raw::proto::ObjectMeta;
    use std::collections::HashMap;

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
    fn rejects_legacy_collision_and_ambiguous_inventory() {
        assert!(
            owned_sandboxes(
                &[sandbox("dcpt-old", "1", None)],
                "default",
                "work",
                "dcpt-new",
                "desired"
            )
            .is_err()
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
}
