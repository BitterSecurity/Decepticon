//! Pure artifact identity, revision, and content-hash transitions.

mod model;
mod registry;
mod render;
mod storage;

pub use model::{
    ActorContext, Artifact, ArtifactDraft, ArtifactError, ArtifactKind, ArtifactLink,
    ArtifactRegistry, ArtifactRelation, ArtifactRevision, CommitRequest, DraftUpdate,
    InformationLogEntry, InformationLogProjection, OperationReceipt, Severity,
};
pub use registry::{commit, create, get_artifact, list_artifacts, update_draft};
pub use render::{canonical_content, render_artifact, render_info_log, sha256_hex};
pub use storage::{
    INFO_PATH, MaterializationError, REGISTRY_PATH, dump_indent2, materialize, pending_files,
};

#[cfg(test)]
mod tests;
