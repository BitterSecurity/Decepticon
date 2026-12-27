//! The reviewed documents: the public catalog, the product overlay and the pin
//! of a downstream copy.
//!
//! Every document is read completely, so one run reports all its mistakes under
//! the paths and messages that Pydantic gives them.

use std::collections::HashSet;
use std::sync::LazyLock;

use indexmap::IndexMap;
use regex::Regex;
use serde_json::{Map, Value};

use super::node::{Fields, Node, fields};
use super::reader::{Invalid, Issues, Reader, members, validate};

const PRIVATE: [&str; 4] = ["auth/", "subscription/", "admin/", "runyour/"];
const EFFORTS: [&str; 6] = ["none", "low", "medium", "high", "xhigh", "max"];
const PARAMS: [&str; 6] = [
    "model",
    "api_base",
    "max_tokens",
    "extra_headers",
    "additional_drop_params",
    "allowed_openai_params",
];
const CAPABILITIES: [&str; 52] = [
    "cache_creation_input_token_cost",
    "cache_creation_input_token_cost_above_100k_tokens",
    "cache_creation_input_token_cost_above_272k_tokens",
    "cache_read_input_token_cost",
    "cache_read_input_token_cost_above_100k_tokens",
    "cache_read_input_token_cost_above_200k_tokens",
    "cache_read_input_token_cost_above_200k_tokens_priority",
    "cache_read_input_token_cost_above_272k_tokens",
    "cache_read_input_token_cost_batches",
    "cache_read_input_token_cost_flex",
    "cache_read_input_token_cost_priority",
    "input_cost_per_token",
    "input_cost_per_token_above_100k_tokens",
    "input_cost_per_token_above_200k_tokens",
    "input_cost_per_token_above_200k_tokens_priority",
    "input_cost_per_token_above_256k_tokens",
    "input_cost_per_token_above_272k_tokens",
    "input_cost_per_token_batches",
    "input_cost_per_token_cache_hit",
    "input_cost_per_token_flex",
    "input_cost_per_token_priority",
    "max_input_tokens",
    "max_output_tokens",
    "mode",
    "output_cost_per_token",
    "output_cost_per_token_above_100k_tokens",
    "output_cost_per_token_above_200k_tokens",
    "output_cost_per_token_above_200k_tokens_priority",
    "output_cost_per_token_above_256k_tokens",
    "output_cost_per_token_above_272k_tokens",
    "output_cost_per_token_batches",
    "output_cost_per_token_flex",
    "output_cost_per_token_priority",
    "pricing_checked_at",
    "pricing_next_cache_read_input_token_cost",
    "pricing_next_effective_at",
    "pricing_next_input_cost_per_token",
    "pricing_next_output_cost_per_token",
    "pricing_note",
    "pricing_promotion",
    "pricing_reference_model",
    "pricing_regular_cache_read_input_token_cost",
    "pricing_regular_input_cost_per_token",
    "pricing_regular_output_cost_per_token",
    "pricing_source",
    "pricing_status",
    "pricing_valid_until",
    "pricing_zero_reason",
    "supports_function_calling",
    "supports_prompt_caching",
    "supports_reasoning",
    "supports_xhigh_reasoning_effort",
];

static IDENTITY: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z0-9_.-]+/[^\s\x1c-\x1f]+$").expect("fixed pattern"));

pub(super) struct Presentation {
    pub(super) id: String,
    pub(super) label: String,
    pub(super) provider: String,
    pub(super) reasoning_efforts: Option<Vec<&'static str>>,
}

impl Presentation {
    fn read(reader: &Reader<'_>, issues: &mut Issues) -> Option<Self> {
        let (id, label, provider, reasoning_efforts) = members!(
            reader,
            issues,
            ["id", "label", "provider", "reasoningEfforts"],
            (
                reader.required(issues, "id").and_then(|at| at.text(issues)),
                reader
                    .required(issues, "label")
                    .and_then(|at| at.text(issues)),
                reader
                    .required(issues, "provider")
                    .and_then(|at| at.text(issues)),
                reader.value.get("reasoningEfforts").and_then(|value| {
                    let items = reader.at("reasoningEfforts", value).list(issues)?;
                    let efforts = items.iter().map(|item| item.one_of(issues, &EFFORTS));
                    efforts.collect::<Vec<_>>().into_iter().collect()
                }),
            )
        );
        Some(Self {
            id: id?,
            label: label?,
            provider: provider?,
            reasoning_efforts,
        })
    }

