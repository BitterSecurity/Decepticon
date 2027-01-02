//! Unattached lockfile enrichment. Parses a manifest, looks up CVEs, and writes graph nodes.

use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};

use quantum_agent_harness::backends::Fut;
use quantum_agent_harness::prelude::{Fail, ToolRef, tool_fn};
use regex::Regex;
use serde_json::{Map, Value, json};

use crate::research::cve::Exploitability;
use crate::research::kg_compat::{
    EnrichEdge, EnrichNode, EnrichmentGraph, enrich_config_error, enrichment_engagement,
    live_enrichment_graph,
};
use crate::research::lookup::{CveService, host_cve_service};
use crate::research::package::{LookupStatus, PackageAdvisories, lookup_package};
#[cfg(test)]
use crate::research::package::{PackageService, package_service_at};

static REQUIREMENT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^([A-Za-z0-9_.\-]+)\s*==\s*([A-Za-z0-9_.\-+]+)$").expect("requirement regex")
});

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(crate) struct Dependency {
    pub name: String,
    pub version: String,
    pub ecosystem: String,
}

#[derive(Debug)]
pub(crate) enum EnrichError {
    Json(Value),
    Py(&'static str, String),
}

trait PackageLookup: Send + Sync {
    fn lookup<'a>(
        &'a self,
        package: &'a str,
        version: &'a str,
        ecosystem: &'a str,
    ) -> Fut<'a, PackageAdvisories>;
}

trait CveLookup: Send + Sync {
    fn lookup_ids<'a>(&'a self, ids: &'a [String]) -> Fut<'a, Result<Vec<Exploitability>, String>>;
}

struct LivePackages;
struct LiveCves(Arc<CveService>);
#[cfg(test)]
struct BoundPackages(PackageService);
#[cfg(test)]
struct BoundCves(Arc<CveService>);

impl PackageLookup for LivePackages {
    fn lookup<'a>(
        &'a self,
        package: &'a str,
        version: &'a str,
        ecosystem: &'a str,
    ) -> Fut<'a, PackageAdvisories> {
        Box::pin(lookup_package(package, version, ecosystem))
    }
}

#[cfg(test)]
impl PackageLookup for BoundPackages {
    fn lookup<'a>(
        &'a self,
        package: &'a str,
        version: &'a str,
        ecosystem: &'a str,
    ) -> Fut<'a, PackageAdvisories> {
        Box::pin(self.0.lookup(package, version, ecosystem))
    }
}

impl CveLookup for LiveCves {
    fn lookup_ids<'a>(&'a self, ids: &'a [String]) -> Fut<'a, Result<Vec<Exploitability>, String>> {
        Box::pin(async move { Ok(self.0.lookup_ids_without_kev(ids).await) })
    }
}

#[cfg(test)]
impl CveLookup for BoundCves {
    fn lookup_ids<'a>(&'a self, ids: &'a [String]) -> Fut<'a, Result<Vec<Exploitability>, String>> {
        Box::pin(async move { Ok(self.0.lookup_ids_without_kev(ids).await) })
    }
}

struct Runtime {
    packages: Arc<dyn PackageLookup>,
    cves: Arc<dyn CveLookup>,
    graph: Arc<dyn EnrichmentGraph>,
    require_live_config: bool,
}

fn dump(value: &Value) -> String {
    serde_json::to_string_pretty(value).unwrap_or_else(|_| value.to_string())
}

fn read_text(path: &Path) -> Result<String, String> {
    let bytes = fs::read(path).map_err(|error| error.to_string())?;
    String::from_utf8(bytes).map_err(|error| {
        let bytes = error.as_bytes();
        let position = error.utf8_error().valid_up_to();
        let byte = bytes.get(position).copied().unwrap_or(0);
        format!("'utf-8' codec can't decode byte 0x{byte:02x} in position {position}: invalid start byte")
    })
}

fn path_exists(path: &Path) -> bool {
    if path.as_os_str().is_empty() {
        Path::new(".").exists()
    } else {
        path.exists()
    }
}

fn iter_requirements(path: &Path) -> Result<Vec<Dependency>, String> {
    let mut deps = Vec::new();
    for raw in read_text(path)?.lines() {
        let mut line = raw.trim().to_owned();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        line = line.split(';').next().unwrap_or("").trim().to_owned();
        line = line.split('#').next().unwrap_or("").trim().to_owned();
        if let Some(caps) = REQUIREMENT.captures(&line) {
            deps.push(Dependency {
                name: caps[1].to_owned(),
                version: caps[2].to_owned(),
                ecosystem: "PyPI".into(),
            });
        }
    }
    Ok(deps)
}

fn iter_package_lock(path: &Path) -> Result<Vec<Dependency>, String> {
    let payload: Value =
        serde_json::from_str(&read_text(path)?).map_err(|error| error.to_string())?;
    let mut deps = Vec::new();
    if let Some(packages) = payload.get("packages").and_then(Value::as_object) {
        for (pkg_path, meta) in packages {
            if !pkg_path.starts_with("node_modules/") {
                continue;
            }
            let Some(meta) = meta.as_object() else {
                continue;
            };
            let name = meta
                .get("name")
                .and_then(Value::as_str)
                .map(str::to_owned)
                .unwrap_or_else(|| {
                    pkg_path
                        .rsplit("node_modules/")
                        .next()
                        .unwrap_or(pkg_path)
                        .to_owned()
                });
            if let Some(version) = meta.get("version").and_then(Value::as_str) {
                deps.push(Dependency {
                    name,
                    version: version.to_owned(),
                    ecosystem: "npm".into(),
                });
            }
        }
        return Ok(deps);
    }
    let mut stack = vec![payload.get("dependencies").cloned().unwrap_or(json!({}))];
    while let Some(current) = stack.pop() {
        let Some(map) = current.as_object() else {
            continue;
        };
        for (name, meta) in map {
            let Some(meta) = meta.as_object() else {
                continue;
            };
            if let Some(version) = meta.get("version").and_then(Value::as_str) {
                deps.push(Dependency {
                    name: name.clone(),
                    version: version.to_owned(),
                    ecosystem: "npm".into(),
                });
            }
            if let Some(nested) = meta.get("dependencies") {
                stack.push(nested.clone());
            }
        }
    }
    Ok(deps)
}

