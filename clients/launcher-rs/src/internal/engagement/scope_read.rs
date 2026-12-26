//! Reads `plan/roe.json` back. An unreadable or malformed document reads as no
//! scope, so it never marks an engagement as authorized.

use std::path::Path;
use std::sync::LazyLock;

use chrono::{DateTime, FixedOffset};
use regex::Regex;

use super::direct_scope::ScopeOptions;
use crate::internal::platform::go::read_file;
use crate::internal::platform::gojson::{self, Node, RawMessage, go_struct};

/// Longest difference that Go's `time.Duration` can hold.
const LONGEST_WINDOW_DAYS: i64 = 106_751;

go_struct! {
    struct RoeDocument {
        machine_enforcement: Option<MachineScope> = "MachineEnforcement", "machine_enforcement";
    }
}

go_struct! {
    struct MachineScope {
        in_scope: Vec<RawMessage> = "InScope", "in_scope";
        out_of_scope: Vec<RawMessage> = "OutOfScope", "out_of_scope";
    }
}

go_struct! {
    struct HumanDocument {
        in_scope: Vec<ScopeEntry> = "InScope", "in_scope";
    }
}

go_struct! {
    struct ScopeEntry {
        target: String = "Target", "target";
    }
}

go_struct! {
    struct OptionsDocument {
        machine_enforcement: Option<EnforcedOptions> = "MachineEnforcement", "machine_enforcement";
    }
}

go_struct! {
    struct EnforcedOptions {
        authorized_windows: Vec<Window> = "AuthorizedWindows", "authorized_windows";
        forbidden_destinations: Vec<String> = "ForbiddenDestinations", "forbidden_destinations";
        allow_cloud_metadata: bool = "AllowCloudMetadata", "allow_cloud_metadata";
        allow_sensitive_tlds: bool = "AllowSensitiveTLDs", "allow_sensitive_tlds";
    }
}

go_struct! {
    struct Window {
        start: String = "Start", "start";
        end: String = "End", "end";
    }
}

/// What the picker shows of a scope.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScopeSummary {
    /// The first in-scope entry.
    pub target: String,
    pub in_count: usize,
    pub deny_count: usize,
    /// A machine block with an in-scope entry is enforced; older documents'
    /// `mode` key is ignored, as in the runtime.
    pub enforced: bool,
}

fn read_document(root: &Path) -> Option<Vec<u8>> {
    read_file(root.join("plan").join("roe.json")).ok()
}

/// Also accepts the older object-form entries, and shows the first target of a
/// document that only has a human scope.
pub(super) fn read_scope_summary(root: &Path) -> ScopeSummary {
    let Some(data) = read_document(root) else {
        return ScopeSummary::default();
    };
    let machine = machine_scope(&data).unwrap_or_default();
    let targets = entry_targets(&machine.in_scope);
    if let Some(first) = targets.first() {
        return ScopeSummary {
            target: first.clone(),
            in_count: targets.len(),
            deny_count: machine.out_of_scope.len(),
            enforced: true,
        };
    }
    let human = gojson::unmarshal::<HumanDocument>(&data).unwrap_or_default();
    ScopeSummary {
        target: human.in_scope.into_iter().next().unwrap_or_default().target,
        ..ScopeSummary::default()
    }
}

/// The in-scope and out-of-scope targets, for the draft form.
pub(super) fn read_scope_targets(root: &Path) -> (Vec<String>, Vec<String>) {
    let machine = read_document(root).and_then(|data| machine_scope(&data));
    let machine = machine.unwrap_or_default();
    (
        entry_targets(&machine.in_scope),
        entry_targets(&machine.out_of_scope),
    )
}

fn machine_scope(data: &[u8]) -> Option<MachineScope> {
    gojson::unmarshal::<RoeDocument>(data)
        .ok()?
        .machine_enforcement
}

fn entry_targets(entries: &[RawMessage]) -> Vec<String> {
    let nodes = entries.iter().filter_map(|entry| entry.0.as_ref());
    nodes.filter_map(entry_target).collect()
}

fn entry_target(entry: &Node) -> Option<String> {
    let target = match entry {
        Node::String(target) => target.clone(),
        entry => gojson::decode::<ScopeEntry>(entry).ok()?.target,
    };
    (!target.is_empty()).then_some(target)
}

/// The optional controls, for the draft form. Missing ones are the defaults.
pub(super) fn read_scope_options(root: &Path) -> ScopeOptions {
    let block = read_document(root)
        .and_then(|data| gojson::unmarshal::<OptionsDocument>(&data).ok())
        .and_then(|document| document.machine_enforcement);
    let Some(block) = block else {
        return ScopeOptions::default();
    };
    let window = block.authorized_windows.first();
    ScopeOptions {
        window_days: window.and_then(whole_days).unwrap_or_default(),
        forbidden_destinations: block.forbidden_destinations,
        allow_cloud_metadata: block.allow_cloud_metadata,
        allow_sensitive_tlds: block.allow_sensitive_tlds,
    }
}

fn whole_days(window: &Window) -> Option<i64> {
    let length = parse_time(&window.end)? - parse_time(&window.start)?;
    let days = length.num_days().min(LONGEST_WINDOW_DAYS);
    (days > 0).then_some(days)
}

static RFC3339: LazyLock<Result<Regex, regex::Error>> =
    LazyLock::new(|| Regex::new(r"^\d{4}-\d\d-\d\dT\d\d:\d\d:[0-5]\d([.,]\d+)?(Z|[+-]\d\d:\d\d)$"));

/// `time.Parse(time.RFC3339, text)`, which takes neither lower-case letters nor
/// leap seconds.
fn parse_time(text: &str) -> Option<DateTime<FixedOffset>> {
    let pattern = RFC3339.as_ref().ok()?;
    if !pattern.is_match(text) {
        return None;
    }
    DateTime::parse_from_rfc3339(&text.replace(',', ".")).ok()
}
