use uuid::Uuid;

use super::model::{
    ActorContext, Artifact, ArtifactDraft, ArtifactError, ArtifactKind, ArtifactRegistry,
    ArtifactRevision, CommitRequest, DraftUpdate, OperationReceipt, VERDICT_FIELDS,
};
use super::render::{canonical_content, render_artifact, sha256_hex};

pub fn get_artifact(
    registry: &ArtifactRegistry,
    document_uuid: Uuid,
) -> Result<&Artifact, ArtifactError> {
    registry
        .artifacts
        .get(&document_uuid.to_string())
        .ok_or_else(|| ArtifactError::new(format!("Unknown document UUID: {document_uuid}")))
}

pub fn list_artifacts(registry: &ArtifactRegistry, kind: Option<ArtifactKind>) -> Vec<&Artifact> {
    registry
        .artifacts
        .values()
        .filter(|artifact| kind.is_none_or(|kind| artifact.draft.kind == kind))
        .collect()
}

fn check_links(registry: &ArtifactRegistry, draft: &ArtifactDraft) -> Result<(), ArtifactError> {
    for link in &draft.links {
        if link.document_uuid == registry.information_log_uuid {
            let projection = registry
                .information_log
                .as_ref()
                .ok_or_else(|| ArtifactError::new("Information log has no committed projection"))?;
            if let Some(revision) = link.revision
                && !registry
                    .information_log_history
                    .iter()
                    .chain(std::iter::once(projection))
                    .any(|item| {
                        item.revision == revision
                            && link.content_hash.as_deref() == Some(item.markdown_sha256.as_str())
                    })
            {
                return Err(ArtifactError::new(
                    "Pinned information log reference does not match the committed projection",
                ));
            }
            continue;
        }
        let target = get_artifact(registry, link.document_uuid)?;
        if let Some(revision) = link.revision
            && (revision > target.revision()
                || target.revisions[(revision - 1) as usize].content_hash
                    != link.content_hash.as_deref().unwrap_or_default())
        {
            return Err(ArtifactError::new(
                "Pinned reference does not match a committed revision",
            ));
        }
    }
    Ok(())
}

fn replace(registry: &ArtifactRegistry, artifact: Artifact) -> ArtifactRegistry {
    let mut result = registry.clone();
    result
        .artifacts
        .insert(artifact.document_uuid.to_string(), artifact);
    result.materialized = false;
    result
}

pub fn create(
    registry: &ArtifactRegistry,
    draft: ArtifactDraft,
    operation_key: &str,
) -> Result<ArtifactRegistry, ArtifactError> {
    create_with_id(registry, draft, operation_key, Uuid::new_v4())
}

pub(super) fn create_with_id(
    registry: &ArtifactRegistry,
    draft: ArtifactDraft,
    operation_key: &str,
    document_uuid: Uuid,
) -> Result<ArtifactRegistry, ArtifactError> {
    registry.validate()?;
    draft.validate()?;
    if operation_key.is_empty() {
        return Err(ArtifactError::new("Creation requires an idempotency key"));
    }
    let fingerprint = format!("create:{}", sha256_hex(&canonical_content(&draft)?));
    if let Some(prior) = registry.operations.get(operation_key) {
        if prior.fingerprint != fingerprint {
            return Err(ArtifactError::new(
                "Idempotency key reused with different input",
            ));
        }
        return Ok(registry.clone());
    }
    check_links(registry, &draft)?;
    if draft.kind == ArtifactKind::AssessmentReport
        && !list_artifacts(registry, Some(draft.kind)).is_empty()
    {
        return Err(ArtifactError::new("Only one assessment report is allowed"));
    }
    let number = registry.next_numbers.get(&draft.kind).copied().unwrap_or(1);
    let next_number = number
        .checked_add(1)
        .ok_or_else(|| ArtifactError::new("Artifact number exhausted"))?;
    let kind = draft.kind;
    let artifact = Artifact {
        document_uuid,
        label: format!("{}-{number:02}", kind.label_prefix()),
        number,
        draft,
        draft_version: 1,
        revisions: vec![],
        aliases: vec![],
    };
    let mut result = replace(registry, artifact);
    result.next_numbers.insert(kind, next_number);
    result.operations.insert(
        operation_key.into(),
        OperationReceipt {
            fingerprint,
            document_uuid,
        },
    );
    Ok(result)
}

