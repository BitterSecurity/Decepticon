use std::{
    collections::BTreeMap,
    env, fs,
    path::{Path, PathBuf},
};

use serde::Deserialize;
use sha2::{Digest, Sha256};

const INVENTORY_PATH: &str = "assets/work_graph_inventory.json";
const MANIFEST_PATH: &str = "assets/work_graph_manifest.json";
const API_CONTRACT_PATH: &str = "assets/work_quantum_api_contract.json";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Inventory {
    groups: BTreeMap<String, Vec<InventoryFile>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct InventoryFile {
    path: String,
    sha256: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    graph_id: String,
    state_contract_version: String,
    prompt_revision: String,
    tool_contract_revision: String,
    middleware_revision: String,
    role_roster_revision: String,
    quantum_api_contract_version: String,
    observation_policy_revision: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ApiContract {
    quantum_api_contract_version: String,
    source_repository: String,
    source_revision: String,
    source_tree: String,
    cargo_packages: BTreeMap<String, String>,
}

fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

// The local package version is release metadata, not a Work graph contract.
// Use the v3.0.0 source value as a stable serialization anchor so a dev-version
// sync does not invalidate stored runs from the published v3.0.0 runtime.
const GRAPH_VERSION_ANCHOR: &str = "2.2.2-dev";

fn graph_revision_bytes(path: &str, bytes: &[u8], local_version: &str) -> Vec<u8> {
    let (needle, replacement) = match path {
        "Cargo.toml" => (
            format!("version = \"{local_version}\""),
            format!("version = \"{GRAPH_VERSION_ANCHOR}\""),
        ),
        "Cargo.lock" => (
            format!("name = \"decepticon-quantum-runtime\"\nversion = \"{local_version}\""),
            format!("name = \"decepticon-quantum-runtime\"\nversion = \"{GRAPH_VERSION_ANCHOR}\""),
        ),
        _ => return bytes.to_vec(),
    };
    let text = std::str::from_utf8(bytes).expect("UTF-8 Cargo version source");
    assert_eq!(
        text.matches(&needle).count(),
        1,
        "expected one local package version in {path}"
    );
    text.replacen(&needle, &replacement, 1).into_bytes()
}

fn group_revision(root: &Path, files: &[InventoryFile]) -> String {
    let mut hasher = Sha256::new();
    let local_version = env::var("CARGO_PKG_VERSION").expect("CARGO_PKG_VERSION");
    for file in files {
        let path = root.join(&file.path);
        let bytes = fs::read(&path).unwrap_or_else(|error| {
            panic!(
                "cannot read Work graph inventory file {}: {error}",
                path.display()
            )
        });
        let actual = digest(&bytes);
        assert_eq!(
            actual, file.sha256,
            "Work graph inventory is stale for {}; update its digest and manifest revision",
            file.path
        );
        hasher.update(file.path.as_bytes());
        hasher.update([0]);
        hasher.update(graph_revision_bytes(&file.path, &bytes, &local_version));
        hasher.update([0]);
        println!("cargo:rerun-if-changed={}", file.path);
    }
    format!("sha256:{:x}", hasher.finalize())
}

fn require_group<'a>(inventory: &'a Inventory, name: &str) -> &'a [InventoryFile] {
    inventory
        .groups
        .get(name)
        .unwrap_or_else(|| panic!("Work graph inventory is missing group {name}"))
}

fn package_version<'a>(cargo: &'a toml::Value, name: &str) -> Option<&'a str> {
    let dependency = cargo.get("dependencies")?.get(name)?;
    dependency
        .as_str()
        .or_else(|| dependency.get("version").and_then(toml::Value::as_str))
}

fn package_source<'a>(cargo: &'a toml::Value, name: &str, key: &str) -> Option<&'a str> {
    cargo.get("dependencies")?.get(name)?.get(key)?.as_str()
}

fn rust_string(value: &str) -> String {
    format!("{value:?}")
}

