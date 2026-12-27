//! The documents that plan and record an engagement.
//!
//! Ports the models of `decepticon_core/types/engagement.py` that
//! [`crate::opplan`] does not have. The generated JSON schemas are unchanged.

mod baseline;
mod expansion;
mod finding;

use indexmap::IndexMap;
use quantum_agent_harness::prelude::Fail;
use serde::Serialize;
use serde_json::Value;

pub use baseline::*;
pub use expansion::*;
pub use finding::*;

use crate::opplan::{ObjectivePhase, Opplan};
use crate::pydantic::{Field, choices, fields, model};
use crate::python_file::{os_fail, path_text, python_path};
use crate::python_tool::python_error;

choices!(ObjectivePhase);

/// Read by the planner's own rules, which take no text or bool for a number.
impl Field for Opplan {
    fn read(value: &Value) -> Result<Self, String> {
        fields(value)?;
        serde_json::from_value(value.clone()).map_err(|error| error.to_string())
    }
}

/// Python `datetime.now().isoformat()`: local time without an offset.
fn now() -> String {
    let now = chrono::Local::now().naive_local();
    let whole = chrono::Timelike::nanosecond(&now) / 1000 == 0;
    let format = if whole {
        "%Y-%m-%dT%H:%M:%S"
    } else {
        "%Y-%m-%dT%H:%M:%S%.6f"
    };
    now.format(format).to_string()
}

model! {
    /// The complete document set of an engagement.
    EngagementBundle {
        roe: RoE,
        conops: Conops,
        opplan: Opplan,
        deconfliction: DeconflictionPlan,
        threat_profile: Option<ThreatProfile> = None,
        cleanup: Option<CleanupPlan> = None,
        abort: Option<AbortPlan> = None,
        contact: Option<ContactPlan> = None,
        data_handling: Option<DataHandlingPlan> = None,
    }
}

fn text(document: &impl Serialize) -> Result<String, Fail> {
    serde_json::to_string_pretty(document)
        .map_err(|error| python_error("ValueError", error.to_string()))
}

impl EngagementBundle {
    /// The documents to write, by file name. The last five only when present.
    fn documents(&self) -> Result<IndexMap<&'static str, String>, Fail> {
        let mut documents = IndexMap::from([
            ("roe", text(&self.roe)?),
            ("conops", text(&self.conops)?),
            ("opplan", text(&self.opplan)?),
            ("deconfliction", text(&self.deconfliction)?),
        ]);
        let expansion = [
            ("threat-profile", self.threat_profile.as_ref().map(text)),
            ("cleanup", self.cleanup.as_ref().map(text)),
            ("abort", self.abort.as_ref().map(text)),
            ("contact", self.contact.as_ref().map(text)),
            ("data-handling", self.data_handling.as_ref().map(text)),
        ];
        for (name, document) in expansion {
            if let Some(document) = document {
                documents.insert(name, document?);
            }
        }
        Ok(documents)
    }

    /// Writes the documents to `<engagement_dir>/plan/` and gives their paths.
    ///
    /// Makes no other directory: the tools that fill them create those.
    pub fn save(&self, engagement_dir: &str) -> Result<IndexMap<String, String>, Fail> {
        let plan = match engagement_dir {
            "" => "plan".to_owned(),
            dir => path_text(&format!("{dir}/plan")),
        };
        let folder = python_path(&plan);
        std::fs::create_dir_all(&folder).map_err(|error| os_fail(&error, &folder))?;
        let mut files = IndexMap::new();
        for (name, document) in self.documents()? {
            let path = format!("{plan}/{name}.json");
            let file = python_path(&path);
            std::fs::write(&file, document).map_err(|error| os_fail(&error, &file))?;
            files.insert(name.to_owned(), path);
        }
        Ok(files)
    }
}

#[cfg(test)]
mod tests;
