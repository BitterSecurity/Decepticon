//! GraphQL introspection: IDOR candidates and generated baseline queries.

use indexmap::IndexMap;
use quantum_agent_harness::prelude::Fail;

use crate::python_object::{Dict, Py, or_default, type_error};
use crate::python_tool::python_error;

const PLACEHOLDER_DEPTH: usize = 4;
const BUILTIN_SCALARS: [&str; 5] = ["String", "Int", "Float", "Boolean", "ID"];

fn empty() -> Py {
    Py::Dict(Dict::new())
}

/// Python `value.get(key) or {}`.
fn section(value: &Py, key: &str) -> Result<Py, Fail> {
    Ok(or_default(value.get(key)?, empty()))
}

/// Python `for item in value.get(key) or []`.
fn entries(value: &Py, key: &str) -> Result<Vec<Py>, Fail> {
    or_default(value.get(key)?, Py::List(vec![])).items()
}

fn is_kind(value: &Py, kind: &str) -> Result<bool, Fail> {
    Ok(value.get("kind")?.is_some_and(|found| found.is(kind)))
}

struct TypeRef {
    name: Py,
    is_list: bool,
    non_null: bool,
}

impl TypeRef {
    /// Unwraps the NON_NULL and LIST wrappers of `holder["type"]`.
    fn of(holder: &Py) -> Result<Self, Fail> {
        let mut node = match holder.get("type")? {
            None | Some(Py::None) => {
                return Ok(Self {
                    name: "Unknown".into(),
                    is_list: false,
                    non_null: false,
                });
            }
            Some(node) => node.clone(),
        };
        let non_null = is_kind(&node, "NON_NULL")?;
        if non_null {
            node = section(&node, "ofType")?;
        }
        let is_list = is_kind(&node, "LIST")?;
        if is_list {
            node = section(&node, "ofType")?;
            if is_kind(&node, "NON_NULL")? {
                node = section(&node, "ofType")?;
            }
        }
        Ok(Self {
            name: or_default(node.get("name")?, "Unknown".into()),
            is_list,
            non_null,
        })
    }
}

pub(crate) struct Field {
    pub(crate) name: Py,
    args: Vec<(Py, TypeRef)>,
    return_type: Py,
}

impl Field {
    fn parse(field: &Py) -> Result<Self, Fail> {
        let return_type = TypeRef::of(field)?.name;
        let mut args: IndexMap<String, (Py, TypeRef)> = IndexMap::new();
        for arg in entries(field, "args")? {
            let kind = TypeRef::of(&arg)?;
            let name = arg.item("name")?;
            let key = name.hash_key()?;
            match args.get_mut(&key) {
                Some(seen) => seen.1 = kind,
                None => {
                    args.insert(key, (name.clone(), kind));
                }
            }
        }
        Ok(Self {
            name: field.item("name")?.clone(),
            args: args.into_values().collect(),
            return_type,
        })
    }

    fn arg_names(&self) -> Vec<Py> {
        self.args.iter().map(|(name, _)| name.clone()).collect()
    }

