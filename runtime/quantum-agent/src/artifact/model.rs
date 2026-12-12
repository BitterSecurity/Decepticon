use std::fmt;

use indexmap::IndexMap;
use serde::{Deserialize, Deserializer, Serialize, de::Error as _};
use serde_json::Value;
use uuid::Uuid;

fn version_two<'de, D: Deserializer<'de>>(deserializer: D) -> Result<u8, D::Error> {
    let value = u8::deserialize(deserializer)?;
    if value == 2 {
        Ok(value)
    } else {
        Err(D::Error::custom("Unsupported artifact schema version"))
    }
}

fn positive<'de, D: Deserializer<'de>>(deserializer: D) -> Result<u64, D::Error> {
    let value = u64::deserialize(deserializer)?;
    if value > 0 {
        Ok(value)
    } else {
        Err(D::Error::custom("Artifact revision must be at least one"))
    }
}

fn optional_positive<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<u64>, D::Error> {
    let value = Option::<u64>::deserialize(deserializer)?;
    if value == Some(0) {
        Err(D::Error::custom("Pinned revision must be at least one"))
    } else {
        Ok(value)
    }
}

fn information_log_type<'de, D: Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    let value = String::deserialize(deserializer)?;
    if value == "information_log" {
        Ok(value)
    } else {
        Err(D::Error::custom("Invalid information log document type"))
    }
}

fn default_information_log_type() -> String {
    "information_log".into()
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ArtifactError(pub String);

impl ArtifactError {
    pub(super) fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}

impl fmt::Display for ArtifactError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ArtifactError {}

#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ArtifactKind {
    Finding,
    Hypothesis,
    AttackPlan,
    AttackPath,
    InfoEntry,
    AssessmentReport,
}

impl ArtifactKind {
    pub(super) fn label_prefix(self) -> &'static str {
        match self {
            Self::Finding => "FIND",
            Self::Hypothesis => "HYP",
            Self::AttackPlan => "AP",
            Self::AttackPath => "PATH",
            Self::InfoEntry => "INFO",
            Self::AssessmentReport => "REPORT",
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ArtifactRelation {
    DerivesFrom,
    Supports,
    Refutes,
    Verifies,
    Reports,
    PromotedTo,
    RelatedTo,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    Critical,
    High,
    Medium,
    Low,
}

impl Severity {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Critical => "critical",
            Self::High => "high",
            Self::Medium => "medium",
            Self::Low => "low",
        }
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(try_from = "ArtifactLinkWire")]
pub struct ArtifactLink {
    pub relation: ArtifactRelation,
    pub document_uuid: Uuid,
    pub revision: Option<u64>,
    pub content_hash: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ArtifactLinkWire {
    relation: ArtifactRelation,
    document_uuid: Uuid,
    #[serde(default, deserialize_with = "optional_positive")]
    revision: Option<u64>,
    #[serde(default)]
    content_hash: Option<String>,
}

impl TryFrom<ArtifactLinkWire> for ArtifactLink {
    type Error = ArtifactError;

    fn try_from(value: ArtifactLinkWire) -> Result<Self, Self::Error> {
        let link = Self {
            relation: value.relation,
            document_uuid: value.document_uuid,
            revision: value.revision,
            content_hash: value.content_hash,
        };
        link.validate()?;
        Ok(link)
    }
}

impl ArtifactLink {
    pub fn validate(&self) -> Result<(), ArtifactError> {
        if self.revision.is_some() != self.content_hash.is_some() {
            return Err(ArtifactError::new(
                "Pinned references require revision and content_hash together",
            ));
        }
        if self.revision == Some(0) {
            return Err(ArtifactError::new("Pinned revision must be at least one"));
        }
        if let Some(hash) = &self.content_hash
            && (hash.len() != 64
                || !hash
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)))
        {
            return Err(ArtifactError::new("Invalid pinned content hash"));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(try_from = "ArtifactDraftWire")]
pub struct ArtifactDraft {
    pub kind: ArtifactKind,
    pub title: String,
    pub slug: String,
    pub body: String,
    pub severity: Option<Severity>,
    pub metadata: IndexMap<String, Value>,
    pub links: Vec<ArtifactLink>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ArtifactDraftWire {
    kind: ArtifactKind,
    title: String,
    slug: String,
    body: String,
    #[serde(default)]
    severity: Option<Severity>,
    #[serde(default)]
    metadata: IndexMap<String, Value>,
    #[serde(default)]
    links: Vec<ArtifactLink>,
}

impl TryFrom<ArtifactDraftWire> for ArtifactDraft {
    type Error = ArtifactError;