fn iter_go_sum(path: &Path) -> Result<Vec<Dependency>, String> {
    let mut deps = Vec::new();
    let mut seen = BTreeSet::new();
    for raw in read_text(path)?.lines() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        let parts: Vec<_> = line.split_whitespace().collect();
        if parts.len() < 2 {
            continue;
        }
        let mut module = parts[0].to_owned();
        let mut version = parts[1].to_owned();
        if let Some(stripped) = module.strip_suffix("/go.mod") {
            module = stripped.to_owned();
        }
        if let Some(stripped) = version.strip_suffix("/go.mod") {
            version = stripped.to_owned();
        }
        if !seen.insert((module.clone(), version.clone())) {
            continue;
        }
        deps.push(Dependency {
            name: module,
            version,
            ecosystem: "Go".into(),
        });
    }
    Ok(deps)
}

fn iter_cargo_lock(path: &Path) -> Result<Vec<Dependency>, String> {
    let mut deps = Vec::new();
    let mut current_name: Option<String> = None;
    let mut current_ver: Option<String> = None;
    for raw in read_text(path)?.lines() {
        let line = raw.trim();
        if line == "[[package]]" {
            if let (Some(name), Some(version)) = (current_name.take(), current_ver.take()) {
                deps.push(Dependency {
                    name,
                    version,
                    ecosystem: "crates.io".into(),
                });
            }
            current_name = None;
            current_ver = None;
            continue;
        }
        if let Some(value) = line.strip_prefix("name = ") {
            current_name = Some(value.trim().trim_matches('"').to_owned());
        } else if let Some(value) = line.strip_prefix("version = ") {
            current_ver = Some(value.trim().trim_matches('"').to_owned());
        }
    }
    if let (Some(name), Some(version)) = (current_name, current_ver) {
        deps.push(Dependency {
            name,
            version,
            ecosystem: "crates.io".into(),
        });
    }
    Ok(deps)
}

pub(crate) fn parse_dependencies(path: &Path) -> Result<Vec<Dependency>, String> {
    match path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
        .as_str()
    {
        "requirements.txt" => iter_requirements(path),
        "package-lock.json" => iter_package_lock(path),
        "go.sum" => iter_go_sum(path),
        "cargo.lock" => iter_cargo_lock(path),
        _ => Ok(Vec::new()),
    }
}

fn dependency_chains(path: &Path) -> Result<HashMap<Dependency, Vec<String>>, String> {
    if !path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("")
        .eq_ignore_ascii_case("package-lock.json")
    {
        return Ok(HashMap::new());
    }
    let payload: Value =
        serde_json::from_str(&read_text(path)?).map_err(|error| error.to_string())?;
    let Some(packages) = payload.get("packages").and_then(Value::as_object) else {
        return Ok(HashMap::new());
    };
    let mut chains = HashMap::new();
    for (package_path, meta) in packages {
        if !package_path.starts_with("node_modules/") {
            continue;
        }
        let Some(meta) = meta.as_object() else {
            continue;
        };
        let name = meta
            .get("name")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .unwrap_or_else(|| {
                package_path
                    .rsplit("node_modules/")
                    .next()
                    .unwrap_or(package_path)
                    .to_owned()
            });
        let Some(version) = meta.get("version").and_then(Value::as_str) else {
            continue;
        };
        let chain: Vec<String> = package_path
            .split("node_modules/")
            .skip(1)
            .map(|part| part.trim_matches('/').to_owned())
            .filter(|part| !part.is_empty())
            .collect();
        let dep = Dependency {
            name: name.clone(),
            version: version.to_owned(),
            ecosystem: "npm".into(),
        };
        chains.insert(
            dep,
            if chain.is_empty() {
                vec![format!("{name}@{version}")]
            } else {
                chain
            },
        );
    }
    Ok(chains)
}

fn manifest_path(path: &Path) -> Option<String> {
    let workspace = std::env::var_os("DECEPTICON_WORKSPACE_PATH")
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
    let workspace = workspace.canonicalize().unwrap_or(workspace);
    let resolved = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    resolved
        .strip_prefix(&workspace)
        .ok()
        .map(|relative| relative.to_string_lossy().replace('\\', "/"))
}

fn severity_from_score(score: f64) -> &'static str {
    if score >= 9.0 {
        "critical"
    } else if score >= 7.0 {
        "high"
    } else if score >= 4.0 {
        "medium"
    } else if score > 0.0 {
        "low"
    } else {
        "info"
    }
}

fn severity_rank(severity: &str) -> f64 {
    match severity {
        "low" => 3.0,
        "medium" => 5.5,
        "high" => 7.5,
        "critical" => 9.5,
        _ => 0.0,
    }
}

fn reported_severity(score: f64, evidence_level: &str) -> (&'static str, &'static str) {
    let raw = severity_from_score(score);
    let ceiling = match evidence_level {
        "declared" => "low",
        "resolved" => "medium",
        "symbol-matched" | "call-path" => "high",
        "runtime-observed" => "critical",
        _ => "low",
    };
    let severity = if severity_rank(raw) <= severity_rank(ceiling) {
        raw
    } else {
        ceiling
    };
    (raw, severity)
}

fn provenance(
    dep: &Dependency,
    manifest: Option<&str>,
    chains: &HashMap<Dependency, Vec<String>>,
) -> Map<String, Value> {
    let level = if dep.ecosystem == "PyPI" {
        "declared"
    } else {
        "resolved"
    };
    let chain = chains
        .get(dep)
        .cloned()
        .unwrap_or_else(|| vec![format!("{}@{}", dep.name, dep.version)]);
    let mut props = Map::new();
    props.insert("reachability_level".into(), json!(level));
    props.insert("dependency_chain".into(), json!(chain));
    if let Some(path) = manifest {
        props.insert("manifest_path".into(), json!(path));
    }
    props
}

fn planned(deps: Vec<Dependency>, limit: i64) -> Vec<Dependency> {
    let mut seen = Vec::new();
    for dep in deps {
        if !seen.contains(&dep) {
            seen.push(dep);
        }
    }
    seen.into_iter().take(limit.max(1) as usize).collect()
}

fn pydantic_type(value: &Value) -> &'static str {
    match value {
        Value::Null => "NoneType",
        Value::Bool(_) => "bool",
        Value::Number(number) if number.is_i64() || number.is_u64() => "int",
        Value::Number(_) => "float",
        Value::String(_) => "str",
        Value::Array(_) => "list",
        Value::Object(_) => "dict",
    }
}

fn pydantic_input(value: &Value) -> String {
    match value {
        Value::String(text) => format!("'{text}'"),
        other => other.to_string(),
    }
}

