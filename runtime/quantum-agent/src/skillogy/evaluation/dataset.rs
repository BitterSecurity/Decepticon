//! The labelled dataset and its rules.

use std::path::Path;

use quantum_agent_harness::prelude::Fail;

use super::distinct;
use crate::python_file::path_text;
use crate::python_object::{Dict, Py, codec, error_text};
use crate::python_tool::{python_error, strip};

const CASE_FIELDS: [&str; 6] = [
    "id",
    "query",
    "allowed_path_prefixes",
    "expected_paths",
    "forbidden_paths",
    "abstain",
];

/// One query and what the service should answer.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct EvaluationCase {
    pub id: String,
    pub query: String,
    pub allowed_path_prefixes: Vec<String>,
    pub expected_paths: Vec<String>,
    pub forbidden_paths: Vec<String>,
    /// The service should find nothing.
    pub abstain: bool,
}

/// A dataset of version 1.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EvaluationSuite {
    pub cases: Vec<EvaluationCase>,
}

/// The validation errors so far, as `<place>\n  <message>`.
#[derive(Default)]
struct Errors(Vec<String>);

impl Errors {
    fn add<T>(&mut self, place: &str, message: &str) -> Option<T> {
        self.0.push(format!("{place}\n  {message}"));
        None
    }

    fn unknown_fields(&mut self, map: &Dict, place: &str, known: &[&str]) {
        for key in map.keys().filter(|key| !known.contains(&key.as_str())) {
            self.add::<()>(&join(place, key), "Extra inputs are not permitted");
        }
    }

    fn required<'a>(&mut self, map: &'a Dict, place: &str, name: &str) -> Option<&'a Py> {
        match map.get(name) {
            Some(value) => Some(value),
            None => self.add(&join(place, name), "Field required"),
        }
    }

    fn string(&mut self, value: &Py, place: &str) -> Option<String> {
        match value {
            Py::Str(text) => Some(text.clone()),
            _ => self.add(place, "Input should be a valid string"),
        }
    }

    fn list<'a>(&mut self, value: &'a Py, place: &str) -> Option<&'a [Py]> {
        match value {
            Py::List(items) => Some(items),
            _ => self.add(place, "Input should be a valid array"),
        }
    }

    fn strings(&mut self, value: Option<&Py>, place: &str) -> Option<Vec<String>> {
        let Some(value) = value else {
            return Some(Vec::new());
        };
        let items = self.list(value, place)?.iter().enumerate();
        let texts: Vec<_> = items
            .map(|(index, item)| self.string(item, &join(place, &index.to_string())))
            .collect();
        texts.into_iter().collect()
    }

    fn boolean(&mut self, value: Option<&Py>, place: &str) -> Option<bool> {
        const TRUE: [&str; 6] = ["1", "on", "t", "true", "y", "yes"];
        const FALSE: [&str; 6] = ["0", "off", "f", "false", "n", "no"];
        let word = match value {
            None => return Some(false),
            Some(Py::Bool(flag)) => return Some(*flag),
            Some(Py::Int(digits)) => digits.clone(),
            Some(Py::Float(number)) if number.fract() == 0.0 => format!("{:.0}", number + 0.0),
            Some(Py::Str(text)) => text.to_lowercase(),
            Some(_) => return self.add(place, "Input should be a valid boolean"),
        };
        if TRUE.contains(&word.as_str()) {
            Some(true)
        } else if FALSE.contains(&word.as_str()) {
            Some(false)
        } else {
            let message = "Input should be a valid boolean, unable to interpret input";
            self.add(place, message)
        }
    }

    fn case(&mut self, value: &Py, place: &str) -> Option<EvaluationCase> {
        let Py::Dict(map) = value else {
            return self.add(place, "Input should be an object");
        };
        let before = self.0.len();
        self.unknown_fields(map, place, &CASE_FIELDS);
        let [id, query] = ["id", "query"].map(|name| {
            let value = self.required(map, place, name)?;
            self.string(value, &join(place, name))
        });
        let prefixes = "allowed_path_prefixes";
        let allowed = self
            .required(map, place, prefixes)
            .and_then(|value| self.strings(Some(value), &join(place, prefixes)));
        let [expected, forbidden] = ["expected_paths", "forbidden_paths"]
            .map(|name| self.strings(map.get(name), &join(place, name)));
        let abstain = self.boolean(map.get("abstain"), &join(place, "abstain"));
        let case = EvaluationCase {
            id: id?,
            query: query?,
            allowed_path_prefixes: allowed?,
            expected_paths: expected?,
            forbidden_paths: forbidden?,
            abstain: abstain?,
        };
        if self.0.len() > before {
            return None;
        }
        match case.check() {
            Ok(()) => Some(case),
            Err(message) => self.add(place, &format!("Value error, {message}")),
        }
    }

    fn suite(&mut self, value: &Py) -> Option<EvaluationSuite> {
        let Py::Dict(map) = value else {
            return self.add("", "Input should be an object");
        };
        self.unknown_fields(map, "", &["version", "cases"]);
        if let Some(version) = self.required(map, "", "version")
            && !version.equals(&Py::Int("1".into()))
        {
            self.add::<()>("version", "Input should be 1");
        }
        let cases = self.required(map, "", "cases")?;
        let cases = self.list(cases, "cases")?.iter().enumerate();
        let cases: Vec<_> = cases
            .map(|(index, case)| self.case(case, &format!("cases.{index}")))
            .collect();
        let cases = cases.into_iter().collect::<Option<Vec<_>>>()?;
        if !self.0.is_empty() {
            return None;
        }
        let ids: Vec<_> = cases.iter().map(|case| case.id.clone()).collect();
        if ids.is_empty() || distinct(&ids).len() != ids.len() {
            return self.add("", "Value error, suite must contain cases with unique ids");
        }
        Some(EvaluationSuite { cases })
    }
}

