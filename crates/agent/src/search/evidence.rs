use std::collections::HashSet;

use indexmap::IndexMap;
use quantum_agent_harness::backends::BackendCx;
use quantum_agent_harness::prelude::BackendRef;
use serde_json::Value;
use sha2::{Digest, Sha256};

use uuid::Uuid;

use super::specialist_return::is_verifier_writer;
use crate::artifact::{
    Artifact, ArtifactDraft, ArtifactError, ArtifactKind, ArtifactRegistry, ArtifactRevision,
    Severity, canonical_content, sha256_hex,
};
use crate::reporting::quality::{candidate_evidence_paths, check_finding_content};

const ATTESTATION: &str = "__decepticon_candidate_attestation";

const EVIDENCE_ROOTS: [&str; 4] = [
    "findings/evidence/",
    "recon/evidence/",
    "exploit/evidence/",
    "evidence/",
];
const EVIDENCE_FIELDS: [&str; 4] = [
    "evidence_pointer",
    "evidence_manifest",
    "affected_target",
    "affected_component",
];

fn artifact_error(message: impl Into<String>) -> ArtifactError {
    ArtifactError(message.into())
}

pub(crate) fn workspace_file(relative: &str) -> String {
    format!("/workspace/{relative}")
}

pub(crate) fn evidence_relative(path: &str) -> Result<String, ArtifactError> {
    let trimmed = path.trim().trim_start_matches('/');
    let relative = trimmed
        .strip_prefix("workspace/")
        .unwrap_or(trimmed)
        .replace('\\', "/");
    if relative.is_empty()
        || relative
            .split('/')
            .any(|part| part.is_empty() || part == "." || part == "..")
        || !EVIDENCE_ROOTS.iter().any(|root| relative.starts_with(root))
    {
        return Err(artifact_error(
            "path must be inside an engagement evidence directory",
        ));
    }
    Ok(relative)
}

pub(crate) async fn download_bytes(
    backend: &BackendRef,
    cx: &mut BackendCx,
    path: &str,
) -> Result<Vec<u8>, ArtifactError> {
    let paths = [path.to_string()];
    let responses = backend.download_files(cx, &paths).await;
    if responses.len() != 1 || responses[0].error.is_some() {
        return Err(artifact_error(format!(
            "Missing exact evidence bytes: {path}"
        )));
    }
    responses[0]
        .content
        .clone()
        .ok_or_else(|| artifact_error(format!("Missing exact evidence bytes: {path}")))
}

pub(crate) async fn evidence_hashes(
    draft: &ArtifactDraft,
    backend: &BackendRef,
    cx: &mut BackendCx,
) -> Result<IndexMap<String, String>, ArtifactError> {
    let mut paths = Vec::new();
    if let Some(pointer) = draft
        .metadata
        .get("evidence_pointer")
        .and_then(Value::as_str)
    {
        paths.push(pointer.to_string());
    }
    if let Some(manifest) = draft
        .metadata
        .get("evidence_manifest")
        .and_then(Value::as_array)
    {
        for item in manifest {
            if let Some(path) = item.get("path").and_then(Value::as_str) {
                paths.push(path.to_string());
            }
        }
    }
    let mut hashes = IndexMap::new();
    for path in paths {
        let relative = evidence_relative(&path)?;
        if hashes.contains_key(&relative) {
            continue;
        }
        let bytes = download_bytes(backend, cx, &workspace_file(&relative))
            .await
            .map_err(|_| artifact_error(format!("Missing exact evidence bytes: {relative}")))?;
        hashes.insert(relative, format!("{:x}", Sha256::digest(&bytes)));
    }
    Ok(hashes)
}

fn hashes_present(value: Option<&Value>) -> bool {
    match value {
        Some(Value::Object(map)) => !map.is_empty(),
        Some(Value::Array(items)) => !items.is_empty(),
        Some(Value::String(text)) => !text.is_empty(),
        Some(Value::Null) | None => false,
        Some(_) => true,
    }
}

fn hashes_match(stored: &Value, live: &IndexMap<String, String>) -> bool {
    let Some(map) = stored.as_object() else {
        return false;
    };
    map.len() == live.len()
        && live
            .iter()
            .all(|(path, digest)| map.get(path).and_then(Value::as_str) == Some(digest.as_str()))
}

fn high_or_critical(severity: Option<Severity>) -> bool {
    matches!(severity, Some(Severity::High | Severity::Critical))
}

fn cvss_at_least_seven(score: Option<&Value>) -> bool {
    match score {
        Some(Value::Number(number)) => number.as_f64().is_some_and(|value| value >= 7.0),
        _ => false,
    }
}

