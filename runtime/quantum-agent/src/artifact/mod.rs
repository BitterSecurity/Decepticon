//! Pure artifact identity, revision, and content-hash transitions.

mod cutover;
pub mod managed_reader;
pub mod migration_inventory;
mod model;
mod registry;
mod render;
mod views;
pub mod workspace_authority;

pub use cutover::{publish_registry_to_authority, recover_pending_publication};
pub use model::{
    ActorContext, Artifact, ArtifactDraft, ArtifactError, ArtifactKind, ArtifactLink,
    ArtifactRegistry, ArtifactRelation, ArtifactRevision, CommitRequest, DraftUpdate,
    InformationLogEntry, InformationLogProjection, OperationReceipt, Severity,
};
pub use registry::{commit, create, get_artifact, list_artifacts, update_draft};
pub use render::{canonical_content, render_artifact, render_info_log, sha256_hex};
pub use views::prepare_artifact_views;

#[cfg(test)]
mod tests;
