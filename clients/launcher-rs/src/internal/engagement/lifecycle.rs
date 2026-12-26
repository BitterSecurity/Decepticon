use std::path::Path;

use chrono::{SecondsFormat, Utc};

use crate::internal::platform::go::{Error, exists, join, mkdir_all, write_file};

/// Lives next to roe.json; its presence locks the scope.
pub(super) const STARTED_MARKER: &str = ".started";

/// Records that the engagement run has begun. From then on a different scope
/// requires a new engagement. A second call keeps the first timestamp.
pub fn mark_started(workspace: impl AsRef<Path>) -> Result<(), Error> {
    let plan = join(&[workspace.as_ref(), Path::new("plan")]);
    let marker = plan.join(STARTED_MARKER);
    if exists(&marker) {
        return Ok(());
    }
    mkdir_all(&plan, 0o700)?;
    let now = Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true);
    write_file(&marker, format!("{now}\n").as_bytes(), 0o600)
}

/// Whether the scope is locked. A draft may still be edited.
pub fn is_started(workspace: impl AsRef<Path>) -> bool {
    exists(join(&[
        workspace.as_ref(),
        Path::new("plan"),
        Path::new(STARTED_MARKER),
    ]))
}
