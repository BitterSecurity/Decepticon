//! The files that products read, built from the catalog and one overlay.

use std::collections::{BTreeMap, BTreeSet, HashSet};

use indexmap::IndexMap;
use serde_json::{Value, json};

use super::Failure;
use super::patch::merge;
use super::schema::{Catalog, Output, Overlay, Picker, PublicModel, RouteSelection, provider};
use crate::python_json::pretty_ascii;
use crate::python_value::python_repr_str as str_repr;
use crate::python_yaml::{Fields, Node, Style, dump};

/// The generated files in the order in which they are written.
pub(super) type Files = IndexMap<String, String>;

const ENVIRONMENT: &str = "os.environ/";

fn missing_key(name: &str) -> Failure {
    Failure::new("KeyError", str_repr(name))
}

fn selected<'a>(
    catalog: &'a Catalog,
    selection: &'a RouteSelection,
) -> Result<&'a PublicModel, Failure> {
    let id = selection
        .id
        .as_deref()
        .ok_or_else(|| Failure::new("AssertionError", "a selection needs an id"))?;
    catalog.model(id).ok_or_else(|| missing_key(id))
}

fn route(model: &PublicModel, output: &Output) -> Result<Fields, Failure> {
    let policy = output
        .providers
        .get(model.provider())
        .ok_or_else(|| missing_key(model.provider()))?;
    let params = merge(&model.params, policy);
    let mut route = Fields::from([
        ("model_name".into(), Node::text(&model.id)),
        ("litellm_params".into(), Node::map(params)),
    ]);
    if !matches!(&model.info, Node::Map(info) if info.is_empty()) {
        route.insert("model_info".into(), model.info.clone());
    }
    Ok(route)
}

fn routes(catalog: &Catalog, output: &Output) -> Result<Vec<Node>, Failure> {
    let mut rows = Vec::new();
    let mut listed: HashSet<&str> = output.exclude.iter().map(String::as_str).collect();
    for selection in &output.routes {
        if let Some(private) = &selection.private {
            rows.push(private.clone());
            continue;
        }
        let model = selected(catalog, selection)?;
        let route = route(model, output)?;
        rows.push(Node::map(merge(&route, &selection.patch)));
        listed.insert(&model.id);
    }
    for model in &catalog.models {
        if !listed.contains(model.id.as_str()) && output.providers.contains_key(model.provider()) {
            rows.push(Node::map(route(model, output)?));
        }
    }
    Ok(rows)
}

fn member<'a>(row: &'a Node, name: &str) -> Result<&'a Node, Failure> {
    match row {
        Node::Map(fields) => fields.get(name).ok_or_else(|| missing_key(name)),
        _ => Err(missing_key(name)),
    }
}

fn model_name(row: &Node) -> Result<&str, Failure> {
    member(row, "model_name")?
        .as_str()
        .ok_or_else(|| Failure::new("TypeError", "model_name must be a string"))
}

fn picker_rows(
    catalog: &Catalog,
    overlay: &Overlay,
    picker: &Picker,
) -> Result<Vec<Value>, Failure> {
    let mut rows = Vec::new();
    let mut listed: HashSet<&str> = picker.exclude.iter().map(String::as_str).collect();
    let mut providers = HashSet::new();
    for selection in &picker.models {
        let model = selected(catalog, selection)?;
        let ui = model
            .ui
            .as_ref()
            .ok_or_else(|| Failure::new("AssertionError", "a picker model needs a label"))?;
        rows.push(Node::map(merge(&ui.fields(), &selection.patch)).to_json());
        listed.insert(&model.id);
        providers.insert(ui.provider.as_str());
    }
    let mut routed = HashSet::new();
    for output in overlay.outputs.values() {
        for row in routes(catalog, output)? {
            routed.insert(model_name(&row)?.to_owned());
        }
    }
    for model in &catalog.models {
        let Some(ui) = &model.ui else {
            continue;
        };
        if providers.contains(ui.provider.as_str())
            && routed.contains(&model.id)
            && !listed.contains(model.id.as_str())
        {
            let mut row = ui.fields();
            row.insert("note".into(), Node::text(&ui.label));
            row.insert("creditEligible".into(), Node::Scalar(Value::Bool(false)));
            rows.push(Node::map(row).to_json());
        }
    }
    Ok(rows)
}