pub fn update_draft(
    registry: &ArtifactRegistry,
    update: DraftUpdate,
    context: &ActorContext,
) -> Result<ArtifactRegistry, ArtifactError> {
    registry.validate()?;
    context.validate()?;
    update.draft.validate()?;
    let artifact = get_artifact(registry, update.document_uuid)?;
    if artifact.draft_version != update.expected_draft_version {
        return Err(ArtifactError::new("Stale draft version"));
    }
    if artifact.draft.kind != update.draft.kind {
        return Err(ArtifactError::new("Document kind cannot change"));
    }
    check_links(registry, &update.draft)?;
    let mut draft = update.draft;
    if matches!(
        context.role.as_str(),
        "reporter" | "report_generator" | "finding_reporter"
    ) {
        let previous = artifact
            .revisions
            .last()
            .map_or(&artifact.draft, |revision| &revision.draft);
        draft
            .metadata
            .retain(|key, _| !VERDICT_FIELDS.contains(&key.as_str()));
        for (key, value) in &previous.metadata {
            if VERDICT_FIELDS.contains(&key.as_str()) {
                draft.metadata.insert(key.clone(), value.clone());
            }
        }
    }
    if draft == artifact.draft {
        return Ok(registry.clone());
    }
    let mut changed = artifact.clone();
    changed.draft = draft;
    changed.draft_version = changed
        .draft_version
        .checked_add(1)
        .ok_or_else(|| ArtifactError::new("Draft version exhausted"))?;
    Ok(replace(registry, changed))
}

pub fn commit(
    registry: &ArtifactRegistry,
    request: &CommitRequest,
    context: &ActorContext,
) -> Result<ArtifactRegistry, ArtifactError> {
    registry.validate()?;
    context.validate()?;
    if request.operation_key.is_empty() || request.reason.is_empty() {
        return Err(ArtifactError::new("Commit key and reason must be set"));
    }
    let artifact = get_artifact(registry, request.document_uuid)?;
    let request_json =
        serde_json::to_string(request).map_err(|error| ArtifactError::new(error.to_string()))?;
    let context_json =
        serde_json::to_string(context).map_err(|error| ArtifactError::new(error.to_string()))?;
    let fingerprint = format!(
        "commit:{}",
        sha256_hex(format!("{request_json}{context_json}").as_bytes())
    );
    if let Some(prior) = registry.operations.get(&request.operation_key) {
        if prior.fingerprint != fingerprint {
            return Err(ArtifactError::new(
                "Idempotency key reused with different input",
            ));
        }
        return Ok(registry.clone());
    }
    if artifact.revision() != request.expected_revision {
        return Err(ArtifactError::new("Stale committed revision"));
    }
    let content_hash = sha256_hex(&canonical_content(&artifact.draft)?);
    if matches!(
        context.role.as_str(),
        "reporter" | "report_generator" | "finding_reporter"
    ) && let Some(previous) = artifact.revisions.last()
        && VERDICT_FIELDS
            .iter()
            .any(|key| artifact.draft.metadata.get(*key) != previous.draft.metadata.get(*key))
    {
        return Err(ArtifactError::new(
            "Reporter cannot overwrite an independent verdict",
        ));
    }
    let mut changed = artifact.clone();
    if artifact.content_hash() != Some(content_hash.as_str()) {
        let revision = artifact
            .revision()
            .checked_add(1)
            .ok_or_else(|| ArtifactError::new("Artifact revision exhausted"))?;
        let markdown = render_artifact(artifact, revision, &content_hash)?;
        let relative_path = artifact.current_path()?;
        let markdown_sha256 = sha256_hex(markdown.as_bytes());
        changed.revisions.push(ArtifactRevision {
            schema_version: 2,
            previous_hash: artifact.content_hash().map(str::to_owned),
            markdown_sha256,
            document_uuid: artifact.document_uuid,
            revision,
            content_hash,
            draft: artifact.draft.clone(),
            relative_path: relative_path.clone(),
            markdown,
            author: context.clone(),
            reason: request.reason.clone(),
        });
        if let Some(previous) = artifact.revisions.last()
            && previous.relative_path != relative_path
        {
            let mut aliases = artifact.aliases.clone();
            if !aliases.contains(&previous.relative_path) {
                aliases.push(previous.relative_path.clone());
            }
            aliases.retain(|alias| alias != &relative_path);
            changed.aliases = aliases;
        }
    }
    let mut result = replace(registry, changed);
    result.operations.insert(
        request.operation_key.clone(),
        OperationReceipt {
            fingerprint,
            document_uuid: request.document_uuid,
        },
    );
    Ok(result)
}