fn validation(tool: &str, field: &str, detail: &str) -> Fail {
    Fail::Py(
        "ValidationError",
        format!("1 validation error for {tool}\n{field}\n  {detail}"),
    )
}

fn parse_args(args: &Map<String, Value>) -> Result<(String, i64, f64), Fail> {
    const TOOL: &str = "cve_enrich_dependencies";
    let path = match args.get("path") {
        None => {
            return Err(validation(
                TOOL,
                "path",
                "Field required [type=missing, input_value={}, input_type=dict]",
            ));
        }
        Some(Value::String(path)) => path.clone(),
        Some(value) => {
            return Err(validation(
                TOOL,
                "path",
                &format!(
                    "Input should be a valid string [type=string_type, input_value={}, input_type={}]",
                    pydantic_input(value),
                    pydantic_type(value)
                ),
            ));
        }
    };
    let limit = match args.get("limit") {
        None => 100,
        Some(Value::Number(number)) if number.is_i64() || number.is_u64() => {
            number.as_i64().unwrap_or(i64::MAX)
        }
        Some(Value::Number(_)) => {
            return Err(validation(
                TOOL,
                "limit",
                "Input should be a valid integer, got a number with a fractional part [type=int_from_float, input_value=1.5, input_type=float]",
            ));
        }
        Some(value) => {
            return Err(validation(
                TOOL,
                "limit",
                &format!(
                    "Input should be a valid integer, unable to parse string as an integer [type=int_parsing, input_value={}, input_type={}]",
                    pydantic_input(value),
                    pydantic_type(value)
                ),
            ));
        }
    };
    let min_score = match args.get("min_score") {
        None => 7.0,
        Some(Value::Number(number)) => number.as_f64().unwrap_or(7.0),
        Some(value) => {
            return Err(validation(
                TOOL,
                "min_score",
                &format!(
                    "Input should be a valid number, unable to parse string as a number [type=float_parsing, input_value={}, input_type={}]",
                    pydantic_input(value),
                    pydantic_type(value)
                ),
            ));
        }
    };
    Ok((path, limit, min_score))
}

fn fail_from(error: EnrichError) -> Result<Value, Fail> {
    match error {
        EnrichError::Json(value) => Ok(Value::String(dump(&value))),
        EnrichError::Py(kind, message) => Err(Fail::Py(kind, message)),
    }
}

