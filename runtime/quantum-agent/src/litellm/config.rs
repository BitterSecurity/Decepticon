//! The runtime configuration: the base file with the requested routes, without
//! the routes that lack a credential.

use std::collections::{BTreeSet, HashSet};
use std::fs::{self, DirBuilder, OpenOptions, Permissions};
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::Path;

use quantum_agent_harness::prelude::Fail;
use rustix::fs::OFlags;
use serde_json::Value;

use super::requested::{is_configured, requested_models};
use super::routes::model_entry;
use super::tables::{Subscription, TABLES};
use super::{Env, variable};
use crate::python_file::{os_fail, read_text};
use crate::python_json::loads;
use crate::python_object::error_text;
use crate::python_tool::{item, python_error, strip};
use crate::python_yaml::{Fields, Node, Style, dump, load, replace};

const REFERENCE: &str = "os.environ/";
const BEDROCK_CREDENTIALS: [&[&str]; 5] = [
    &["AWS_PROFILE"],
    &["AWS_ACCESS_KEY_ID", "AWS_SECRET_ACCESS_KEY"],
    &["AWS_ROLE_ARN", "AWS_WEB_IDENTITY_TOKEN_FILE"],
    &["AWS_CONTAINER_CREDENTIALS_RELATIVE_URI"],
    &["AWS_CONTAINER_CREDENTIALS_FULL_URI"],
];

fn is_on(env: &Env, name: &str) -> bool {
    let value = strip(variable(env, name)).to_lowercase();
    matches!(value.as_str(), "true" | "1" | "yes" | "on")
}

/// The subscriptions that a `DECEPTICON_AUTH_*` variable turns on.
pub(super) fn subscriptions(env: &Env) -> impl Iterator<Item = &'static Subscription> {
    let all = TABLES.subscriptions.iter();
    all.filter(|(flag, _)| is_on(env, flag))
        .map(|(_, subscription)| subscription)
}

/// The routes of the current model catalog whose credentials are set.
pub(super) fn catalog_routes(catalog: &Path, env: &Env) -> Result<Vec<Node>, Fail> {
    let catalog = loads(&read_text(catalog)?)?;
    let mut routes = Vec::new();
    for route in crate::python_value::iterate(&catalog["routes"])? {
        let params = item(crate::python_tool::object(&route)?, "litellm_params")?;
        let references = ["api_key", "api_base"].iter().filter_map(|name| {
            let value = params.get(name).and_then(Value::as_str)?;
            value.strip_prefix(REFERENCE)
        });
        if references.into_iter().all(|name| is_configured(env, name)) {
            routes.push(Node::from(&route));
        }
    }
    Ok(routes)
}

fn no_attribute(node: &Node, name: &str) -> Fail {
    let message = format!("'{}' object has no attribute '{name}'", node.type_name());
    python_error("AttributeError", message)
}

/// The text to compare in a Python `value in names`, where `names` holds text.
fn hashable(node: &Node) -> Result<Option<&str>, Fail> {
    match node {
        Node::List(_) | Node::Map(_) => {
            let message = format!("unhashable type: '{}'", node.type_name());
            Err(python_error("TypeError", message))
        }
        other => Ok(other.as_str()),
    }
}

/// The names of the routes that are maps.
fn route_names(routes: &[Node]) -> Result<HashSet<String>, Fail> {
    let mut names = HashSet::new();
    for route in routes.iter().filter_map(Node::as_map) {
        if let Some(name) = route.get("model_name") {
            names.extend(hashable(name)?.map(str::to_owned));
        }
    }
    Ok(names)
}

/// `root` with `map[name] = value`.
fn with(root: &Node, map: &Node, name: &str, value: Node) -> Node {
    let mut changed: Fields = map
        .as_map()
        .map_or_else(Fields::new, |fields| fields.as_ref().clone());
    changed.insert(name.into(), value);
    replace(root, map, &Node::map(changed))
}

fn field(map: &Node, name: &str) -> Node {
    let found = map.as_map().and_then(|fields| fields.get(name)).cloned();
    found.unwrap_or(Node::Scalar(Value::Null))
}

