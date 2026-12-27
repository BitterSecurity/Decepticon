//! Bounded tool output. Text over the limits goes to a workspace file and is
//! replaced with a preview of its first and last lines. As in Python, no agent
//! installs this.

use std::io;
use std::path::PathBuf;

use sha1::{Digest, Sha1};

use crate::python_text::splitlines;

const SPILL_DIR: &str = ".tool-output";
const PREVIEW_LINES: usize = 50;

#[derive(Clone, Debug)]
pub struct OutputBounds {
    pub max_lines: usize,
    pub max_bytes: usize,
    pub workspace: PathBuf,
}

impl OutputBounds {
    /// The default limits for the workspace of this process.
    pub fn from_environment() -> Self {
        Self::for_workspace(crate::scan_resume::process_workspace())
    }

    pub fn for_workspace(workspace: PathBuf) -> Self {
        Self {
            max_lines: 500,
            max_bytes: 30_000,
            workspace,
        }
    }

    /// Returns `text`, or its preview after the full text is saved.
    pub fn bound(&self, text: &str, tool_name: &str) -> io::Result<String> {
        let lines = splitlines(text);
        if text.len() <= self.max_bytes && lines.len() <= self.max_lines {
            return Ok(text.to_owned());
        }
        let path = self.spill(text, tool_name)?;
        let kept = (self.max_lines / 3).min(PREVIEW_LINES);
        let head = lines[..kept.min(lines.len())].join("\n");
        let mut parts = vec![
            format!(
                "[OUTPUT TRUNCATED: {} lines, {:.1} KB]",
                lines.len(),
                text.len() as f64 / 1024.0
            ),
            format!("[Full output saved to: {path}]"),
            format!("[Use: grep/sed/head/tail on {path} to read specific sections]"),
            String::new(),
            "=== HEAD ===".into(),
            cut(&head, self.max_bytes / 2).into(),
        ];
        let tail = match lines.len().checked_sub(2 * kept).filter(|rest| *rest > 0) {
            None => String::new(),
            Some(omitted) => {
                parts.push(format!("\n... [{omitted} lines omitted] ...\n"));
                // Python's `lines[-0:]` is every line.
                let from = if kept == 0 { 0 } else { lines.len() - kept };
                lines[from..].join("\n")
            }
        };
        if !tail.is_empty() {
            parts.push("=== TAIL ===".into());
            parts.push(tail);
        }
        Ok(parts.join("\n"))
    }

    fn spill(&self, text: &str, tool_name: &str) -> io::Result<String> {
        let start = &text.as_bytes()[..text.len().min(4096)];
        let id = format!("{:x}", Sha1::digest(start));
        let name = if tool_name.is_empty() {
            "output"
        } else {
            tool_name
        };
        let directory = self.workspace.join(SPILL_DIR);
        std::fs::create_dir_all(&directory)?;
        let path = directory.join(format!("{name}-{}.txt", &id[..12]));
        std::fs::write(&path, text)?;
        Ok(path.to_string_lossy().into_owned())
    }
}

/// The start of `text` that fits in `limit` bytes.
fn cut(text: &str, limit: usize) -> &str {
    &text[..text.floor_char_boundary(limit)]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::python_call::recorded::{files_after, mask_text};
    use crate::research::recon_replay::each_unit;
    use serde_json::json;

    #[test]
    fn previews_match_recorded_python_calls() {
        let units = include_str!("../fixtures/parity-units/internals_middleware.json");
        each_unit(units, "bound_output", |args, expected| {
            let segments = args[0].as_array().unwrap();
            let text: String = segments
                .iter()
                .map(|part| {
                    let count = part[1].as_u64().unwrap() as usize;
                    part[0].as_str().unwrap().repeat(count)
                })
                .collect();
            let root = tempfile::tempdir().unwrap();
            let mut bounds = OutputBounds::for_workspace(root.path().to_owned());
            if let Some(limits) = args[1].as_array() {
                bounds.max_lines = limits[0].as_u64().unwrap() as usize;
                bounds.max_bytes = limits[1].as_u64().unwrap() as usize;
            }
            let output = bounds.bound(&text, args[2].as_str().unwrap()).unwrap();
            let files = files_after(root.path());
            let saved: Vec<_> = files.as_object().unwrap().keys().collect();
            for saved in files.as_object().unwrap().values() {
                assert_eq!(saved.as_str(), Some(text.as_str()));
            }
            let output = mask_text(&output, root.path().to_str().unwrap());
            assert_eq!(json!({"output": output, "saved": saved}), *expected);
        });
    }
}
