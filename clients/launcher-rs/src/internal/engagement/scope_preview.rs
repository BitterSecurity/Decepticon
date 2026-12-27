use super::direct_scope::ScopeOptions;
use super::scope_targets::ScopeLists;
use crate::internal::platform::go::quote;

/// The text of the scope review, for a form note that reads `*`, `_` and
/// backticks as formatting. They are escaped so that the operator sees the exact
/// targets.
pub(super) fn render_scope_preview(
    slug: &str,
    lists: &ScopeLists,
    options: &ScopeOptions,
) -> String {
    let mut text = format!(
        "Engagement {} scope — this scope is the authorization.\n\n",
        quote(slug)
    );
    let mut line = |label: &str, value: &str| {
        text.extend([label, ": ", value, "\n"]);
    };
    let count = lists.in_scope.len();
    line(&format!("In scope ({count})"), &escaped(&lists.in_scope));
    if !lists.out_of_scope.is_empty() {
        line("Out of scope", &escaped(&lists.out_of_scope));
    }
    if !lists.dropped.is_empty() {
        let label = format!("Dropped ({})", lists.dropped.len());
        let value = escaped(&lists.dropped);
        let reason = "\n  (no DNS/IP target can match a dropped entry)";
        line(&label, &format!("{value}{reason}"));
    }
    let days = options.window_days();
    line("Authorized window", &format!("{days} day(s) from now"));
    if !options.forbidden_destinations.is_empty() {
        let forbidden = escaped(&options.forbidden_destinations);
        line("Forbidden destinations", &forbidden);
    }
    let toggles = format!(
        "{} · Sensitive TLDs: {}",
        allow_label(options.allow_cloud_metadata),
        allow_label(options.allow_sensitive_tlds)
    );
    line("Cloud metadata", &toggles);
    text.push_str("\nRed enforces this scope on every tool call.");
    text
}

fn escaped(targets: &[String]) -> String {
    let mut out = String::new();
    for c in targets.join(", ").chars() {
        if matches!(c, '\\' | '*' | '_' | '`') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

fn allow_label(allow: bool) -> &'static str {
    if allow { "allowed" } else { "blocked" }
}