/// `root` with `items` at the end of its list `list`.
fn appended(root: &Node, list: &Node, items: Vec<Node>) -> Node {
    if items.is_empty() {
        return root.clone();
    }
    let mut all: Vec<Node> = list
        .as_list()
        .map_or_else(Vec::new, |list| list.as_ref().clone());
    all.extend(items);
    replace(root, list, &Node::list(all))
}

/// Adds the routes and fallbacks of the enabled subscriptions.
fn add_subscriptions(root: Node, env: &Env) -> Result<Node, Fail> {
    let mut root = root;
    // The keys may be there without a value.
    if field(&root, "model_list").as_list().is_none() {
        root = with(&root, &root, "model_list", Node::list(Vec::new()));
    }
    if field(&root, "litellm_settings").as_map().is_none() {
        root = with(&root, &root, "litellm_settings", Node::map(Fields::new()));
    }
    let settings = field(&root, "litellm_settings");
    if field(&settings, "fallbacks").as_list().is_none() {
        root = with(&root, &settings, "fallbacks", Node::list(Vec::new()));
    }

    let models = field(&root, "model_list");
    let listed = models.as_list().map_or(&[][..], |list| list.as_slice());
    let mut names = route_names(listed)?;
    let mut routes = Vec::new();
    for route in subscriptions(env).flat_map(|subscription| &subscription.routes) {
        let name = route["model_name"].as_str().unwrap_or_default();
        if names.insert(name.to_owned()) {
            routes.push(Node::from(route));
        }
    }
    root = appended(&root, &models, routes);

    let fallbacks = field(&field(&root, "litellm_settings"), "fallbacks");
    let known = fallbacks.as_list().map_or(&[][..], |list| list.as_slice());
    let added = subscriptions(env)
        .flat_map(|subscription| &subscription.fallbacks)
        .map(Node::from)
        .filter(|fallback| !known.contains(fallback))
        .collect();
    Ok(appended(&root, &fallbacks, added))
}

/// Adds every requested route that the configuration lacks.
fn merge(root: Node, env: &Env, catalog: &Path) -> Result<(Node, Vec<Node>), Fail> {
    let root = add_subscriptions(root, env)?;
    let models = field(&root, "model_list");
    let mut routes = models
        .as_list()
        .map_or_else(Vec::new, |list| list.as_ref().clone());
    let mut names = route_names(&routes)?;
    for route in catalog_routes(catalog, env)? {
        let name = field(&route, "model_name");
        if names.insert(name.as_str().unwrap_or_default().to_owned()) {
            routes.push(route);
        }
    }
    for model in requested_models(env) {
        if !names.contains(&model) {
            routes.push(model_entry(&model, env)?);
        }
    }
    Ok((root, routes))
}

fn has_bedrock(env: &Env) -> bool {
    variable(env, "DECEPTICON_AUTH_PRIORITY")
        .split(',')
        .any(|method| strip(method).to_lowercase() == "bedrock_api")
        || BEDROCK_CREDENTIALS
            .iter()
            .any(|names| names.iter().all(|name| is_configured(env, name)))
}

/// Whether the proxy can serve the route with the credentials that are set.
fn is_usable(route: &Node, env: &Env) -> Result<bool, Fail> {
    let fields = route.as_map().ok_or_else(|| no_attribute(route, "get"))?;
    let name = match fields.get("model_name") {
        None => "",
        Some(name) => name
            .as_str()
            .ok_or_else(|| no_attribute(name, "startswith"))?,
    };
    if name.starts_with("auth/claude-") && !is_on(env, "DECEPTICON_AUTH_CLAUDE_CODE") {
        return Ok(false);
    }
    if name.starts_with("bedrock/") && !has_bedrock(env) {
        return Ok(false);
    }
    let Some(params) = fields.get("litellm_params") else {
        return Ok(true);
    };
    let params = params
        .as_map()
        .ok_or_else(|| no_attribute(params, "values"))?;
    let mut references = params
        .values()
        .filter_map(|value| value.as_str()?.strip_prefix(REFERENCE));
    Ok(references.all(|name| is_configured(env, name)))
}

fn invalid(message: impl Into<String>) -> Fail {
    python_error("ValueError", message)
}