    /// The fields that the catalog sets.
    pub(super) fn fields(&self) -> Fields {
        let mut fields = Fields::from([
            ("id".to_owned(), Node::text(&self.id)),
            ("label".to_owned(), Node::text(&self.label)),
            ("provider".to_owned(), Node::text(&self.provider)),
        ]);
        if let Some(efforts) = &self.reasoning_efforts {
            let efforts = efforts.iter().map(|effort| Node::text(*effort)).collect();
            fields.insert("reasoningEfforts".into(), Node::list(efforts));
        }
        fields
    }
}

pub(super) struct PublicModel {
    pub(super) id: String,
    pub(super) params: Fields,
    pub(super) info: Node,
    pub(super) ui: Option<Presentation>,
}

impl PublicModel {
    fn read(reader: &Reader<'_>, issues: &mut Issues) -> Option<Self> {
        let (id, params, info, ui) = members!(
            reader,
            issues,
            ["id", "params", "info", "ui"],
            (
                reader.required(issues, "id").and_then(|at| at.text(issues)),
                reader
                    .required(issues, "params")
                    .and_then(|at| at.map(issues)),
                reader
                    .required(issues, "info")
                    .and_then(|at| at.map(issues)),
                reader
                    .nullable("ui")
                    .and_then(|at| Presentation::read(&at, issues)),
            )
        );
        let (id, params, info) = (id?, params?, info?);
        let ui_id = ui.as_ref().map(|ui| ui.id.as_str());
        reader.require(issues, check_identity(&id, params, ui_id))?;
        reader.require(issues, check_capabilities(info))?;
        reader.require(issues, check_params(params))?;
        Some(Self {
            id,
            params: fields(params),
            info: Node::map(fields(info)),
            ui,
        })
    }

    pub(super) fn provider(&self) -> &str {
        provider(&self.id)
    }

    pub(super) fn is_embedding(&self) -> bool {
        match &self.info {
            Node::Map(info) => info.get("mode").and_then(Node::as_str) == Some("embedding"),
            _ => false,
        }
    }
}

/// The part of a model identity before its first slash.
pub(super) fn provider(id: &str) -> &str {
    id.split('/').next().unwrap_or_default()
}

fn ensure(condition: bool, detail: &'static str) -> Result<(), &'static str> {
    if condition { Ok(()) } else { Err(detail) }
}

fn is_private(name: &str) -> bool {
    PRIVATE.iter().any(|prefix| name.starts_with(prefix))
}

fn check_identity(
    id: &str,
    params: &Map<String, Value>,
    ui_id: Option<&str>,
) -> Result<(), &'static str> {
    ensure(!is_private(id), "Private route in public catalog")?;
    ensure(
        params.keys().all(|name| PARAMS.contains(&name.as_str())),
        "Unknown routing parameter",
    )?;
    let upstream = params.get("model").and_then(Value::as_str);
    let upstream = upstream.ok_or("Missing upstream model")?;
    ensure(!is_private(upstream), "Private upstream")?;
    ensure(ui_id.is_none_or(|name| name == id), "UI identity mismatch")?;
    ensure(IDENTITY.is_match(id), "Invalid model identity")
}

fn check_capabilities(info: &Map<String, Value>) -> Result<(), &'static str> {
    ensure(
        info.keys()
            .all(|name| CAPABILITIES.contains(&name.as_str())),
        "Unknown capability",
    )?;
    ensure(
        info.values()
            .all(|value| value.is_string() || value.is_number() || value.is_boolean()),
        "Invalid capability value",
    )
}

/// Python `str.isspace` for one character.
fn is_space(ch: char) -> bool {
    ch.is_whitespace() || matches!(ch, '\u{1c}'..='\u{1f}')
}