    fn try_from(value: ArtifactDraftWire) -> Result<Self, Self::Error> {
        let draft = Self {
            kind: value.kind,
            title: value.title,
            slug: value.slug,
            body: value.body,
            severity: value.severity,
            metadata: value.metadata,
            links: value.links,
        };
        draft.validate()?;
        Ok(draft)
    }
}

impl ArtifactDraft {
    pub fn validate(&self) -> Result<(), ArtifactError> {
        if self.title.is_empty() {
            return Err(ArtifactError::new("Document title is empty"));
        }
        if !(3..=80).contains(&self.slug.len())
            || self.slug.split('-').any(|part| {
                part.is_empty()
                    || !part
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
            })
        {
            return Err(ArtifactError::new("Invalid document slug"));
        }
        if self.kind == ArtifactKind::Finding && self.severity.is_none() {
            return Err(ArtifactError::new(
                "Findings require a non-informational severity",
            ));
        }
        for link in &self.links {
            link.validate()?;
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(try_from = "ActorContextWire")]
pub struct ActorContext {
    pub actor: String,
    pub role: String,
    pub objective_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ActorContextWire {
    actor: String,
    role: String,
    #[serde(default)]
    objective_id: Option<String>,
}

impl TryFrom<ActorContextWire> for ActorContext {
    type Error = ArtifactError;

    fn try_from(value: ActorContextWire) -> Result<Self, Self::Error> {
        let context = Self {
            actor: value.actor,
            role: value.role,
            objective_id: value.objective_id,
        };
        context.validate()?;
        Ok(context)
    }
}

impl ActorContext {
    pub fn validate(&self) -> Result<(), ArtifactError> {
        if self.actor.is_empty() || self.role.is_empty() {
            return Err(ArtifactError::new("Artifact actor and role must be set"));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ArtifactRevision {
    #[serde(default = "schema_version", deserialize_with = "version_two")]
    pub schema_version: u8,
    #[serde(default)]
    pub previous_hash: Option<String>,
    pub markdown_sha256: String,
    pub document_uuid: Uuid,
    #[serde(deserialize_with = "positive")]
    pub revision: u64,
    pub content_hash: String,
    pub draft: ArtifactDraft,
    pub relative_path: String,
    pub markdown: String,
    pub author: ActorContext,
    pub reason: String,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Artifact {
    pub document_uuid: Uuid,
    pub label: String,
    #[serde(deserialize_with = "positive")]
    pub number: u64,
    pub draft: ArtifactDraft,
    #[serde(default = "first_version", deserialize_with = "positive")]
    pub draft_version: u64,
    #[serde(default)]
    pub revisions: Vec<ArtifactRevision>,
    #[serde(default)]
    pub aliases: Vec<String>,
}

impl Artifact {
    pub fn revision(&self) -> u64 {
        self.revisions.len() as u64
    }

    pub fn content_hash(&self) -> Option<&str> {
        self.revisions
            .last()
            .map(|revision| revision.content_hash.as_str())
    }

    pub fn current_path(&self) -> Result<String, ArtifactError> {
        let suffix = format!("{:02}_{}.md", self.number, self.draft.slug);
        Ok(match self.draft.kind {
            ArtifactKind::Finding => format!(
                "findings/{}_{}",
                self.draft
                    .severity
                    .ok_or_else(|| ArtifactError::new("Finding severity is missing"))?
                    .as_str(),
                suffix
            ),
            ArtifactKind::Hypothesis => format!("plan/hypotheses/HYP_{suffix}"),
            ArtifactKind::AttackPlan => format!("plan/attack-plans/AP_{suffix}"),
            ArtifactKind::AttackPath => format!("findings/attack-paths/PATH_{suffix}"),
            ArtifactKind::InfoEntry => "findings/info_observations-and-negative-results.md".into(),
            ArtifactKind::AssessmentReport => "report/security-assessment-report.md".into(),
        })
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct OperationReceipt {
    pub fingerprint: String,
    pub document_uuid: Uuid,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct InformationLogEntry {
    pub document_uuid: Uuid,
    #[serde(deserialize_with = "positive")]
    pub revision: u64,
    pub content_hash: String,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct InformationLogProjection {
    #[serde(default = "schema_version", deserialize_with = "version_two")]
    pub schema_version: u8,
    #[serde(
        default = "default_information_log_type",
        deserialize_with = "information_log_type"
    )]
    pub document_type: String,
    pub document_uuid: Uuid,
    #[serde(deserialize_with = "positive")]
    pub revision: u64,
    pub markdown: String,
    pub markdown_sha256: String,
    pub entries: Vec<InformationLogEntry>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ArtifactRegistry {
    #[serde(default = "schema_version", deserialize_with = "version_two")]
    pub schema_version: u8,
    #[serde(default = "Uuid::new_v4")]
    pub information_log_uuid: Uuid,
    #[serde(default)]
    pub information_log: Option<InformationLogProjection>,
    #[serde(default)]
    pub information_log_history: Vec<InformationLogProjection>,
    #[serde(default)]
    pub artifacts: IndexMap<String, Artifact>,
    #[serde(default)]
    pub next_numbers: IndexMap<ArtifactKind, u64>,
    #[serde(default)]
    pub operations: IndexMap<String, OperationReceipt>,
    #[serde(default)]
    pub materialized: bool,
}

impl Default for ArtifactRegistry {
    fn default() -> Self {
        Self {
            schema_version: schema_version(),
            information_log_uuid: Uuid::new_v4(),
            information_log: None,
            information_log_history: vec![],
            artifacts: IndexMap::new(),
            next_numbers: IndexMap::new(),
            operations: IndexMap::new(),
            materialized: false,
        }
    }
}

impl ArtifactRegistry {
    pub fn validate(&self) -> Result<(), ArtifactError> {
        if self.schema_version != schema_version() {
            return Err(ArtifactError::new("Unsupported artifact registry version"));
        }
        for projection in self
            .information_log
            .iter()
            .chain(self.information_log_history.iter())
        {
            if projection.schema_version != schema_version()
                || projection.document_type != "information_log"
                || projection.revision == 0
                || projection.entries.iter().any(|entry| entry.revision == 0)
            {
                return Err(ArtifactError::new("Invalid information log projection"));
            }
        }
        for artifact in self.artifacts.values() {
            artifact.draft.validate()?;
            if artifact.number == 0 || artifact.draft_version == 0 {
                return Err(ArtifactError::new(
                    "Invalid artifact number or draft version",
                ));
            }
            for revision in &artifact.revisions {
                if revision.schema_version != schema_version() || revision.revision == 0 {
                    return Err(ArtifactError::new("Invalid artifact revision"));
                }
                revision.draft.validate()?;
                revision.author.validate()?;
                if super::render::sha256_hex(revision.markdown.as_bytes())
                    != revision.markdown_sha256
                {
                    return Err(ArtifactError::new(
                        "Artifact revision Markdown digest mismatch",
                    ));
                }
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DraftUpdate {
    pub document_uuid: Uuid,
    #[serde(deserialize_with = "positive")]
    pub expected_draft_version: u64,
    pub draft: ArtifactDraft,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CommitRequest {
    pub document_uuid: Uuid,
    pub expected_revision: u64,
    pub operation_key: String,
    pub reason: String,
}

pub(super) fn schema_version() -> u8 {
    2
}

fn first_version() -> u64 {
    1
}

pub(super) const VERDICT_FIELDS: &[&str] = &[
    "verification_status",
    "verification",
    "verdict",
    "verified_by",
    "verified_revision",
    "verified_content_hash",
];