fn cli_groups(
    catalog: &Catalog,
    overlay: &Overlay,
    groups: &IndexMap<String, Vec<String>>,
) -> Value {
    let embeddings: HashSet<&str> = catalog
        .models
        .iter()
        .filter(|model| model.is_embedding())
        .map(|model| model.id.as_str())
        .collect();
    let mut groups: IndexMap<String, Vec<&str>> = groups
        .iter()
        .map(|(label, names)| {
            let names = names.iter().map(String::as_str);
            let names = names.filter(|name| !embeddings.contains(name)).collect();
            (label.clone(), names)
        })
        .collect();
    let present: HashSet<&str> = groups.values().flatten().copied().collect();
    let admitted = |name: &str| {
        let mut outputs = overlay.outputs.values();
        outputs.any(|output| output.providers.contains_key(provider(name)))
    };
    for model in &catalog.models {
        let id = model.id.as_str();
        if !present.contains(id) && !embeddings.contains(id) && !id.contains('*') && admitted(id) {
            let label = format!("Shared catalog / {}", provider(id));
            groups.entry(label).or_default().push(id);
        }
    }
    json!(groups)
}

/// The environment variables that each route reads, by route name.
fn requirements(catalog: &Catalog, overlay: &Overlay) -> Result<Value, Failure> {
    let mut requirements = BTreeMap::new();
    for output in overlay.outputs.values() {
        for row in routes(catalog, output)? {
            let Node::Map(params) = member(&row, "litellm_params")? else {
                return Err(Failure::new(
                    "AttributeError",
                    "litellm_params has no attribute 'values'",
                ));
            };
            let names: BTreeSet<String> = params
                .values()
                .filter_map(|value| value.as_str()?.strip_prefix(ENVIRONMENT))
                .map(str::to_owned)
                .collect();
            requirements.insert(model_name(&row)?.to_owned(), names);
        }
    }
    Ok(json!(requirements))
}

fn render_output(catalog: &Catalog, output: &Output) -> Result<String, Failure> {
    let rows = Node::list(routes(catalog, output)?);
    if output.format == "optional" {
        let document = json!({
            "source": "model-catalog/catalog.json + overlay.json (generated)",
            "routes": rows.to_json(),
        });
        return Ok(pretty_ascii(&document) + "\n");
    }
    let mut document = Fields::from([("model_list".into(), rows)]);
    let settings = output.settings.iter();
    document.extend(settings.map(|(name, value)| (name.clone(), value.clone())));
    Ok(format!(
        "# Generated by model-catalog/generate.py; edit catalog/overlay sources.\n{}",
        dump(&Node::map(document), Style::Indented)
    ))
}

pub(super) fn files(catalog: &Catalog, overlay: &Overlay) -> Result<Files, Failure> {
    let mut files = Files::new();
    for (path, output) in &overlay.outputs {
        files.insert(path.clone(), render_output(catalog, output)?);
    }
    if let Some(picker) = &overlay.ui {
        let rows = Value::Array(picker_rows(catalog, overlay, picker)?);
        let text = format!(
            "// Generated; edit model-catalog/catalog.json and overlay.json.\nimport type {{ SelectableModel }} from \"./models\";\nexport const PUBLIC_MODELS = {} as const satisfies readonly SelectableModel[];\n",
            pretty_ascii(&rows)
        );
        files.insert(picker.path.clone(), text);
    }
    let Some(cli) = &overlay.cli else {
        return Ok(files);
    };
    let groups = pretty_ascii(&cli_groups(catalog, overlay, &cli.groups));
    let text = format!(
        "// Generated by model-catalog/generate.py.\nexport const CURRENT_PROD_MODELS: Record<string, string[]> = {groups};\n"
    );
    files.insert(cli.path.clone(), text);
    if overlay.product == "oss" {
        let requirements = pretty_ascii(&requirements(catalog, overlay)?);
        let text = format!(
            "// Generated by model-catalog/generate.py; contains env names, never secrets.\nexport const CONFIGURED_MODEL_ROUTES: Record<string, readonly string[]> = {requirements};\n"
        );
        files.insert(
            "clients/cli/src/commands/configuredModelRoutes.ts".into(),
            text,
        );
    }
    Ok(files)
}