/// The fallbacks of one entry, without the models that have no route.
fn usable_fallbacks(entry: &Node, names: &BTreeSet<String>) -> Result<Vec<Node>, Fail> {
    let entry = entry
        .as_map()
        .ok_or_else(|| invalid("LiteLLM fallbacks must contain model mappings"))?;
    let mut retained = Vec::new();
    for (source, targets) in entry.iter() {
        let targets = targets.as_list().ok_or_else(|| {
            invalid(format!(
                "LiteLLM fallbacks for {} must be a list",
                source.text()
            ))
        })?;
        if !names.iter().any(|name| source == &name.as_str().into()) {
            continue;
        }
        let mut available = Vec::new();
        for target in targets.iter() {
            if hashable(target)?.is_some_and(|target| names.contains(target)) {
                available.push(target.clone());
            }
        }
        if !available.is_empty() {
            let kept = Fields::from([(source.clone(), Node::list(available))]);
            retained.push(Node::map(kept));
        }
    }
    Ok(retained)
}

/// Removes the fallbacks to and from models without a route.
fn filter_fallbacks(root: Node, section: &str, names: &BTreeSet<String>) -> Result<Node, Fail> {
    let settings = field(&root, section);
    let Node::List(fallbacks) = field(&settings, "fallbacks") else {
        return Ok(root);
    };
    let mut retained = Vec::new();
    for entry in fallbacks.iter() {
        retained.extend(usable_fallbacks(entry, names)?);
    }
    Ok(with(&root, &settings, "fallbacks", Node::list(retained)))
}

/// The base configuration, which must be a map.
fn read_base(path: &Path) -> Result<Node, Fail> {
    let shown = path.display();
    let text = read_text(path).map_err(|error| match error.kind() {
        "FileNotFoundError" => {
            let reason = error_text(&error);
            let message = format!("LiteLLM base config not found at {shown}: {reason}");
            python_error("FileNotFoundError", message)
        }
        _ => error,
    })?;
    let base = load(&text).map_err(|error| {
        invalid(format!(
            "LiteLLM base config at {shown} is not valid YAML: {error}"
        ))
    })?;
    match base {
        Node::Scalar(Value::Null) => Ok(Node::map(Fields::new())),
        Node::Map(_) => Ok(base),
        other => Err(invalid(format!(
            "LiteLLM base config at {shown} must be a YAML mapping \
             (got {}); expected top-level keys like \
             'model_list:' / 'litellm_settings:'.",
            other.type_name().rsplit('.').next().unwrap_or_default()
        ))),
    }
}

/// The text of the runtime configuration.
pub(super) fn runtime_config(base: &Path, catalog: &Path, env: &Env) -> Result<String, Fail> {
    let (root, routes) = merge(read_base(base)?, env, catalog)?;
    let mut usable = Vec::new();
    for route in routes {
        if is_usable(&route, env)? {
            usable.push(route);
        }
    }
    let mut names = BTreeSet::new();
    for route in &usable {
        let name = field(route, "model_name");
        let name = name.as_str();
        let name = name.ok_or_else(|| python_error("KeyError", "'model_name'"))?;
        names.insert(name.to_owned());
    }
    let mut root = with(&root, &root, "model_list", Node::list(usable));
    for section in ["router_settings", "litellm_settings"] {
        root = filter_fallbacks(root, section, &names)?;
    }
    Ok(dump(&root, Style::Safe))
}

/// Creates a directory with mode 0700 and its parents with the usual mode.
pub(super) fn make_private_directory(path: &Path) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    match DirBuilder::new().mode(0o700).create(path) {
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists && path.is_dir() => Ok(()),
        done => done,
    }
}

/// Writes a file that only this user can read, and never through a link.
pub(super) fn write_private(target: &Path, text: &str) -> Result<(), Fail> {
    let failed = |path: &Path| {
        let path = path.to_owned();
        move |error: io::Error| os_fail(&error, &path)
    };
    if let Some(parent) = target.parent() {
        make_private_directory(parent).map_err(failed(parent))?;
        let private = Permissions::from_mode(0o700);
        fs::set_permissions(parent, private).map_err(failed(parent))?;
    }
    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .custom_flags(OFlags::NOFOLLOW.bits().cast_signed())
        .open(target)
        .map_err(failed(target))?;
    file.write_all(text.as_bytes()).map_err(failed(target))?;
    file.set_permissions(Permissions::from_mode(0o600))
        .map_err(failed(target))
}