async fn finding_content_clean(
    artifact: &Artifact,
    markdown: &str,
    backend: &BackendRef,
    cx: &mut BackendCx,
) -> Result<bool, String> {
    let path = artifact.current_path().map_err(|error| error.to_string())?;
    let mut existing = HashSet::new();
    for reference in candidate_evidence_paths(markdown) {
        let result = backend
            .read(cx, &workspace_file(&reference), 0, 1)
            .await
            .ok();
        if result.is_some_and(|read| read.error.is_none() && read.content.is_some()) {
            existing.insert(reference);
        }
    }
    Ok(check_finding_content(&path, markdown, |reference| existing.contains(reference)).is_empty())
}

fn metadata_equal(left: &ArtifactDraft, right: &ArtifactDraft, key: &str) -> bool {
    left.metadata.get(key) == right.metadata.get(key)
}

pub(crate) async fn qualifying_findings(
    registry: &ArtifactRegistry,
    backend: &BackendRef,
    cx: &mut BackendCx,
    run_id: &str,
    scope_digest: Option<&str>,
) -> Result<Vec<String>, String> {
    let mut matches = Vec::new();
    for artifact in registry.artifacts.values() {
        if artifact.draft.kind != ArtifactKind::Finding || artifact.revisions.is_empty() {
            continue;
        }
        let latest = artifact.revisions.last().expect("checked revisions");
        let draft = &latest.draft;
        let Some(verified_revision) = artifact
            .revisions
            .iter()
            .rev()
            .find(|revision| is_verifier_writer(&revision.author.role))
        else {
            continue;
        };
        if verified_revision.draft.metadata.get("verification_status")
            != Some(&Value::from("verified"))
        {
            continue;
        }
        if !verified_revision
            .author
            .actor
            .starts_with(&format!("{run_id}:"))
        {
            continue;
        }
        let verified = &verified_revision.draft;
        let stored_scope = verified.metadata.get("verified_scope_digest");
        let scope_matches = match (stored_scope, scope_digest) {
            (None | Some(Value::Null), None) => true,
            (Some(Value::String(stored)), Some(expected)) => stored == expected,
            _ => false,
        };
        if !scope_matches {
            continue;
        }
        let stored_hashes = verified.metadata.get("verified_evidence_hashes");
        if !hashes_present(stored_hashes) {
            continue;
        }
        let live = evidence_hashes(draft, backend, cx)
            .await
            .map_err(|error| error.to_string())?;
        if !hashes_match(stored_hashes.expect("present hashes"), &live) {
            continue;
        }
        if draft.metadata.get("verification_status") != Some(&Value::from("verified"))
            || draft.metadata.get("result_kind") != Some(&Value::from("vulnerability"))
        {
            continue;
        }
        if !high_or_critical(draft.severity) || !high_or_critical(verified.severity) {
            continue;
        }
        if draft.severity == Some(Severity::Critical)
            && verified.severity != Some(Severity::Critical)
        {
            continue;
        }
        if EVIDENCE_FIELDS
            .iter()
            .any(|key| !metadata_equal(draft, verified, key))
        {
            continue;
        }
        if !cvss_at_least_seven(draft.metadata.get("cvss_score")) {
            continue;
        }
        if !finding_content_clean(artifact, &latest.markdown, backend, cx).await? {
            continue;
        }
        matches.push(artifact.document_uuid.to_string());
    }
    Ok(matches)
}

pub(crate) fn candidate_claim_hash(draft: &ArtifactDraft) -> Result<String, ArtifactError> {
    let mut claim = draft.clone();
    claim.metadata.shift_remove("status");
    Ok(sha256_hex(&canonical_content(&claim)?))
}

struct CandidateReference {
    document_uuid: Uuid,
    revision: u64,
    content_hash: String,
}

struct CandidateAttestation {
    candidate: CandidateReference,
    claim_sha256: String,
}

fn hex_digest(value: Option<&Value>) -> Option<String> {
    let text = value.and_then(Value::as_str)?;
    if text.len() == 64
        && text
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
    {
        Some(text.to_string())
    } else {
        None
    }
}

fn parse_candidate_reference(value: &Value) -> Option<CandidateReference> {
    let object = value.as_object()?;
    if object.len() != 3 {
        return None;
    }
    let document_uuid = object
        .get("document_uuid")
        .and_then(Value::as_str)
        .and_then(|raw| Uuid::parse_str(raw).ok())?;
    let revision = object
        .get("revision")
        .and_then(Value::as_u64)
        .filter(|revision| *revision >= 1)?;
    let content_hash = hex_digest(object.get("content_hash"))?;
    Some(CandidateReference {
        document_uuid,
        revision,
        content_hash,
    })
}

fn parse_candidate_attestation(value: Option<&Value>) -> Option<CandidateAttestation> {
    let object = value?.as_object()?;
    if object.len() != 3 || object.get("version") != Some(&Value::from(1)) {
        return None;
    }
    Some(CandidateAttestation {
        candidate: parse_candidate_reference(object.get("candidate")?)?,
        claim_sha256: hex_digest(object.get("claim_sha256"))?,
    })
}