    fn takes_an_id(&self) -> Result<bool, Fail> {
        for (name, _) in &self.args {
            let name = name.as_str().ok_or_else(|| {
                type_error(&format!(
                    "expected string or bytes-like object, got '{}'",
                    name.type_name()
                ))
            })?;
            if is_id_name(name) {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

/// `^(?:id|.*_id|.*Id|.*ID)$`, where `$` also matches before a last line break.
fn is_id_name(name: &str) -> bool {
    let name = name.strip_suffix('\n').unwrap_or(name);
    name == "id"
        || (!name.contains('\n') && ["_id", "Id", "ID"].iter().any(|end| name.ends_with(end)))
}

pub(crate) struct Candidate {
    pub(crate) kind: &'static str,
    pub(crate) field: Py,
    pub(crate) args: Vec<Py>,
    pub(crate) sample_query: String,
}

pub(crate) struct Schema {
    pub(crate) query_type: Py,
    pub(crate) mutation_type: Py,
    types: IndexMap<String, Py>,
}

impl Schema {
    /// Reads the body a server returns for the introspection query.
    pub(crate) fn from_introspection(data: &Py) -> Result<Self, Fail> {
        let wrapped = data.contains("data")?;
        let root = if wrapped { data.item("data")? } else { data };
        if !root.contains("__schema")? && !wrapped && !root.contains("schema")? {
            return Ok(Self {
                query_type: Py::None,
                mutation_type: Py::None,
                types: IndexMap::new(),
            });
        }
        let old_name = or_default(root.get("schema")?, empty());
        let schema = or_default(root.get("__schema")?, old_name);
        let root_type = |key: &str| {
            let holder = section(&schema, key)?;
            Ok::<_, Fail>(holder.get("name")?.cloned().unwrap_or(Py::None))
        };
        let query_type = root_type("queryType")?;
        let mutation_type = root_type("mutationType")?;
        root_type("subscriptionType")?;
        let mut types = IndexMap::new();
        for found in entries(&schema, "types")? {
            let name = or_default(found.get("name")?, Py::None);
            if name != Py::None {
                types.insert(name.hash_key()?, found);
            }
        }
        Ok(Self {
            query_type,
            mutation_type,
            types,
        })
    }

    fn type_named(&self, name: &Py) -> Result<Py, Fail> {
        Ok(self
            .types
            .get(&name.hash_key()?)
            .cloned()
            .unwrap_or_else(empty))
    }

    fn fields_of(&self, type_name: &Py) -> Result<Vec<Field>, Fail> {
        if !type_name.truthy() {
            return Ok(Vec::new());
        }
        entries(&self.type_named(type_name)?, "fields")?
            .iter()
            .map(Field::parse)
            .collect()
    }

    pub(crate) fn query_fields(&self) -> Result<Vec<Field>, Fail> {
        self.fields_of(&self.query_type)
    }

    pub(crate) fn mutation_fields(&self) -> Result<Vec<Field>, Fail> {
        self.fields_of(&self.mutation_type)
    }

    /// The fields that take an `id` or `*Id` argument, each with a sample query.
    pub(crate) fn idor_candidates(&self) -> Result<Vec<Candidate>, Fail> {
        let query = self.query_fields()?;
        let mutation = self.mutation_fields()?;
        let mut found = Vec::new();
        for (label, fields) in [("Query", &query), ("Mutation", &mutation)] {
            for field in fields {
                if field.takes_an_id()? {
                    found.push((label, fields, field));
                }
            }
        }
        found
            .into_iter()
            .map(|(label, fields, field)| {
                Ok(Candidate {
                    kind: label,
                    field: field.name.clone(),
                    args: field.arg_names(),
                    sample_query: self.generate_query(
                        &label.to_lowercase(),
                        fields,
                        &field.name,
                    )?,
                })
            })
            .collect()
    }

    /// A minimal valid document that asks for the field called `name`.
    fn generate_query(&self, kind: &str, fields: &[Field], name: &Py) -> Result<String, Fail> {
        // Python looks the field up in a dict, so the last duplicate wins.
        let mut by_name = IndexMap::new();
        for field in fields {
            by_name.insert(field.name.hash_key()?, field);
        }
        let shown = name.text();
        let field = by_name.get(&name.hash_key()?).ok_or_else(|| {
            python_error("KeyError", format!("no {kind} field named {}", name.repr()))
        })?;
        let mut args = Vec::new();
        for (arg, kind) in &field.args {
            let value = self.placeholder(kind, PLACEHOLDER_DEPTH)?;
            args.push(format!("{}: {value}", arg.text()));
        }
        let mut document = format!("{kind} {{ {shown}");
        if !args.is_empty() {
            document.push_str(&format!("({})", args.join(", ")));
        }
        let selection = self.default_selection(&field.return_type)?;
        if !selection.is_empty() {
            document.push_str(&format!(" {selection}"));
        }
        document.push_str(" }");
        Ok(document)
    }

    fn placeholder(&self, kind: &TypeRef, depth: usize) -> Result<String, Fail> {
        if kind.is_list {
            let item = TypeRef {
                name: kind.name.clone(),
                is_list: false,
                non_null: false,
            };
            // Python lets the depth go below zero; every use only asks for "<= 0".
            let value = self.placeholder(&item, depth.saturating_sub(1))?;
            return Ok(format!("[{value}]"));
        }
        let scalar = match kind.name.str_method("lower")?.to_lowercase().as_str() {
            "int" | "float" => Some("1"),
            "boolean" => Some("true"),
            "id" => Some("\"1\""),
            "string" => Some("\"test\""),
            _ => None,
        };
        if let Some(scalar) = scalar {
            return Ok(scalar.into());
        }
        let found = self.type_named(&kind.name)?;
        if is_kind(&found, "ENUM")? {
            return first_enum_value(&found);
        }
        if is_kind(&found, "INPUT_OBJECT")? {
            return self.input_object(&found, kind.non_null, depth);
        }
        let known = is_kind(&found, "SCALAR")? || kind.non_null;
        Ok(if known { "\"test\"" } else { "null" }.into())
    }

    fn input_object(&self, found: &Py, non_null: bool, depth: usize) -> Result<String, Fail> {
        let mut required = Vec::new();
        if depth > 0 {
            for field in entries(found, "inputFields")? {
                let kind = TypeRef::of(&field)?;
                if kind.non_null {
                    let value = self.placeholder(&kind, depth - 1)?;
                    required.push(format!("{}: {value}", field.item("name")?.text()));
                }
            }
        }
        Ok(match (required.is_empty(), non_null) {
            (false, _) => format!("{{ {} }}", required.join(", ")),
            (true, true) => "{}".into(),
            (true, false) => "null".into(),
        })
    }

    /// Up to three scalar fields of the first eight that the type has.
    fn default_selection(&self, type_name: &Py) -> Result<String, Fail> {
        let found = self.type_named(type_name)?;
        if !is_kind(&found, "OBJECT")? && !is_kind(&found, "INTERFACE")? {
            return Ok(String::new());
        }
        let fields = or_default(found.get("fields")?, Py::List(vec![])).head(8)?;
        let mut picks = Vec::new();
        for field in fields.items()? {
            let kind = TypeRef::of(&field)?;
            if kind.is_list {
                continue;
            }
            let found = self.type_named(&kind.name)?;
            let builtin = BUILTIN_SCALARS.iter().any(|scalar| kind.name.is(scalar));
            if builtin || is_kind(&found, "SCALAR")? || is_kind(&found, "ENUM")? {
                picks.push(field.item("name")?.clone());
            }
            if picks.len() >= 3 {
                break;
            }
        }
        if picks.is_empty() {
            return Ok(String::new());
        }
        let names = picks.iter().enumerate().map(|(index, pick)| {
            pick.as_str().ok_or_else(|| {
                type_error(&format!(
                    "sequence item {index}: expected str instance, {} found",
                    pick.type_name()
                ))
            })
        });
        Ok(format!(
            "{{ {} }}",
            names.collect::<Result<Vec<_>, _>>()?.join(" ")
        ))
    }
}

fn first_enum_value(found: &Py) -> Result<String, Fail> {
    let values = or_default(found.get("enumValues")?, Py::None);
    if values == Py::None {
        return Ok("null".into());
    }
    let first = values.first()?.item("name")?.clone();
    Ok(or_default(Some(&first), "null".into()).text())
}