fn join(place: &str, name: &str) -> String {
    if place.is_empty() {
        name.to_owned()
    } else {
        format!("{place}.{name}")
    }
}

impl EvaluationCase {
    pub(super) fn allows(&self, path: &str) -> bool {
        let mut prefixes = self.allowed_path_prefixes.iter();
        prefixes.any(|prefix| path.starts_with(prefix.as_str()))
    }

    fn paths(&self) -> impl Iterator<Item = &String> {
        self.expected_paths.iter().chain(&self.forbidden_paths)
    }

    fn check(&self) -> Result<(), String> {
        let prefixes = &self.allowed_path_prefixes;
        let expected = distinct(&self.expected_paths);
        if strip(&self.id).is_empty() || strip(&self.query).is_empty() {
            return Err("case id and query must not be empty".into());
        }
        if prefixes.is_empty() || !prefixes.iter().all(|prefix| prefix.starts_with("/skills/")) {
            return Err("case must have /skills/ path prefixes".into());
        }
        if self.abstain != expected.is_empty() {
            return Err("case must either abstain or declare expected paths".into());
        }
        if !expected.is_disjoint(&distinct(&self.forbidden_paths)) {
            return Err("expected and forbidden paths must not overlap".into());
        }
        for path in self.paths() {
            if !path.starts_with("/skills/") || !path.ends_with("/SKILL.md") {
                return Err(format!("invalid skill path: {path}"));
            }
            if !self.allows(path) {
                return Err(format!("skill path outside case allowlist: {path}"));
            }
        }
        Ok(())
    }
}

impl EvaluationSuite {
    /// Reads a dataset. A mistake in it is a `ValidationError` that names every
    /// wrong field.
    pub fn from_json(text: &str) -> Result<Self, Fail> {
        let mut errors = Errors::default();
        let suite = match codec::loads(text) {
            Ok(value) => errors.suite(&value),
            Err(error) => errors.add("", &format!("Invalid JSON: {}", error_text(&error))),
        };
        suite.ok_or_else(|| {
            let count = errors.0.len();
            let plural = if count == 1 { "" } else { "s" };
            let errors = errors.0.join("\n");
            let separator = if errors.starts_with('\n') { "" } else { "\n" };
            python_error(
                "ValidationError",
                format!("{count} validation error{plural} for EvaluationSuite{separator}{errors}"),
            )
        })
    }
}

/// Fails if a label names a skill that is not in the tree at `skills_root`.
pub fn validate_dataset_paths(suite: &EvaluationSuite, skills_root: &Path) -> Result<(), Fail> {
    for case in &suite.cases {
        for path in case.paths() {
            let relative = path_text(path.strip_prefix("/skills/").unwrap_or(path));
            let outside = relative.split('/').any(|part| part == "..");
            if outside || !skills_root.join(&relative).is_file() {
                let message = format!("case {}: skill does not exist: {path}", case.id);
                return Err(python_error("ValueError", message));
            }
        }
    }
    Ok(())
}
