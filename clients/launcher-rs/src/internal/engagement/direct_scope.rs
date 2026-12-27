//! Writes `plan/roe.json`: one machine-enforceable scope compiled from the
//! creation inputs. Creating the engagement with a scope is the authorization;
//! there is no separate approval marker.

use std::path::Path;

use chrono::{DateTime, Days, SecondsFormat, Utc};
use serde::Serialize;

use super::lifecycle::is_started;
use super::scope_targets::ScopeLists;
use super::workspace::{choice_for_engagement, is_slug, validate_slug};
use super::{Choice, engagement_dir};
use crate::internal::platform::go::{Error, join, mkdir_all, quote, write_file};
use crate::internal::platform::gojson::json_html_escape;

const DEFAULT_WINDOW_DAYS: i64 = 7;

#[derive(Serialize)]
struct RoeDocument<'a> {
    engagement_name: &'a str,
    machine_enforcement: MachineScope<'a>,
}

#[derive(Serialize)]
struct MachineScope<'a> {
    in_scope: &'a [String],
    out_of_scope: &'a [String],
    authorized_windows: [Window; 1],
    #[serde(skip_serializing_if = "<[String]>::is_empty")]
    forbidden_destinations: &'a [String],
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    allow_cloud_metadata: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    allow_sensitive_tlds: bool,
}

#[derive(Serialize)]
struct Window {
    start: String,
    end: String,
}

/// The optional controls that the runtime enforces. The default is the safe one:
/// a seven-day window, cloud metadata and sensitive TLDs blocked.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct ScopeOptions {
    /// Zero or less stands for the default length.
    pub window_days: i64,
    /// Always denied, in addition to the out-of-scope list.
    pub forbidden_destinations: Vec<String>,
    pub allow_cloud_metadata: bool,
    /// `.gov`, `.mil`, `.edu` and `.int`.
    pub allow_sensitive_tlds: bool,
}

impl ScopeOptions {
    pub fn window_days(&self) -> i64 {
        if self.window_days <= 0 {
            return DEFAULT_WINDOW_DAYS;
        }
        self.window_days
    }
}

pub(super) fn build_roe_document(
    slug: &str,
    lists: &ScopeLists,
    options: &ScopeOptions,
    now: DateTime<Utc>,
) -> Result<String, Error> {
    let encode_error = |cause: String| Error::new(format!("encode direct scope: {cause}"));
    let end = u64::try_from(options.window_days())
        .ok()
        .and_then(|days| now.checked_add_days(Days::new(days)))
        .ok_or_else(|| encode_error("the authorized window is too long".to_owned()))?;
    let stamp = |time: DateTime<Utc>| time.to_rfc3339_opts(SecondsFormat::Secs, true);
    let document = RoeDocument {
        engagement_name: slug,
        machine_enforcement: MachineScope {
            in_scope: &lists.in_scope,
            out_of_scope: &lists.out_of_scope,
            authorized_windows: [Window {
                start: stamp(now),
                end: stamp(end),
            }],
            forbidden_destinations: &options.forbidden_destinations,
            allow_cloud_metadata: options.allow_cloud_metadata,
            allow_sensitive_tlds: options.allow_sensitive_tlds,
        },
    };
    let json =
        serde_json::to_string_pretty(&document).map_err(|cause| encode_error(cause.to_string()))?;
    Ok(json_html_escape(&json) + "\n")
}

fn mkdir(path: &Path) -> Result<(), Error> {
    let mut builder = std::fs::DirBuilder::new();
    // Fails when the directory exists.
    builder.recursive(false);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder
        .create(path)
        .map_err(|error| Error::file("mkdir", path, &error))
}

/// Only ever fills a new workspace. Dropped entries were shown in the review.
pub(super) fn create_direct_engagement(
    home: &Path,
    slug: &str,
    lists: &ScopeLists,
    options: &ScopeOptions,
    now: DateTime<Utc>,
) -> Result<Choice, Error> {
    validate_slug(home, slug)?;
    lists.require_target()?;
    let document = build_roe_document(slug, lists, options, now)?;
    mkdir_all(join(&[home, Path::new("workspace")]), 0o700)
        .map_err(|error| error.wrap("create workspace root"))?;
    let root = engagement_dir(home, slug);
    mkdir(&root).map_err(|error| error.wrap("create engagement"))?;
    let plan = root.join("plan");
    mkdir(&plan).map_err(|error| error.wrap("create scope directory"))?;
    write_file(plan.join("roe.json"), document.as_bytes(), 0o600)
        .map_err(|error| error.wrap("write direct scope"))?;
    Ok(choice_for_engagement(home, slug))
}

/// Rewrites the scope of a draft, the only case in which roe.json is
/// overwritten. A started engagement keeps its scope.
pub(super) fn write_draft_scope(
    home: &Path,
    slug: &str,
    lists: &ScopeLists,
    options: &ScopeOptions,
    now: DateTime<Utc>,
) -> Result<(), Error> {
    if !is_slug(slug) {
        let name = quote(slug);
        return Err(Error::new(format!("invalid engagement name {name}")));
    }
    lists.require_target()?;
    let root = engagement_dir(home, slug);
    if is_started(&root) {
        return Err(Error::new(format!(
            "engagement {} has started; its scope is locked — create a new engagement for a different scope",
            quote(slug)
        )));
    }
    let document = build_roe_document(slug, lists, options, now)?;
    let plan = root.join("plan");
    mkdir_all(&plan, 0o700).map_err(|error| error.wrap("ensure scope directory"))?;
    write_file(plan.join("roe.json"), document.as_bytes(), 0o600)
        .map_err(|error| error.wrap("write draft scope"))
}