fn reference_json(reference: &CandidateReference) -> Value {
    serde_json::json!({
        "document_uuid": reference.document_uuid,
        "revision": reference.revision,
        "content_hash": reference.content_hash,
    })
}

fn last_verifier_revision(artifact: &Artifact) -> Option<&ArtifactRevision> {
    artifact
        .revisions
        .iter()
        .rev()
        .find(|revision| is_verifier_writer(&revision.author.role))
}

fn scope_matches(stored: Option<&Value>, expected: &str) -> bool {
    stored.and_then(Value::as_str) == Some(expected)
}

async fn verified_finding(
    artifact: &Artifact,
    backend: &BackendRef,
    cx: &mut BackendCx,
    run_id: &str,
    scope_digest: &str,
) -> bool {
    if artifact.draft.kind != ArtifactKind::Finding || artifact.revisions.is_empty() {
        return false;
    }
    let latest = artifact.revisions.last().expect("checked revisions");
    if artifact.draft != latest.draft {
        return false;
    }
    let Some(verified) = last_verifier_revision(artifact) else {
        return false;
    };
    if verified.draft.metadata.get("verification_status") != Some(&Value::from("verified")) {
        return false;
    }
    if latest.draft.title != verified.draft.title
        || latest.draft.slug != verified.draft.slug
        || latest.draft.severity != verified.draft.severity
        || latest.draft.body != verified.draft.body
    {
        return false;
    }
    if !verified.author.actor.starts_with(&format!("{run_id}:")) {
        return false;
    }
    if !scope_matches(
        verified.draft.metadata.get("verified_scope_digest"),
        scope_digest,
    ) {
        return false;
    }
    let Ok(live) = evidence_hashes(&latest.draft, backend, cx).await else {
        return false;
    };
    let stored_hashes = verified.draft.metadata.get("verified_evidence_hashes");
    if !hashes_present(stored_hashes)
        || !hashes_match(stored_hashes.expect("present hashes"), &live)
    {
        return false;
    }
    if latest.draft.metadata.get("verification_status") != Some(&Value::from("verified"))
        || latest.draft.metadata.get("result_kind") != Some(&Value::from("vulnerability"))
    {
        return false;
    }
    if EVIDENCE_FIELDS
        .iter()
        .any(|key| !metadata_equal(&latest.draft, &verified.draft, key))
    {
        return false;
    }
    finding_content_clean(artifact, &latest.markdown, backend, cx)
        .await
        .unwrap_or(false)
}

pub(crate) async fn verified_candidate(
    registry: &ArtifactRegistry,
    backend: &BackendRef,
    cx: &mut BackendCx,
    candidate: &Artifact,
    run_id: Option<&str>,
    scope_digest: Option<&str>,
) -> bool {
    let (Some(run_id), Some(scope_digest)) = (
        run_id.filter(|value| !value.is_empty()),
        scope_digest.filter(|value| !value.is_empty()),
    ) else {
        return false;
    };
    if !matches!(
        candidate.draft.kind,
        ArtifactKind::Hypothesis | ArtifactKind::AttackPlan
    ) || candidate.revisions.is_empty()
    {
        return false;
    }
    if candidate
        .revisions
        .last()
        .is_none_or(|latest| candidate.draft != latest.draft)
    {
        return false;
    }
    let Ok(claim_hash) = candidate_claim_hash(&candidate.draft) else {
        return false;
    };
    for finding in registry.artifacts.values() {
        if finding.draft.kind != ArtifactKind::Finding || finding.revisions.is_empty() {
            continue;
        }
        let Some(verified) = last_verifier_revision(finding) else {
            continue;
        };
        let Some(attestation) =
            parse_candidate_attestation(verified.draft.metadata.get(ATTESTATION))
        else {
            continue;
        };
        let reference = &attestation.candidate;
        if reference.document_uuid != candidate.document_uuid
            || attestation.claim_sha256 != claim_hash
        {
            continue;
        }
        if reference.revision > candidate.revision() {
            continue;
        }
        let Some(source) = candidate
            .revisions
            .iter()
            .find(|revision| revision.revision == reference.revision)
        else {
            continue;
        };
        if source.content_hash != reference.content_hash {
            continue;
        }
        let Ok(source_claim) = candidate_claim_hash(&source.draft) else {
            continue;
        };
        if source_claim != claim_hash {
            continue;
        }
        if finding
            .revisions
            .last()
            .and_then(|latest| latest.draft.metadata.get("candidate_verification"))
            != Some(&reference_json(reference))
        {
            continue;
        }
        if verified_finding(finding, backend, cx, run_id, scope_digest).await {
            return true;
        }
    }
    false
}
