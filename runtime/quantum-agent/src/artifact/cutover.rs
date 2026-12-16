use super::ArtifactRegistry;
use super::prepare_artifact_views;
use super::workspace_authority::{Authority, BeginPublication, Snapshot, WorkspaceKey};
use crate::sandbox::client::SandboxDaemonClient;

pub async fn publish_registry_to_authority(
    authority: &mut Authority,
    key: &WorkspaceKey,
    expected_revision: i64,
    operation_key: &str,
    registry: &ArtifactRegistry,
    client: &SandboxDaemonClient,
) -> Result<Snapshot, String> {
    let (published, views) = prepare_artifact_views(registry)?;
    match authority
        .begin_publication(
            key,
            expected_revision,
            operation_key,
            &published,
            views.manifest(),
        )
        .await?
    {
        BeginPublication::Pending(snapshot) => {
            authority
                .publish_and_mark_ready(key, snapshot.revision, &views, client)
                .await?;
        }
        BeginPublication::AlreadyReady(revision) => {
            views.publish_immutable(client, key, revision).await?;
        }
    }
    let ready = authority
        .read_ready(key)
        .await?
        .ok_or("Artifact publication has no ready revision")?;
    if ready.snapshot.registry != published || ready.manifest != *views.manifest() {
        return Err("Ready artifact publication differs from the requested operation".into());
    }
    Ok(ready.snapshot)
}

pub async fn recover_pending_publication(
    authority: &mut Authority,
    key: &WorkspaceKey,
    client: &SandboxDaemonClient,
) -> Result<Option<Snapshot>, String> {
    let Some(pending) = authority.read_pending(key).await? else {
        return Ok(None);
    };
    let (published, views) = prepare_artifact_views(&pending.snapshot.registry)?;
    if published != pending.snapshot.registry || views.manifest() != &pending.manifest {
        return Err("Pending artifact views cannot be regenerated from the stored registry".into());
    }
    authority
        .publish_and_mark_ready(key, pending.snapshot.revision, &views, client)
        .await?;
    Ok(Some(pending.snapshot))
}
