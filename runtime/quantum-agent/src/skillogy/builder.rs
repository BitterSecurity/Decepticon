//! Compiles `SKILL.md` files, seed YAML and a MITRE STIX bundle into the
//! `skills.cypher` dump that the Skillogy service loads.
//!
//! Port of `decepticon.skillogy.builder`. The output is byte-identical to the
//! Python builder's for the same inputs.

pub mod cli;
mod emit;
mod mitre_stix;
mod model;
mod relations;
mod seeds;
mod skills;
pub mod stix_bootstrap;

use std::path::Path;

use quantum_agent_harness::prelude::Fail;

use model::Graph;

/// Runs every emit pass and gives the combined records.
fn build_graph(
    skills_root: &Path,
    stix_bundle: Option<&Path>,
    commit_sha: &str,
    built_at: &str,
) -> Result<Graph, Fail> {
    let mut graph = Graph::default();
    seeds::emit_all(&mut graph)?;
    if let Some(bundle) = stix_bundle {
        mitre_stix::emit(&mut graph, bundle)?;
    }
    skills::emit(&mut graph, skills_root, commit_sha, built_at)?;
    Ok(graph)
}

#[cfg(test)]
mod tests;