fn main() {
    let root = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    println!("cargo:rerun-if-changed={INVENTORY_PATH}");
    println!("cargo:rerun-if-changed={MANIFEST_PATH}");
    println!("cargo:rerun-if-changed={API_CONTRACT_PATH}");

    let inventory: Inventory = serde_json::from_slice(
        &fs::read(root.join(INVENTORY_PATH)).expect("checked-in Work graph inventory"),
    )
    .expect("valid Work graph inventory");
    let manifest: Manifest = serde_json::from_slice(
        &fs::read(root.join(MANIFEST_PATH)).expect("checked-in Work graph manifest"),
    )
    .expect("valid Work graph manifest");
    let api: ApiContract = serde_json::from_slice(
        &fs::read(root.join(API_CONTRACT_PATH)).expect("checked-in Quantum API contract"),
    )
    .expect("valid Quantum API contract");

    let cargo: toml::Value = fs::read_to_string(root.join("Cargo.toml"))
        .expect("quantum runtime Cargo.toml")
        .parse()
        .expect("valid quantum runtime Cargo.toml");
    let lock: toml::Value = fs::read_to_string(root.join("Cargo.lock"))
        .expect("quantum runtime Cargo.lock")
        .parse()
        .expect("valid quantum runtime Cargo.lock");
    assert_eq!(
        api.source_revision.len(),
        40,
        "Quantum source revision must be a full Git SHA"
    );
    assert_eq!(
        api.source_tree.len(),
        40,
        "Quantum source tree must be a full Git SHA"
    );
    for (package, expected) in &api.cargo_packages {
        assert_eq!(
            package_version(&cargo, package),
            Some(expected.as_str()),
            "{package} must match the checked-in Work Quantum API contract"
        );
        assert_eq!(
            package_source(&cargo, package, "git"),
            Some(api.source_repository.as_str()),
            "{package} must use the checked-in Quantum source repository"
        );
        assert_eq!(
            package_source(&cargo, package, "rev"),
            Some(api.source_revision.as_str()),
            "{package} must use the checked-in Quantum source revision"
        );
        let lock_package = lock["package"]
            .as_array()
            .expect("Cargo.lock packages")
            .iter()
            .find(|entry| entry["name"].as_str() == Some(package.as_str()))
            .unwrap_or_else(|| panic!("{package} is missing from Cargo.lock"));
        assert_eq!(
            lock_package["version"].as_str(),
            Some(expected.trim_start_matches('='))
        );
        let expected_source = format!(
            "git+{}?rev={}#{}",
            api.source_repository, api.source_revision, api.source_revision
        );
        assert_eq!(
            lock_package["source"].as_str(),
            Some(expected_source.as_str()),
            "{package} must resolve to the checked-in Quantum source revision"
        );
    }

    let revisions = BTreeMap::from([
        (
            "state_contract",
            group_revision(&root, require_group(&inventory, "state_contract")),
        ),
        (
            "prompts",
            group_revision(&root, require_group(&inventory, "prompts")),
        ),
        (
            "tools",
            group_revision(&root, require_group(&inventory, "tools")),
        ),
        (
            "middleware",
            group_revision(&root, require_group(&inventory, "middleware")),
        ),
        (
            "role_roster",
            group_revision(&root, require_group(&inventory, "role_roster")),
        ),
        (
            "quantum_api",
            group_revision(&root, require_group(&inventory, "quantum_api")),
        ),
        (
            "observation_policy",
            group_revision(&root, require_group(&inventory, "observation_policy")),
        ),
    ]);
    let quantum_api_contract_version = format!(
        "{}@{}",
        api.quantum_api_contract_version, revisions["quantum_api"]
    );

    assert_eq!(manifest.graph_id, "decepticon-work-v1");
    assert_eq!(manifest.state_contract_version, revisions["state_contract"]);
    assert_eq!(manifest.prompt_revision, revisions["prompts"]);
    assert_eq!(manifest.tool_contract_revision, revisions["tools"]);
    assert_eq!(manifest.middleware_revision, revisions["middleware"]);
    assert_eq!(manifest.role_roster_revision, revisions["role_roster"]);
    assert_eq!(
        manifest.quantum_api_contract_version,
        quantum_api_contract_version
    );
    assert_eq!(
        manifest.observation_policy_revision,
        revisions["observation_policy"]
    );

    let mut files = inventory
        .groups
        .values()
        .flatten()
        .map(|file| (file.path.as_str(), file.sha256.as_str()))
        .collect::<Vec<_>>();
    files.sort_unstable();
    files.dedup();
    let file_constants = files
        .iter()
        .map(|(path, sha)| format!("({}, {})", rust_string(path), rust_string(sha)))
        .collect::<Vec<_>>()
        .join(",\n    ");
    let generated = format!(
        "pub const WORK_GRAPH_STATE_CONTRACT_VERSION: &str = {};\n\
         pub const WORK_GRAPH_PROMPT_REVISION: &str = {};\n\
         pub const WORK_GRAPH_TOOL_CONTRACT_REVISION: &str = {};\n\
         pub const WORK_GRAPH_MIDDLEWARE_REVISION: &str = {};\n\
         pub const WORK_GRAPH_ROLE_ROSTER_REVISION: &str = {};\n\
         pub const WORK_GRAPH_QUANTUM_API_CONTRACT_VERSION: &str = {};\n\
         pub const WORK_GRAPH_OBSERVATION_POLICY_REVISION: &str = {};\n\
         #[cfg(test)]\n\
         pub const WORK_GRAPH_INVENTORY_FILES: &[(&str, &str)] = &[\n    {}\n];\n",
        rust_string(&revisions["state_contract"]),
        rust_string(&revisions["prompts"]),
        rust_string(&revisions["tools"]),
        rust_string(&revisions["middleware"]),
        rust_string(&revisions["role_roster"]),
        rust_string(&quantum_api_contract_version),
        rust_string(&revisions["observation_policy"]),
        file_constants,
    );
    fs::write(
        PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR")).join("work_graph_contract.rs"),
        generated,
    )
    .expect("write generated Work graph contract");
}