fn check_params(params: &Map<String, Value>) -> Result<(), &'static str> {
    let public = match params.get("api_base") {
        None | Some(Value::Null) => true,
        Some(Value::String(base)) => {
            (base.starts_with("https://") || base.starts_with("os.environ/"))
                && !base.chars().any(is_space)
        }
        Some(_) => false,
    };
    ensure(public, "Invalid public API base")?;
    let safe = params.get("extra_headers").is_none_or(|headers| {
        headers
            .as_object()
            .is_some_and(|headers| headers.keys().all(|name| name == "User-Agent"))
    });
    ensure(safe, "Credential headers belong in overlays")?;
    for name in ["additional_drop_params", "allowed_openai_params"] {
        let texts = params.get(name).is_none_or(|values| {
            values
                .as_array()
                .is_some_and(|values| values.iter().all(Value::is_string))
        });
        ensure(texts, "Invalid parameter list")?;
    }
    Ok(())
}

pub(super) struct Catalog {
    pub(super) models: Vec<PublicModel>,
}

impl Catalog {
    /// Accepts the values that Pydantic counts as equal to `1` for the version.
    pub(super) fn new(value: &Value) -> Result<Self, Invalid> {
        validate("Catalog", value, Self::read)
    }

    fn read(reader: &Reader<'_>, issues: &mut Issues) -> Option<Self> {
        let models = members!(reader, issues, ["schema_version", "models"], {
            if let Some(version) = reader.required(issues, "schema_version")
                && version.value.as_f64() != Some(1.0)
                && *version.value != Value::Bool(true)
            {
                version.issue(issues, "literal_error", "Input should be 1");
            }
            reader
                .required(issues, "models")
                .and_then(|at| at.list(issues))
                .map(|items| {
                    let models = items.iter().map(|at| PublicModel::read(at, issues));
                    models.collect::<Vec<_>>()
                })
        });
        let models: Vec<_> = models?.into_iter().collect::<Option<_>>()?;
        let names: HashSet<_> = models.iter().map(|model| &model.id).collect();
        reader.require(
            issues,
            ensure(names.len() == models.len(), "Duplicate model"),
        )?;
        Some(Self { models })
    }

    pub(super) fn model(&self, id: &str) -> Option<&PublicModel> {
        self.models.iter().find(|model| model.id == id)
    }
}

pub(super) struct RouteSelection {
    pub(super) id: Option<String>,
    pub(super) patch: Fields,
    pub(super) private: Option<Node>,
}

impl RouteSelection {
    fn read(reader: &Reader<'_>, issues: &mut Issues) -> Option<Self> {
        let (id, patch, private) = members!(
            reader,
            issues,
            ["id", "patch", "private"],
            (
                reader.nullable("id").and_then(|at| at.text(issues)),
                reader
                    .value
                    .get("patch")
                    .and_then(|value| reader.at("patch", value).map(issues)),
                reader.nullable("private").and_then(|at| at.map(issues)),
            )
        );
        Some(Self {
            id,
            patch: patch.map(fields).unwrap_or_default(),
            private: private.map(|private| Node::map(fields(private))),
        })
    }

    fn read_all(reader: &Reader<'_>, issues: &mut Issues) -> Option<Vec<Self>> {
        let items = reader.list(issues)?;
        let selections = items.iter().map(|item| Self::read(item, issues));
        selections.collect::<Vec<_>>().into_iter().collect()
    }
}

pub(super) struct Output {
    pub(super) providers: IndexMap<String, Fields>,
    pub(super) exclude: Vec<String>,
    pub(super) routes: Vec<RouteSelection>,
    pub(super) settings: Fields,
    pub(super) format: &'static str,
}

impl Output {
    fn read(reader: &Reader<'_>, issues: &mut Issues) -> Option<Self> {
        let (providers, exclude, routes, settings, format) = members!(
            reader,
            issues,
            ["providers", "exclude", "routes", "settings", "format"],
            (
                reader
                    .required(issues, "providers")
                    .and_then(|at| Self::read_providers(&at, issues)),
                reader
                    .required(issues, "exclude")
                    .and_then(|at| at.texts(issues)),
                reader
                    .required(issues, "routes")
                    .and_then(|at| RouteSelection::read_all(&at, issues)),
                reader
                    .required(issues, "settings")
                    .and_then(|at| at.map(issues)),
                reader
                    .required(issues, "format")
                    .and_then(|at| at.one_of(issues, &["yaml", "optional"])),
            )
        );
        Some(Self {
            providers: providers?,
            exclude: exclude?,
            routes: routes?,
            settings: fields(settings?),
            format: format?,
        })
    }

