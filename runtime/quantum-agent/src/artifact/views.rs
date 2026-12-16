use super::{
    ArtifactKind, ArtifactRegistry, InformationLogEntry, InformationLogProjection, render_info_log,
    sha256_hex,
};
use crate::artifact::workspace_authority::{PreparedView, PreparedViews};

pub fn prepare_artifact_views(
    registry: &ArtifactRegistry,
) -> Result<(ArtifactRegistry, PreparedViews), String> {
    registry.validate().map_err(|error| error.to_string())?;
    let mut views = Vec::new();
    for artifact in registry.artifacts.values() {
        for revision in &artifact.revisions {
            views.push(PreparedView {
                relative_path: format!(
                    "plan/artifacts/{}/{:06}.json",
                    artifact.document_uuid, revision.revision
                ),
                content: serde_json::to_vec_pretty(revision).map_err(|error| error.to_string())?,
            });
        }
        if artifact.draft.kind != ArtifactKind::InfoEntry
            && let Some(revision) = artifact.revisions.last()
        {
            views.push(PreparedView {
                relative_path: revision.relative_path.clone(),
                content: revision.markdown.as_bytes().to_vec(),
            });
            for alias in &artifact.aliases {
                let target = alias_target(alias, &revision.relative_path);
                views.push(PreparedView {
                    relative_path: alias.clone(),
                    content: format!("Moved to [{}]({target}).\n", artifact.label).into_bytes(),
                });
            }
        }
    }
    let mut entries: Vec<InformationLogEntry> = registry
        .artifacts
        .values()
        .filter(|item| item.draft.kind == ArtifactKind::InfoEntry)
        .filter_map(|item| {
            item.revisions.last().map(|revision| InformationLogEntry {
                document_uuid: item.document_uuid,
                revision: revision.revision,
                content_hash: revision.content_hash.clone(),
            })
        })
        .collect();
    entries.sort_by_key(|entry| registry.artifacts[&entry.document_uuid.to_string()].number);
    let projection = if entries.is_empty() {
        None
    } else {
        let markdown = render_info_log(registry);
        let projection = InformationLogProjection {
            schema_version: 2,
            document_type: "information_log".into(),
            document_uuid: registry.information_log_uuid,
            revision: entries.iter().map(|entry| entry.revision).sum(),
            markdown_sha256: sha256_hex(markdown.as_bytes()),
            markdown,
            entries,
        };
        views.push(PreparedView {
            relative_path: format!(
                "plan/artifacts/{}/{:06}.json",
                projection.document_uuid, projection.revision
            ),
            content: serde_json::to_vec_pretty(&projection).map_err(|error| error.to_string())?,
        });
        views.push(PreparedView {
            relative_path: "findings/info_observations-and-negative-results.md".into(),
            content: projection.markdown.as_bytes().to_vec(),
        });
        Some(projection)
    };
    let mut published = registry.clone();
    if let Some(previous) = &registry.information_log
        && !published
            .information_log_history
            .iter()
            .any(|item| item.revision == previous.revision)
    {
        published.information_log_history.push(previous.clone());
    }
    if let Some(current) = &projection
        && !published
            .information_log_history
            .iter()
            .any(|item| item.revision == current.revision)
    {
        published.information_log_history.push(current.clone());
    }
    published.information_log = projection;
    published.materialized = true;
    views.push(PreparedView {
        relative_path: "plan/artifact-registry.json".into(),
        content: serde_json::to_vec_pretty(&published).map_err(|error| error.to_string())?,
    });
    Ok((published, PreparedViews::new(views)?))
}

fn alias_target(alias: &str, target: &str) -> String {
    let directory = alias
        .rsplit_once('/')
        .map_or("", |(directory, _)| directory);
    let left: Vec<&str> = directory
        .split('/')
        .filter(|part| !part.is_empty())
        .collect();
    let right: Vec<&str> = target.split('/').filter(|part| !part.is_empty()).collect();
    let shared = left.iter().zip(&right).take_while(|(a, b)| a == b).count();
    std::iter::repeat_n("..", left.len() - shared)
        .chain(right[shared..].iter().copied())
        .collect::<Vec<_>>()
        .join("/")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    fn fixture_registry(name: &str) -> ArtifactRegistry {
        let cases: Value =
            serde_json::from_str(include_str!("../../fixtures/artifact_registry_cases.json"))
                .unwrap();
        serde_json::from_value(cases[name].clone()).unwrap()
    }

    #[test]
    fn empty_registry_has_a_bootstrap_view() {
        let registry = fixture_registry("initial_registry");
        let (published, views) = prepare_artifact_views(&registry).unwrap();
        assert!(published.materialized);
        assert_eq!(views.views().len(), 1);
        assert_eq!(
            views.views()[0].relative_path,
            "plan/artifact-registry.json"
        );
        assert_eq!(
            serde_json::from_slice::<ArtifactRegistry>(&views.views()[0].content).unwrap(),
            published
        );
        let (recovered, retry_views) = prepare_artifact_views(&published).unwrap();
        assert_eq!(recovered, published);
        assert_eq!(retry_views.manifest(), views.manifest());
        assert_eq!(retry_views.views()[0].content, views.views()[0].content);
    }

    #[test]
    fn renamed_document_retains_snapshots_and_alias() {
        let registry = fixture_registry("renamed_committed_registry");
        let (published, views) = prepare_artifact_views(&registry).unwrap();
        assert!(published.materialized);
        let paths: Vec<_> = views
            .views()
            .iter()
            .map(|view| view.relative_path.as_str())
            .collect();
        assert!(paths.contains(&"findings/high_01_tenant-read.md"));
        assert!(paths.iter().any(|path| path.ends_with("/000001.json")));
        assert!(paths.iter().any(|path| path.ends_with("/000002.json")));
        let alias = views
            .views()
            .iter()
            .find(|view| view.relative_path == "findings/high_01_tenant-read.md")
            .unwrap();
        assert!(String::from_utf8_lossy(&alias.content).starts_with("Moved to ["));
        assert_eq!(views.manifest().views().len(), views.views().len());
    }
}