async fn enrich(
    path: &str,
    limit: i64,
    min_score: f64,
    engagement: &str,
    runtime: &Runtime,
) -> Result<Value, EnrichError> {
    let dep_path = Path::new(path);
    if !path_exists(dep_path) {
        return Err(EnrichError::Json(
            json!({"error": format!("file not found: {path}")}),
        ));
    }
    let deps = parse_dependencies(dep_path).map_err(|error| {
        EnrichError::Json(json!({"error": format!("dependency parse failed: {error}")}))
    })?;
    let manifest = manifest_path(dep_path);
    let chains = dependency_chains(dep_path).map_err(|error| {
        EnrichError::Json(json!({"error": format!("dependency parse failed: {error}")}))
    })?;
    let planned = planned(deps, limit);
    if planned.is_empty() {
        let name = dep_path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("");
        return Err(EnrichError::Json(
            json!({"error": format!("unsupported or empty dependency file: {name}")}),
        ));
    }

    let mut lookups = Vec::new();
    let mut malicious = Vec::new();
    let mut unverified = Vec::new();
    for dep in &planned {
        let advisories = runtime
            .packages
            .lookup(&dep.name, &dep.version, &dep.ecosystem)
            .await;
        let malicious_ids = advisories.malicious_ids();
        if !malicious_ids.is_empty() {
            malicious.push(json!({
                "dependency": format!("{}@{}", dep.name, dep.version),
                "ecosystem": dep.ecosystem,
                "ids": malicious_ids,
            }));
        }
        if advisories.status != LookupStatus::Ok {
            unverified.push(json!({
                "dependency": format!("{}@{}", dep.name, dep.version),
                "ecosystem": dep.ecosystem,
                "status": advisories.status,
                "error": advisories.error,
            }));
        }
        let mut cve_ids: Vec<String> = advisories
            .ids
            .into_iter()
            .filter(|id| id.starts_with("CVE-"))
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        cve_ids.sort();
        let records = if cve_ids.is_empty() {
            Vec::new()
        } else {
            runtime
                .cves
                .lookup_ids(&cve_ids)
                .await
                .map_err(|error| EnrichError::Py("RuntimeError", error))?
                .into_iter()
                .filter(|record| record.score() >= min_score)
                .collect()
        };
        lookups.push((dep.clone(), records));
    }

    if runtime.require_live_config {
        enrich_config_error().map_err(|error| EnrichError::Py("KGStoreConfigError", error))?;
    }

    let mut added = 0usize;
    let mut kept = Vec::new();
    for (dep, records) in lookups {
        let props = provenance(&dep, manifest.as_deref(), &chains);
        let label = format!("{}@{}", dep.name, dep.version);
        let service_key = format!("dependency::{}::{}", dep.ecosystem, label);
        let mut service_props = props.clone();
        service_props.insert("key".into(), json!(service_key.clone()));
        service_props.insert("component_type".into(), json!("dependency"));
        service_props.insert("package".into(), json!(dep.name.clone()));
        service_props.insert("version".into(), json!(dep.version.clone()));
        service_props.insert("ecosystem".into(), json!(dep.ecosystem.clone()));
        service_props.insert("source".into(), json!("dependency-enricher"));
        let service_id = runtime
            .graph
            .upsert_node(
                engagement,
                &EnrichNode {
                    kind: "Service".into(),
                    label: label.clone(),
                    key: service_key,
                    props: service_props,
                },
            )
            .await
            .map_err(|error| EnrichError::Py("RuntimeError", error))?;

        for record in records {
            if !record.cve_id.starts_with("CVE-") {
                continue;
            }
            let score = record.score();
            let (raw_severity, severity) = reported_severity(
                score,
                props
                    .get("reachability_level")
                    .and_then(Value::as_str)
                    .unwrap_or("declared"),
            );
            let cve_key = format!("cve::{}", record.cve_id);
            let mut cve_props = Map::new();
            cve_props.insert("key".into(), json!(cve_key.clone()));
            cve_props.insert("cvss".into(), json!(record.cvss));
            cve_props.insert("epss".into(), json!(record.epss));
            cve_props.insert("kev".into(), json!(record.kev));
            cve_props.insert("score".into(), json!(score));
            cve_props.insert("source".into(), json!("nvd+epss+osv"));
            let cve_id = runtime
                .graph
                .upsert_node(
                    engagement,
                    &EnrichNode {
                        kind: "CVE".into(),
                        label: record.cve_id.clone(),
                        key: cve_key,
                        props: cve_props,
                    },
                )
                .await
                .map_err(|error| EnrichError::Py("RuntimeError", error))?;
            let vuln_key = format!("dep-vuln::{}::{}::{}", dep.ecosystem, label, record.cve_id);
            let mut vuln_props = props.clone();
            vuln_props.insert("key".into(), json!(vuln_key.clone()));
            vuln_props.insert("package".into(), json!(dep.name.clone()));
            vuln_props.insert("version".into(), json!(dep.version.clone()));
            vuln_props.insert("ecosystem".into(), json!(dep.ecosystem.clone()));
            vuln_props.insert("cve_id".into(), json!(record.cve_id.clone()));
            vuln_props.insert("severity".into(), json!(severity));
            vuln_props.insert("raw_severity".into(), json!(raw_severity));
            vuln_props.insert("cvss".into(), json!(record.cvss));
            vuln_props.insert("cvss_vector".into(), json!(record.cvss_vector));
            vuln_props.insert("epss".into(), json!(record.epss));
            vuln_props.insert("epss_percentile".into(), json!(record.epss_percentile));
            vuln_props.insert("kev".into(), json!(record.kev));
            vuln_props.insert("score".into(), json!(score));
            vuln_props.insert("summary".into(), json!(record.summary.clone()));
            vuln_props.insert("references".into(), json!(record.references.clone()));
            vuln_props.insert("source".into(), json!("dependency-enricher"));
            let vuln_id = runtime
                .graph
                .upsert_node(
                    engagement,
                    &EnrichNode {
                        kind: "Vulnerability".into(),
                        label: format!("{label} affected by {}", record.cve_id),
                        key: vuln_key,
                        props: vuln_props,
                    },
                )
                .await
                .map_err(|error| EnrichError::Py("RuntimeError", error))?;
            for (src, dst, kind) in [
                (service_id.as_str(), cve_id.as_str(), "AFFECTS"),
                (service_id.as_str(), vuln_id.as_str(), "HAS_VULN"),
                (vuln_id.as_str(), cve_id.as_str(), "MAPS_TO"),
            ] {
                runtime
                    .graph
                    .upsert_edge(
                        engagement,
                        &EnrichEdge {
                            src: src.into(),
                            dst: dst.into(),
                            kind: kind.into(),
                            weight: 0.5,
                        },
                    )
                    .await
                    .map_err(|error| EnrichError::Py("RuntimeError", error))?;
            }
            let mut item = Map::new();
            item.insert("dependency".into(), json!(label.clone()));
            item.insert("ecosystem".into(), json!(dep.ecosystem.clone()));
            item.insert("cve".into(), json!(record.cve_id.clone()));
            item.insert("score".into(), json!(score));
            item.insert("severity".into(), json!(severity));
            item.insert("raw_severity".into(), json!(raw_severity));
            item.insert("kev".into(), json!(record.kev));
            item.insert(
                "dependency_chain".into(),
                props
                    .get("dependency_chain")
                    .cloned()
                    .unwrap_or_else(|| json!([])),
            );
            item.insert(
                "reachability_level".into(),
                props
                    .get("reachability_level")
                    .cloned()
                    .unwrap_or_else(|| json!("declared")),
            );
            kept.push(Value::Object(item));
            added += 1;
        }
    }

    kept.sort_by(|left, right| {
        right["score"]
            .as_f64()
            .unwrap_or(0.0)
            .total_cmp(&left["score"].as_f64().unwrap_or(0.0))
    });
    kept.truncate(100);
    let stats = runtime
        .graph
        .stats(engagement)
        .await
        .map_err(|error| EnrichError::Py("RuntimeError", error))?;
    let mut response = Map::new();
    response.insert("dependencies_scanned".into(), json!(planned.len()));
    response.insert("high_signal_records".into(), json!(added));
    response.insert("results".into(), Value::Array(kept));
    response.insert("malicious_dependencies".into(), Value::Array(malicious));
    response.insert("unverified_dependencies".into(), Value::Array(unverified));
    response.insert("stats".into(), stats);
    if let Some(path) = manifest {
        response.insert("manifest_path".into(), json!(path));
    }
    Ok(Value::Object(response))
}

fn live_runtime() -> Runtime {
    Runtime {
        packages: Arc::new(LivePackages),
        cves: Arc::new(LiveCves(host_cve_service())),
        graph: live_enrichment_graph(),
        require_live_config: true,
    }
}

async fn run_tool(args: Map<String, Value>, state: Value, runtime: Runtime) -> Result<Value, Fail> {
    let (path, limit, min_score) = parse_args(&args)?;
    match enrich(
        &path,
        limit,
        min_score,
        &enrichment_engagement(&state),
        &runtime,
    )
    .await
    {
        Ok(value) => Ok(Value::String(dump(&value))),
        Err(error) => fail_from(error),
    }
}