    fn read_providers(
        reader: &Reader<'_>,
        issues: &mut Issues,
    ) -> Option<IndexMap<String, Fields>> {
        let map = reader.map(issues)?;
        let providers = map.iter().map(|(name, value)| {
            let provider = reader.at(name, value).map(issues)?;
            Some((name.clone(), fields(provider)))
        });
        providers.collect::<Vec<_>>().into_iter().collect()
    }
}

pub(super) struct Picker {
    pub(super) path: String,
    pub(super) models: Vec<RouteSelection>,
    pub(super) exclude: Vec<String>,
}

impl Picker {
    fn read(reader: &Reader<'_>, issues: &mut Issues) -> Option<Self> {
        let (path, models, exclude) = members!(
            reader,
            issues,
            ["path", "models", "exclude"],
            (
                reader
                    .required(issues, "path")
                    .and_then(|at| at.text(issues)),
                reader
                    .required(issues, "models")
                    .and_then(|at| RouteSelection::read_all(&at, issues)),
                reader
                    .required(issues, "exclude")
                    .and_then(|at| at.texts(issues)),
            )
        );
        Some(Self {
            path: path?,
            models: models?,
            exclude: exclude?,
        })
    }
}

pub(super) struct Cli {
    pub(super) path: String,
    pub(super) groups: IndexMap<String, Vec<String>>,
}

impl Cli {
    fn read(reader: &Reader<'_>, issues: &mut Issues) -> Option<Self> {
        let (path, groups) = members!(
            reader,
            issues,
            ["path", "groups"],
            (
                reader
                    .required(issues, "path")
                    .and_then(|at| at.text(issues)),
                reader.required(issues, "groups").and_then(|at| {
                    let groups = at.map(issues)?.iter().map(|(label, names)| {
                        Some((label.clone(), at.at(label, names).texts(issues)?))
                    });
                    groups.collect::<Vec<_>>().into_iter().collect()
                }),
            )
        );
        Some(Self {
            path: path?,
            groups: groups?,
        })
    }
}

pub(super) struct Overlay {
    pub(super) product: &'static str,
    pub(super) outputs: IndexMap<String, Output>,
    pub(super) ui: Option<Picker>,
    pub(super) cli: Option<Cli>,
}

impl Overlay {
    pub(super) fn new(value: &Value) -> Result<Self, Invalid> {
        validate("Overlay", value, Self::read)
    }

    fn read(reader: &Reader<'_>, issues: &mut Issues) -> Option<Self> {
        let (product, outputs, ui, cli) = members!(
            reader,
            issues,
            ["product", "outputs", "ui", "cli"],
            (
                reader
                    .required(issues, "product")
                    .and_then(|at| at.one_of(issues, &["oss", "saas"])),
                reader.required(issues, "outputs").and_then(|at| {
                    let outputs = at.map(issues)?.iter().map(|(path, output)| {
                        Some((path.clone(), Output::read(&at.at(path, output), issues)?))
                    });
                    outputs.collect::<Vec<_>>().into_iter().collect()
                }),
                reader
                    .nullable("ui")
                    .and_then(|at| Picker::read(&at, issues)),
                reader.nullable("cli").and_then(|at| Cli::read(&at, issues)),
            )
        );
        Some(Self {
            product: product?,
            outputs: outputs?,
            ui,
            cli,
        })
    }
}

/// The SHA-256 that `upstream.lock.json` records for the catalog.
pub(super) fn pinned_sha256(value: &Value) -> Result<String, Invalid> {
    validate("UpstreamLock", value, |reader, issues| {
        members!(
            reader,
            issues,
            ["repository", "commit", "sha256", "path"],
            {
                let repository = ["https://github.com/BitterSecurity/Decepticon.git"];
                reader
                    .required(issues, "repository")
                    .and_then(|at| at.one_of(issues, &repository));
                reader
                    .required(issues, "commit")
                    .and_then(|at| at.hex(issues, 40));
                let sha256 = reader
                    .required(issues, "sha256")
                    .and_then(|at| at.hex(issues, 64));
                reader
                    .required(issues, "path")
                    .and_then(|at| at.one_of(issues, &["model-catalog/catalog.json"]));
                sha256
            }
        )
    })
}
