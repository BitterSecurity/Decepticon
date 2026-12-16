//! Pure artifact identity, revision, and content-hash transitions.

mod model;
mod registry;
mod render;
pub mod workspace_authority;

pub use model::{
    ActorContext, Artifact, ArtifactDraft, ArtifactError, ArtifactKind, ArtifactLink,
    ArtifactRegistry, ArtifactRelation, ArtifactRevision, CommitRequest, DraftUpdate,
    InformationLogEntry, InformationLogProjection, OperationReceipt, Severity,
};
pub use registry::{commit, create, get_artifact, list_artifacts, update_draft};
pub use render::{canonical_content, render_artifact, render_info_log, sha256_hex};

#[cfg(test)]
mod tests;