pub fn tool() -> ToolRef {
    tool_fn(
        "cve_enrich_dependencies",
        "Parse a lockfile/manifest and enrich the graph with ranked CVE findings.\n\n    Supported files:\n      - requirements.txt\n      - package-lock.json\n      - go.sum\n      - Cargo.lock\n\n    ``malicious_dependencies`` lists known malware. ``unverified_dependencies``\n    lists packages OSV did not fully answer for; do not report them as clean.\n    ",
        json!({
            "type": "object",
            "properties": {
                "path": {"type": "string"},
                "limit": {"type": "integer", "default": 100},
                "min_score": {"type": "number", "default": 7.0}
            },
            "required": ["path"]
        }),
        |args, runtime| async move { run_tool(args, runtime.state, live_runtime()).await },
    )
    .into_ref()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::reporting::kg::tests::{ReportEnvGuard, env_lock};
    use crate::research::kg_compat::FakeEnrichmentGraph;
    use crate::research::lookup::cve_service_at;
    use quantum_agent_harness::prelude::{BackendRef, StateBackend};
    use std::sync::Mutex;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    struct WorkspaceEnv {
        _guard: ReportEnvGuard,
    }

    impl WorkspaceEnv {
        fn set(path: &Path) -> Self {
            let guard = env_lock();
            unsafe { std::env::set_var("DECEPTICON_WORKSPACE_PATH", path) };
            Self { _guard: guard }
        }
    }

    struct StubPackages {
        ids: Vec<String>,
        error: Option<String>,
        seen: Mutex<Vec<(String, String, String)>>,
    }

    struct StubCves {
        records: Vec<Exploitability>,
        error: Option<String>,
        seen: Mutex<Vec<Vec<String>>>,
    }

    impl PackageLookup for StubPackages {
        fn lookup<'a>(
            &'a self,
            package: &'a str,
            version: &'a str,
            ecosystem: &'a str,
        ) -> Fut<'a, PackageAdvisories> {
            Box::pin(async move {
                self.seen
                    .lock()
                    .unwrap()
                    .push((package.into(), version.into(), ecosystem.into()));
                match &self.error {
                    Some(error) => PackageAdvisories::unavailable(error.clone()),
                    None => PackageAdvisories {
                        status: LookupStatus::Ok,
                        ids: self.ids.clone(),
                        error: None,
                    },
                }
            })
        }
    }

    impl CveLookup for StubCves {
        fn lookup_ids<'a>(
            &'a self,
            ids: &'a [String],
        ) -> Fut<'a, Result<Vec<Exploitability>, String>> {
            Box::pin(async move {
                self.seen.lock().unwrap().push(ids.to_vec());
                if let Some(error) = &self.error {
                    return Err(error.clone());
                }
                Ok(self
                    .records
                    .iter()
                    .filter(|record| ids.iter().any(|id| id == &record.cve_id))
                    .cloned()
                    .collect())
            })
        }
    }

    fn flask_record() -> Exploitability {
        let mut record = Exploitability::new("CVE-2024-1111");
        record.cvss = Some(9.8);
        record.epss = Some(0.8);
        record.kev = true;
        record
    }

    fn runtime_with(
        packages: StubPackages,
        cves: StubCves,
        graph: Arc<FakeEnrichmentGraph>,
    ) -> Runtime {
        Runtime {
            packages: Arc::new(packages),
            cves: Arc::new(cves),
            graph,
            require_live_config: false,
        }
    }

    async fn run_enrich(
        path: &Path,
        limit: i64,
        min_score: f64,
        runtime: &Runtime,
    ) -> Result<Value, EnrichError> {
        enrich(path.to_str().unwrap(), limit, min_score, "legacy", runtime).await
    }

    #[test]
    fn requirements_parser_keeps_pinned_lines_only() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("requirements.txt");
        fs::write(
            &path,
            "flask[async]==2.0.0\nflask==2.0.0; python_version>=\"3\"\nFlask==2.0.0\n# skip\n\n",
        )
        .unwrap();
        let deps = parse_dependencies(&path).unwrap();
        assert_eq!(
            deps,
            vec![
                Dependency {
                    name: "flask".into(),
                    version: "2.0.0".into(),
                    ecosystem: "PyPI".into()
                },
                Dependency {
                    name: "Flask".into(),
                    version: "2.0.0".into(),
                    ecosystem: "PyPI".into()
                }
            ]
        );
    }

    #[test]
    fn package_lock_v2_and_v1_parsers() {
        let dir = tempfile::tempdir().unwrap();
        let v2 = dir.path().join("package-lock.json");
        fs::write(
            &v2,
            json!({
                "packages": {
                    "": {"name": "root"},
                    "node_modules/lodash": {"version": "4.17.20"},
                    "node_modules/foo/node_modules/bar": {"name": "bar", "version": "1.0.0"}
                }
            })
            .to_string(),
        )
        .unwrap();
        let deps = parse_dependencies(&v2).unwrap();
        assert_eq!(deps[0].name, "lodash");
        assert_eq!(deps[1].name, "bar");
        let chains = dependency_chains(&v2).unwrap();
        assert_eq!(
            chains.get(&Dependency {
                name: "lodash".into(),
                version: "4.17.20".into(),
                ecosystem: "npm".into()
            }),
            Some(&vec!["lodash".into()])
        );
        assert_eq!(
            chains.get(&Dependency {
                name: "bar".into(),
                version: "1.0.0".into(),
                ecosystem: "npm".into()
            }),
            Some(&vec!["foo".into(), "bar".into()])
        );
        let v1 = dir.path().join("v1").join("package-lock.json");
        fs::create_dir_all(v1.parent().unwrap()).unwrap();
        fs::write(
            &v1,
            json!({
                "dependencies": {
                    "lodash": {"version": "4.17.20", "dependencies": {"x": {"version": "1.0.0"}}}
                }
            })
            .to_string(),
        )
        .unwrap();
        let deps = parse_dependencies(&v1).unwrap();
        let names: BTreeSet<_> = deps.iter().map(|dep| dep.name.as_str()).collect();
        assert_eq!(names, BTreeSet::from(["lodash", "x"]));
        assert!(dependency_chains(&v1).unwrap().is_empty());
    }

    #[test]
    fn go_sum_and_cargo_lock_parsers() {
        let dir = tempfile::tempdir().unwrap();
        let go = dir.path().join("go.sum");
        fs::write(
            &go,
            "github.com/foo/bar v1.2.3 h1:abc\ngithub.com/foo/bar/go.mod v1.2.3/go.mod h1:def\n",
        )
        .unwrap();
        assert_eq!(
            parse_dependencies(&go).unwrap(),
            vec![Dependency {
                name: "github.com/foo/bar".into(),
                version: "v1.2.3".into(),
                ecosystem: "Go".into()
            }]
        );
        let cargo = dir.path().join("Cargo.lock");
        fs::write(&cargo, "[[package]]\nname = \"solo\"\n").unwrap();
        assert!(parse_dependencies(&cargo).unwrap().is_empty());
        fs::write(
            &cargo,
            "[[package]]\nname = \"serde\"\nversion = \"1.0.0\"\n",
        )
        .unwrap();
        assert_eq!(parse_dependencies(&cargo).unwrap()[0].name, "serde");
    }

    #[test]
    fn severity_ceiling_caps_declared_and_resolved() {
        assert_eq!(reported_severity(10.0, "declared"), ("critical", "low"));
        assert_eq!(reported_severity(8.91, "resolved"), ("high", "medium"));
        assert_eq!(reported_severity(10.0, "resolved"), ("critical", "medium"));
    }

    #[test]
    fn flask_node_ids_match_python() {
        assert_eq!(
            crate::research::kg_compat::enrich_node_id("Service", "dependency::PyPI::flask@2.0.0"),
            "63fbb19ca3b0f3ba"
        );
        assert_eq!(
            crate::research::kg_compat::enrich_node_id("CVE", "cve::CVE-2024-1111"),
            "287378164b98f4e4"
        );
        assert_eq!(
            crate::research::kg_compat::enrich_node_id(
                "Vulnerability",
                "dep-vuln::PyPI::flask@2.0.0::CVE-2024-1111"
            ),
            "5686cb4b1422e214"
        );
    }

    #[tokio::test]
    async fn flask_fixture_writes_graph_and_ranked_json() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("requirements.txt");
        fs::write(&path, "flask==2.0.0\n").unwrap();
        let _workspace = WorkspaceEnv::set(dir.path());
        let graph = Arc::new(FakeEnrichmentGraph::default());
        let runtime = runtime_with(
            StubPackages {
                ids: vec!["CVE-2024-1111".into(), "GHSA-foo".into()],
                error: None,
                seen: Mutex::new(Vec::new()),
            },
            StubCves {
                records: vec![flask_record()],
                error: None,
                seen: Mutex::new(Vec::new()),
            },
            Arc::clone(&graph),
        );
        let value = run_enrich(&path, 100, 7.0, &runtime).await.unwrap();
        let keys: Vec<_> = value.as_object().unwrap().keys().cloned().collect();
        assert_eq!(
            keys,
            [
                "dependencies_scanned",
                "high_signal_records",
                "results",
                "malicious_dependencies",
                "unverified_dependencies",
                "stats",
                "manifest_path"
            ]
        );
        assert_eq!(value["dependencies_scanned"], 1);
        assert_eq!(value["high_signal_records"], 1);
        assert_eq!(value["results"][0]["cve"], "CVE-2024-1111");
        assert_eq!(value["results"][0]["severity"], "low");
        assert_eq!(value["results"][0]["raw_severity"], "critical");
        assert_eq!(value["manifest_path"], "requirements.txt");
        let result_keys: Vec<_> = value["results"][0]
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect();
        assert_eq!(
            result_keys,
            [
                "dependency",
                "ecosystem",
                "cve",
                "score",
                "severity",
                "raw_severity",
                "kev",
                "dependency_chain",
                "reachability_level"
            ]
        );
        assert_eq!(
            graph.node_ids(),
            ["63fbb19ca3b0f3ba", "287378164b98f4e4", "5686cb4b1422e214"]
        );
        assert_eq!(graph.edge_kinds(), ["AFFECTS", "HAS_VULN", "MAPS_TO"]);
        assert_eq!(
            value["stats"],
            json!({
                "nodes": 3,
                "edges": 3,
                "node.Service": 1,
                "node.CVE": 1,
                "node.Vulnerability": 1,
                "edge.AFFECTS": 1,
                "edge.HAS_VULN": 1,
                "edge.MAPS_TO": 1
            })
        );
        assert!(value["stats"].get("backend").is_none());
    }

    #[tokio::test]
    async fn ghsa_only_writes_service_and_drops_min_score() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("requirements.txt");
        fs::write(&path, "flask==2.0.0\n").unwrap();
        let graph = Arc::new(FakeEnrichmentGraph::default());
        let runtime = runtime_with(
            StubPackages {
                ids: vec!["GHSA-foo".into()],
                error: None,
                seen: Mutex::new(Vec::new()),
            },
            StubCves {
                records: vec![],
                error: None,
                seen: Mutex::new(Vec::new()),
            },
            Arc::clone(&graph),
        );
        let value = run_enrich(&path, 100, 7.0, &runtime).await.unwrap();
        assert_eq!(value["high_signal_records"], 0);
        assert_eq!(graph.node_ids(), ["63fbb19ca3b0f3ba"]);
        let mut low = Exploitability::new("CVE-2024-1111");
        low.cvss = Some(6.9);
        let runtime = runtime_with(
            StubPackages {
                ids: vec!["CVE-2024-1111".into()],
                error: None,
                seen: Mutex::new(Vec::new()),
            },
            StubCves {
                records: vec![low],
                error: None,
                seen: Mutex::new(Vec::new()),
            },
            Arc::new(FakeEnrichmentGraph::default()),
        );
        let value = run_enrich(&path, 100, 7.0, &runtime).await.unwrap();
        assert_eq!(value["high_signal_records"], 0);
    }

    #[tokio::test]
    async fn limit_zero_scans_one_and_results_cap_at_100() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("requirements.txt");
        let body: String = (0..101)
            .map(|index| format!("pkg{index}==1.0.0\n"))
            .collect();
        fs::write(&path, body).unwrap();
        let graph = Arc::new(FakeEnrichmentGraph::default());
        let runtime = runtime_with(
            StubPackages {
                ids: vec![],
                error: None,
                seen: Mutex::new(Vec::new()),
            },
            StubCves {
                records: vec![],
                error: None,
                seen: Mutex::new(Vec::new()),
            },
            graph,
        );
        let value = run_enrich(&path, 0, 7.0, &runtime).await.unwrap();
        assert_eq!(value["dependencies_scanned"], 1);
        let mut record = Exploitability::new("CVE-2024-3333");
        record.cvss = Some(9.8);
        record.kev = true;
        let graph = Arc::new(FakeEnrichmentGraph::default());
        let runtime = runtime_with(
            StubPackages {
                ids: vec!["CVE-2024-3333".into()],
                error: None,
                seen: Mutex::new(Vec::new()),
            },
            StubCves {
                records: vec![record],
                error: None,
                seen: Mutex::new(Vec::new()),
            },
            Arc::clone(&graph),
        );
        let value = run_enrich(&path, 101, 7.0, &runtime).await.unwrap();
        assert_eq!(value["high_signal_records"], 101);
        assert_eq!(value["results"].as_array().unwrap().len(), 100);
        assert_eq!(value["stats"]["nodes"], 203);
    }

    #[tokio::test]
    async fn json_errors_and_outside_manifest_omit() {
        let missing = run_enrich(
            Path::new("/no/such/file.txt"),
            100,
            7.0,
            &runtime_with(
                StubPackages {
                    ids: vec![],
                    error: None,
                    seen: Mutex::new(Vec::new()),
                },
                StubCves {
                    records: vec![],
                    error: None,
                    seen: Mutex::new(Vec::new()),
                },
                Arc::new(FakeEnrichmentGraph::default()),
            ),
        )
        .await
        .unwrap_err();
        match missing {
            EnrichError::Json(value) => {
                assert_eq!(value["error"], "file not found: /no/such/file.txt")
            }
            other => panic!("{other:?}"),
        }
        let dir = tempfile::tempdir().unwrap();
        let setup = dir.path().join("setup.py");
        fs::write(&setup, "from setuptools import setup\n").unwrap();
        let err = run_enrich(
            &setup,
            100,
            7.0,
            &runtime_with(
                StubPackages {
                    ids: vec![],
                    error: None,
                    seen: Mutex::new(Vec::new()),
                },
                StubCves {
                    records: vec![],
                    error: None,
                    seen: Mutex::new(Vec::new()),
                },
                Arc::new(FakeEnrichmentGraph::default()),
            ),
        )
        .await
        .unwrap_err();
        match err {
            EnrichError::Json(value) => {
                assert_eq!(
                    value["error"],
                    "unsupported or empty dependency file: setup.py"
                )
            }
            other => panic!("{other:?}"),
        }
        let _workspace = WorkspaceEnv::set(dir.path());
        let outside_dir = tempfile::tempdir().unwrap();
        let outside = outside_dir.path().join("requirements.txt");
        fs::write(&outside, "flask==2.0.0\n").unwrap();
        let runtime = runtime_with(
            StubPackages {
                ids: vec!["CVE-2024-1111".into()],
                error: None,
                seen: Mutex::new(Vec::new()),
            },
            StubCves {
                records: vec![flask_record()],
                error: None,
                seen: Mutex::new(Vec::new()),
            },
            Arc::new(FakeEnrichmentGraph::default()),
        );
        let value = run_enrich(&outside, 100, 7.0, &runtime).await.unwrap();
        assert!(value.get("manifest_path").is_none());
    }

    #[tokio::test]
    async fn empty_path_matches_python_cwd_parse() {
        let err = run_enrich(
            Path::new(""),
            100,
            7.0,
            &runtime_with(
                StubPackages {
                    ids: vec![],
                    error: None,
                    seen: Mutex::new(Vec::new()),
                },
                StubCves {
                    records: vec![],
                    error: None,
                    seen: Mutex::new(Vec::new()),
                },
                Arc::new(FakeEnrichmentGraph::default()),
            ),
        )
        .await
        .unwrap_err();
        match err {
            EnrichError::Json(value) => {
                assert_eq!(value["error"], "unsupported or empty dependency file: ")
            }
            other => panic!("{other:?}"),
        }
    }

    #[tokio::test]
    async fn malware_is_reported_even_without_a_cve() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("requirements.txt");
        fs::write(&path, "flask==2.0.0\n").unwrap();
        let value = run_enrich(
            &path,
            100,
            7.0,
            &runtime_with(
                StubPackages {
                    ids: vec!["MAL-2025-1".into()],
                    error: None,
                    seen: Mutex::new(Vec::new()),
                },
                StubCves {
                    records: vec![],
                    error: None,
                    seen: Mutex::new(Vec::new()),
                },
                Arc::new(FakeEnrichmentGraph::default()),
            ),
        )
        .await
        .unwrap();
        assert_eq!(
            value["malicious_dependencies"],
            json!([{"dependency":"flask@2.0.0","ecosystem":"PyPI","ids":["MAL-2025-1"]}])
        );
        assert_eq!(value["unverified_dependencies"], json!([]));
    }

    #[tokio::test]
    async fn failed_lookups_are_listed_and_inventories_stay_unattached() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("requirements.txt");
        fs::write(&path, "flask==2.0.0\nrequests==2.31.0\n").unwrap();
        let value = run_enrich(
            &path,
            100,
            7.0,
            &runtime_with(
                StubPackages {
                    ids: vec![],
                    error: Some("osv down".into()),
                    seen: Mutex::new(Vec::new()),
                },
                StubCves {
                    records: vec![],
                    error: None,
                    seen: Mutex::new(Vec::new()),
                },
                Arc::new(FakeEnrichmentGraph::default()),
            ),
        )
        .await
        .unwrap();
        assert_eq!(
            value["unverified_dependencies"],
            json!([
                {"dependency":"flask@2.0.0","ecosystem":"PyPI","status":"unavailable","error":"osv down"},
                {"dependency":"requests@2.31.0","ecosystem":"PyPI","status":"unavailable","error":"osv down"}
            ])
        );
        assert_eq!(crate::research::package::tool().name(), "cve_by_package");
        assert_eq!(
            crate::research::package::enrich_tool().name(),
            "cve_enrich_dependencies"
        );
        let names: Vec<_> = crate::research::kg_compat::tools()
            .iter()
            .map(|tool| tool.name().to_owned())
            .collect();
        assert_eq!(
            names,
            [
                "kg_add_node",
                "kg_add_edge",
                "kg_query",
                "kg_neighbors",
                "kg_stats"
            ]
        );
        let backend: BackendRef = Arc::new(StateBackend);
        for spec in crate::roles::builtin_roster().specs {
            let tools = crate::roles::tools_for_role(&spec.name, &[], &[], &[], &backend);
            assert!(
                tools
                    .iter()
                    .all(|tool| tool.name() != "cve_enrich_dependencies"),
                "{} attached enrichment",
                spec.name
            );
        }
    }

    async fn serve_osv() -> (String, tokio::task::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let mut buffer = [0u8; 4096];
                    let _ = stream.read(&mut buffer).await;
                    let body = json!({"vulns":[{"id":"CVE-2024-1111"}]}).to_string();
                    let response = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(response.as_bytes()).await;
                });
            }
        });
        (format!("http://{address}/v1/query"), handle)
    }

    async fn serve_cves(count: usize) -> (String, tokio::task::JoinHandle<()>) {
        serve_cve_intel(count, 9.8, "0.8", &[]).await
    }

    async fn serve_cve_intel(
        count: usize,
        cvss: f64,
        epss: &str,
        kev_ids: &[&str],
    ) -> (String, tokio::task::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let epss = epss.to_owned();
        let kev_ids: Vec<String> = kev_ids.iter().map(|id| (*id).to_owned()).collect();
        let handle = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let epss = epss.clone();
                let kev_ids = kev_ids.clone();
                tokio::spawn(async move {
                    let mut buffer = [0u8; 8192];
                    let size = stream.read(&mut buffer).await.unwrap_or(0);
                    let request = String::from_utf8_lossy(&buffer[..size]);
                    let body = if request.contains("/kev") {
                        json!({
                            "vulnerabilities": kev_ids
                                .iter()
                                .map(|id| json!({"cveID": id}))
                                .collect::<Vec<_>>()
                        })
                        .to_string()
                    } else if request.contains("/epss") {
                        json!({"data":[{"epss": epss, "percentile":"0.9"}]}).to_string()
                    } else {
                        json!({"vulnerabilities":[{"cve":{
                            "metrics":{"cvssMetricV31":[{"cvssData":{"baseScore": cvss}}]}
                        }}]})
                        .to_string()
                    };
                    let response = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(response.as_bytes()).await;
                });
            }
        });
        let _ = count;
        (format!("http://{address}"), handle)
    }

    #[tokio::test]
    async fn loopback_osv_and_more_than_eight_cves() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("requirements.txt");
        fs::write(&path, "flask==2.0.0\n").unwrap();
        let (osv, _osv_task) = serve_osv().await;
        let ids: Vec<String> = (0..9)
            .map(|index| format!("CVE-2024-1{index:03}"))
            .collect();
        let (base, _cve_task) = serve_cves(9).await;
        let runtime = Runtime {
            packages: Arc::new(BoundPackages(package_service_at(osv.parse().unwrap()))),
            cves: Arc::new(BoundCves(Arc::new(cve_service_at(
                format!("{base}/nvd").parse().unwrap(),
                format!("{base}/epss").parse().unwrap(),
                format!("{base}/kev").parse().unwrap(),
                Some(dir.path().join("cve.json")),
            )))),
            graph: Arc::new(FakeEnrichmentGraph::default()),
            require_live_config: false,
        };
        let stub = Runtime {
            packages: Arc::new(StubPackages {
                ids: ids.clone(),
                error: None,
                seen: Mutex::new(Vec::new()),
            }),
            cves: runtime.cves.clone(),
            graph: runtime.graph.clone(),
            require_live_config: false,
        };
        let value = run_enrich(&path, 100, 0.0, &stub).await.unwrap();
        assert_eq!(value["high_signal_records"], 9);
        let live = run_enrich(&path, 100, 0.0, &runtime).await.unwrap();
        assert_eq!(live["high_signal_records"], 1);
    }

    #[tokio::test]
    async fn loopback_kev_cve_keeps_unboosted_score_and_drops_below_min_score() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("requirements.txt");
        fs::write(&path, "flask==2.0.0\n").unwrap();
        let (osv, _osv_task) = serve_osv().await;
        let (base, _cve_task) = serve_cve_intel(1, 5.0, "0.01", &["CVE-2024-1111"]).await;
        let runtime = Runtime {
            packages: Arc::new(BoundPackages(package_service_at(osv.parse().unwrap()))),
            cves: Arc::new(BoundCves(Arc::new(cve_service_at(
                format!("{base}/nvd").parse().unwrap(),
                format!("{base}/epss").parse().unwrap(),
                format!("{base}/kev").parse().unwrap(),
                Some(dir.path().join("cve.json")),
            )))),
            graph: Arc::new(FakeEnrichmentGraph::default()),
            require_live_config: false,
        };
        let dropped = run_enrich(&path, 100, 7.0, &runtime).await.unwrap();
        assert_eq!(dropped["high_signal_records"], 0);
        assert!(dropped["results"].as_array().unwrap().is_empty());
        let kept = run_enrich(&path, 100, 0.0, &runtime).await.unwrap();
        assert_eq!(kept["high_signal_records"], 1);
        assert_eq!(kept["results"][0]["cve"], "CVE-2024-1111");
        assert_eq!(kept["results"][0]["kev"], false);
        assert!(kept["results"][0]["score"].as_f64().unwrap() < 7.0);
    }

    #[tokio::test]
    #[ignore = "requires live NVD and EPSS"]
    async fn live_cve_2002_0367_matches_python_enrich_without_kev() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("requirements.txt");
        fs::write(&path, "flask==2.0.0\n").unwrap();
        let runtime = Runtime {
            packages: Arc::new(StubPackages {
                ids: vec!["CVE-2002-0367".into()],
                error: None,
                seen: Mutex::new(Vec::new()),
            }),
            cves: Arc::new(LiveCves(host_cve_service())),
            graph: Arc::new(FakeEnrichmentGraph::default()),
            require_live_config: false,
        };
        let dropped = run_enrich(&path, 100, 7.0, &runtime).await.unwrap();
        assert_eq!(dropped["high_signal_records"], 0);
        assert!(dropped["results"].as_array().unwrap().is_empty());
        let kept = run_enrich(&path, 100, 0.0, &runtime).await.unwrap();
        assert_eq!(kept["high_signal_records"], 1);
        assert_eq!(kept["results"][0]["cve"], "CVE-2002-0367");
        assert_eq!(kept["results"][0]["kev"], false);
        assert!(kept["results"][0]["score"].as_f64().unwrap() < 7.0);
        let public = host_cve_service().lookup("CVE-2002-0367").await.unwrap();
        assert!(public[0].kev);
        assert!(public[0].score() >= 9.0);
    }

    #[tokio::test]
    async fn closed_port_degrades_without_raise() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("requirements.txt");
        fs::write(&path, "flask==2.0.0\n").unwrap();
        let runtime = Runtime {
            packages: Arc::new(BoundPackages(package_service_at(
                "http://127.0.0.1:1/v1/query".parse().unwrap(),
            ))),
            cves: Arc::new(BoundCves(Arc::new(cve_service_at(
                "http://127.0.0.1:1/nvd".parse().unwrap(),
                "http://127.0.0.1:1/epss".parse().unwrap(),
                "http://127.0.0.1:1/kev".parse().unwrap(),
                Some(dir.path().join("cve.json")),
            )))),
            graph: Arc::new(FakeEnrichmentGraph::default()),
            require_live_config: false,
        };
        let value = run_enrich(&path, 100, 7.0, &runtime).await.unwrap();
        assert_eq!(value["high_signal_records"], 0);
        assert_eq!(value["dependencies_scanned"], 1);
        assert_eq!(value["unverified_dependencies"][0]["status"], "unavailable");
    }

    #[test]
    fn missing_path_is_validation_error() {
        let args = Map::new();
        let err = parse_args(&args).unwrap_err();
        match err {
            Fail::Py(kind, _) => assert_eq!(kind, "ValidationError"),
            other => panic!("{other:?}"),
        }
    }
}
