//! Server-owned WORKFLOW catalog and content-addressed checkpoint snapshots.

use std::{
    collections::{BTreeSet, HashMap, HashSet},
    path::Path,
};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub mod legacy;
pub mod opplan;
pub mod runtime;
mod selection;

fn slug(value: &str) -> bool {
    !value.is_empty()
        && value.as_bytes()[0].is_ascii_lowercase()
        && value.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'_' | b'-')
        })
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Purpose {
    #[default]
    Execution,
    Planning,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct WorkflowStage {
    pub id: String,
    pub specialist: String,
    #[serde(default)]
    pub specialists: Vec<String>,
    #[serde(default)]
    pub depends_on: Vec<String>,
    #[serde(default)]
    pub required_artifacts: Vec<String>,
}

impl WorkflowStage {
    pub fn allows(&self, role: &str) -> bool {
        self.specialist == role || self.specialists.iter().any(|name| name == role)
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct WorkflowMetadata {
    pub id: String,
    pub version: String,
    pub description: String,
    #[serde(default)]
    pub purpose: Purpose,
    #[serde(default)]
    pub search_goal: Option<String>,
    #[serde(default)]
    pub stages: Vec<WorkflowStage>,
}

impl WorkflowMetadata {
    fn validate(&self) -> Result<(), String> {
        if !slug(&self.id) || self.version.is_empty() || self.description.is_empty() {
            return Err("invalid workflow metadata".into());
        }
        if self
            .search_goal
            .as_deref()
            .is_some_and(|goal| goal != "verified-high")
        {
            return Err("invalid workflow search_goal".into());
        }
        let mut by_id = HashMap::new();
        for stage in &self.stages {
            if !slug(&stage.id)
                || !slug(&stage.specialist)
                || stage.specialists.iter().any(|role| !slug(role))
                || stage.depends_on.iter().any(|id| !slug(id))
                || stage.required_artifacts.iter().any(String::is_empty)
            {
                return Err("invalid workflow stage".into());
            }
            if by_id.insert(stage.id.as_str(), stage).is_some() {
                return Err("duplicate workflow stage ID".into());
            }
        }
        for stage in &self.stages {
            let unique: HashSet<_> = stage.depends_on.iter().collect();
            if unique.len() != stage.depends_on.len() {
                return Err(format!("duplicate prerequisites for {}", stage.id));
            }
            if stage
                .depends_on
                .iter()
                .any(|id| !by_id.contains_key(id.as_str()))
            {
                return Err(format!("unknown prerequisite for {}", stage.id));
            }
        }
        let mut resolved = HashSet::new();
        while resolved.len() < by_id.len() {
            let ready: Vec<_> = self
                .stages
                .iter()
                .filter(|stage| {
                    !resolved.contains(stage.id.as_str())
                        && stage
                            .depends_on
                            .iter()
                            .all(|id| resolved.contains(id.as_str()))
                })
                .map(|stage| stage.id.as_str())
                .collect();
            if ready.is_empty() {
                return Err("cyclic workflow stage prerequisites".into());
            }
            resolved.extend(ready);
        }
        Ok(())
    }
}

#[derive(Clone, Debug)]
pub struct WorkflowDocument {
    pub metadata: WorkflowMetadata,
    pub common: String,
    pub agents: Vec<(String, String)>,
}

impl WorkflowDocument {
    pub fn compile(&self, role: &str) -> Result<String, String> {
        let mut metadata = self.metadata.clone();
        if role != "decepticon" {
            metadata.stages.retain(|stage| stage.allows(role));
        }
        let contract = serde_json::to_string(&metadata).map_err(|error| error.to_string())?;
        let mut sections = vec![
            format!("<workflow-contract>{contract}</workflow-contract>"),
            self.common.clone(),
        ];
        sections.extend(
            self.agents
                .iter()
                .filter(|(agent, _)| agent == role)
                .map(|(_, text)| text.clone()),
        );
        Ok(sections.join("\n\n"))
    }
}

pub fn parse_workflow(source: &str) -> Result<WorkflowDocument, String> {
    let parts: Vec<_> = source.splitn(3, "---").collect();
    if parts.len() != 3 || !parts[0].trim().is_empty() {
        return Err("WORKFLOW.md requires YAML frontmatter".into());
    }
    let metadata: WorkflowMetadata = serde_yaml::from_str(parts[1])
        .map_err(|error| format!("invalid workflow YAML: {error}"))?;
    metadata.validate()?;
    let mut sections: Vec<(String, Vec<String>)> = Vec::new();
    let mut current: Option<usize> = None;
    for line in parts[2].lines() {
        if let Some(heading) = line.strip_prefix("## ") {
            let heading = heading.trim();
            if heading != "Common" && !heading.strip_prefix("Agent: ").is_some_and(slug) {
                return Err(format!("unsupported workflow section: {heading}"));
            }
            if sections.iter().any(|(name, _)| name == heading) {
                return Err(format!("duplicate workflow section: {heading}"));
            }
            sections.push((heading.into(), Vec::new()));
            current = Some(sections.len() - 1);
        } else if let Some(index) = current {
            sections[index].1.push(line.into());
        } else if !line.trim().is_empty() {
            return Err("workflow content must belong to Common or Agent sections".into());
        }
    }
    let common = sections
        .iter()
        .find(|(name, _)| name == "Common")
        .map(|(_, lines)| lines.join("\n").trim().to_owned())
        .unwrap_or_default();
    let agents = sections
        .into_iter()
        .filter_map(|(name, lines)| {
            name.strip_prefix("Agent: ")
                .map(|role| (role.into(), lines.join("\n").trim().to_owned()))
        })
        .collect();
    Ok(WorkflowDocument {
        metadata,
        common,
        agents,
    })
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct WorkflowSnapshot {
    pub id: String,
    pub version: String,
    pub sha256: String,
    pub source: String,
}

impl WorkflowSnapshot {
    pub fn from_source(source: String) -> Result<Self, String> {
        let metadata = parse_workflow(&source)?.metadata;
        Ok(Self {
            id: metadata.id,
            version: metadata.version,
            sha256: format!("{:x}", Sha256::digest(source.as_bytes())),
            source,
        })
    }

    pub fn validate(&self) -> Result<WorkflowDocument, String> {
        let document = parse_workflow(&self.source)?;
        if self.id != document.metadata.id || self.version != document.metadata.version {
            return Err("workflow snapshot identity does not match content".into());
        }
        if self.sha256 != format!("{:x}", Sha256::digest(self.source.as_bytes())) {
            return Err("workflow snapshot content hash mismatch".into());
        }
        Ok(document)
    }
}

#[derive(Clone, Debug, Default)]
pub struct WorkflowCatalog {
    snapshots: HashMap<(String, String), WorkflowSnapshot>,
}

impl WorkflowCatalog {
    pub fn new(snapshots: impl IntoIterator<Item = WorkflowSnapshot>) -> Result<Self, String> {
        let mut catalog = Self::default();
        for snapshot in snapshots {
            snapshot.validate()?;
            let key = (snapshot.id.clone(), snapshot.version.clone());
            if catalog.snapshots.insert(key.clone(), snapshot).is_some() {
                return Err(format!("duplicate workflow registration: {key:?}"));
            }
        }
        Ok(catalog)
    }

    pub fn from_directories(directories: &[&Path]) -> Result<Self, String> {
        let mut snapshots = Vec::new();
        for directory in directories {
            let mut files: Vec<_> = std::fs::read_dir(directory)
                .map_err(|error| error.to_string())?
                .filter_map(Result::ok)
                .map(|entry| entry.path().join("WORKFLOW.md"))
                .filter(|path| path.is_file())
                .collect();
            files.sort();
            for path in files {
                let source = std::fs::read_to_string(&path).map_err(|error| error.to_string())?;
                snapshots.push(WorkflowSnapshot::from_source(source)?);
            }
        }
        Self::new(snapshots)
    }

    pub fn bundled() -> Result<Self, String> {
        const SOURCES: [&str; 9] = [
            include_str!("../assets/workflows/catalog/bug-bounty/WORKFLOW.md"),
            include_str!("../assets/workflows/catalog/bug-bounty-v1/WORKFLOW.md"),
            include_str!("../assets/workflows/catalog/pentest/WORKFLOW.md"),
            include_str!("../assets/workflows/catalog/pentest-v1/WORKFLOW.md"),
            include_str!("../assets/workflows/catalog/planning/WORKFLOW.md"),
            include_str!("../assets/workflows/catalog/red-team/WORKFLOW.md"),
            include_str!("../assets/workflows/catalog/red-team-v1/WORKFLOW.md"),
            include_str!("../assets/workflows/catalog/vulnerability-research/WORKFLOW.md"),
            include_str!("../assets/workflows/catalog/vulnerability-research-v1/WORKFLOW.md"),
        ];
        Self::new(
            SOURCES
                .into_iter()
                .map(|source| WorkflowSnapshot::from_source(source.into()))
                .collect::<Result<Vec<_>, _>>()?,
        )
    }

    /// Execution workflows that resolve without an explicit version, ordered by ID.
    pub fn execution_choices(&self) -> Vec<WorkflowMetadata> {
        let ids: BTreeSet<_> = self.snapshots.keys().map(|(id, _)| id.as_str()).collect();
        ids.into_iter()
            .filter_map(|id| Some(self.resolve(id, None).ok()?.validate().ok()?.metadata))
            .filter(|metadata| metadata.purpose == Purpose::Execution)
            .collect()
    }

    pub fn resolve(&self, id: &str, version: Option<&str>) -> Result<&WorkflowSnapshot, String> {
        let mut candidates: Vec<_> = self
            .snapshots
            .iter()
            .filter(|((candidate, v), _)| candidate == id && version.is_none_or(|want| v == want))
            .map(|(_, snapshot)| snapshot)
            .collect();
        if version.is_none()
            && candidates.len() > 1
            && candidates
                .iter()
                .all(|item| item.version.bytes().all(|byte| byte.is_ascii_digit()))
        {
            candidates.sort_by(|left, right| {
                fn key(version: &str) -> &str {
                    let trimmed = version.trim_start_matches('0');
                    if trimmed.is_empty() { "0" } else { trimmed }
                }
                let left = key(&left.version);
                let right = key(&right.version);
                left.len().cmp(&right.len()).then_with(|| left.cmp(right))
            });
            return Ok(candidates[candidates.len() - 1]);
        }
        if candidates.len() != 1 {
            return Err(format!(
                "unknown or ambiguous workflow: {id}@{}",
                version.unwrap_or("*")
            ));
        }
        Ok(candidates[0])
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct WorkflowSelection {
    pub workflow_id: Option<String>,
    pub workflow_default_id: Option<String>,
    pub workflow_version: Option<String>,
    pub workflow_snapshot: Option<String>,
}

pub fn resolve_workflow(
    catalog: &WorkflowCatalog,
    selection: &WorkflowSelection,
    checkpoint: Option<&str>,
    purpose: Purpose,
) -> Result<Option<WorkflowSnapshot>, String> {
    if let (Some(checkpoint), Some(selected_pin)) =
        (checkpoint, selection.workflow_snapshot.as_deref())
        && checkpoint != selected_pin
    {
        return Err("configured workflow pin differs from checkpoint".into());
    }
    let pinned = checkpoint.or(selection.workflow_snapshot.as_deref());
    let snapshot = if let Some(pin) = pinned {
        let snapshot: WorkflowSnapshot =
            serde_json::from_str(pin).map_err(|error| error.to_string())?;
        snapshot.validate()?;
        if selection
            .workflow_id
            .as_ref()
            .is_some_and(|id| id != &snapshot.id)
        {
            return Err("configured workflow ID differs from checkpoint".into());
        }
        if selection
            .workflow_version
            .as_ref()
            .is_some_and(|version| version != &snapshot.version)
        {
            return Err("configured workflow version differs from checkpoint".into());
        }
        snapshot
    } else {
        if selection.workflow_version.is_some() && selection.workflow_id.is_none() {
            return Err("workflow_version requires workflow_id".into());
        }
        let id = selection.workflow_id.as_deref().or_else(|| {
            if purpose == Purpose::Planning {
                selection.workflow_default_id.as_deref()
            } else {
                None
            }
        });
        let Some(id) = id else {
            return Ok(None);
        };
        catalog
            .resolve(id, selection.workflow_version.as_deref())?
            .clone()
    };
    if snapshot.validate()?.metadata.purpose != purpose {
        let label = match purpose {
            Purpose::Execution => "execution",
            Purpose::Planning => "planning",
        };
        return Err(format!("{} is not a {label} workflow", snapshot.id));
    }
    Ok(Some(snapshot))
}

#[cfg(test)]
mod tests;
