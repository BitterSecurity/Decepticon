//! The forms that collect, review and change an engagement's scope.

use std::path::Path;

use super::direct_scope::ScopeOptions;
use super::discovery::{DiscoveryConfig, SCOPE_DISCOVERY_BUDGET, discover_scope, discovery_zone};
use super::engagement_dir;
use super::scope_preview::render_scope_preview;
use super::scope_read::{read_scope_options, read_scope_targets};
use super::scope_targets::{
    ScopeLists, build_scope_lists, dedupe_scope_targets, split_scope_targets,
};
use super::workspace::validate_slug;
use crate::internal::inventory::Store;
use crate::internal::platform::go::{Context, Error};
use crate::internal::ui::form::{
    self, Choice, Confirm, Field, Form, Group, Input, MultiSelect, Note, Value,
};
use crate::internal::ui::{self, decepticon_theme};

const MAX_SUGGESTION_ROWS: usize = 12;

/// Where the wizard asks and reports.
pub(super) trait Console {
    fn ask(&mut self, form: Form) -> Result<(), form::Error>;
    fn info(&mut self, message: &str);
}

pub(super) struct Terminal;

impl Console for Terminal {
    fn ask(&mut self, mut form: Form) -> Result<(), form::Error> {
        form.run()
    }

    fn info(&mut self, message: &str) {
        ui::info(message);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Purpose {
    Create,
    Save,
}

impl Purpose {
    fn verb(self) -> &'static str {
        match self {
            Self::Create => "Create",
            Self::Save => "Save",
        }
    }

    fn question(self) -> &'static str {
        match self {
            Self::Create => "Create this engagement?",
            Self::Save => "Save scope changes?",
        }
    }
}

pub(super) struct Wizard<'a> {
    pub home: &'a Path,
    /// Does nothing when the stack is not up.
    pub inventory: &'a Store,
    pub discovery: &'a DiscoveryConfig,
    pub console: &'a mut dyn Console,
}

type Scope = (ScopeLists, ScopeOptions);

impl Wizard<'_> {
    pub fn new_engagement(&mut self) -> Result<(String, ScopeLists, ScopeOptions), Error> {
        let slug = Value::new(String::new());
        let targets = Value::new(String::new());
        let out_of_scope = Value::new(String::new());
        let home = self.home.to_owned();
        let fields: Vec<Box<dyn Field>> = vec![
            Box::new(
                Input::new()
                    .title("Engagement name")
                    .description("Lowercase, hyphens allowed. Used as the workspace directory name (e.g., acme-external-2026).")
                    .placeholder("e.g., acme-external-2026")
                    .value(&slug)
                    .validate(move |slug| validate_slug(&home, slug).map_err(text)),
            ),
            Box::new(
                target_input(&targets)
                    .description("Targets you are authorized to test — URLs, hostnames, CIDRs, or *.domain globs; commas or spaces separate entries. Creating the engagement with a scope is the authorization.")
                    .placeholder("example.com, 10.0.0.0/24, *.decepticon.red"),
            ),
            Box::new(
                out_of_scope_input(&out_of_scope).placeholder("admin.example.com, 10.0.0.5/32"),
            ),
        ];
        self.ask(Group::new(fields).title("New engagement"))
            .map_err(|error| error.wrap("engagement setup cancelled"))?;
        let slug = slug.get();
        validate_slug(self.home, &slug)?;
        let (lists, options) = self.collect_scope(
            &slug,
            targets.get(),
            &out_of_scope.get(),
            Purpose::Create,
            ScopeOptions::default(),
        )?;
        Ok((slug, lists, options))
    }

    /// Starts from the draft's scope. Writing it fails once the run has started.
    pub fn edit_draft(&mut self, slug: &str) -> Result<Scope, Error> {
        let root = engagement_dir(self.home, slug);
        let (in_scope, out_of_scope) = read_scope_targets(&root);
        let targets = Value::new(in_scope.join(" "));
        let out_of_scope = Value::new(out_of_scope.join(" "));
        let fields: Vec<Box<dyn Field>> = vec![
            Box::new(
                target_input(&targets)
                    .description("In-scope targets — URLs, hostnames, CIDRs, or *.domain globs; commas or spaces separate entries."),
            ),
            Box::new(out_of_scope_input(&out_of_scope)),
        ];
        self.ask(Group::new(fields).title(&format!("Edit draft scope — {slug}")))
            .map_err(|error| error.wrap("scope edit cancelled"))?;
        self.collect_scope(
            slug,
            targets.get(),
            &out_of_scope.get(),
            Purpose::Save,
            read_scope_options(&root),
        )
    }

    /// Whether to change a draft's scope, which starting the engagement locks.
    /// Without an answer the scope stays as it is.
    pub fn wants_edit(&mut self, slug: &str) -> bool {
        let edit = Value::new(false);
        let confirm = Confirm::new()
            .title(&format!("\"{slug}\" is a draft — edit its scope before starting?"))
            .description("Starting the engagement locks the scope (a different scope then needs a new engagement). Edit to adjust in/out scope with passive suggestions, or Keep to start as-is.")
            .affirmative("Edit")
            .negative("Keep")
            .value(&edit);
        self.ask(Group::new(vec![Box::new(confirm)])).is_ok() && edit.get()
    }

    fn ask(&mut self, group: Group) -> Result<(), Error> {
        // The light colours, whatever the background is, as in the Go launcher.
        let form = Form::new(vec![group]).with_theme(decepticon_theme(false));
        self.console.ask(form).map_err(Error::from)
    }

    fn collect_scope(
        &mut self,
        slug: &str,
        mut targets: String,
        out_of_scope: &str,
        purpose: Purpose,
        seed: ScopeOptions,
    ) -> Result<Scope, Error> {
        // Input that ends within a form skips its checks, so repeat them.
        let (in_scope, _) = dedupe_scope_targets(&split_scope_targets(&targets))?;
        if in_scope.is_empty() {
            return Err(Error::new(
                "scope entry cancelled: no in-scope target entered",
            ));
        }
        dedupe_scope_targets(&split_scope_targets(out_of_scope))?;

        let zone = discovery_zone(&in_scope);
        if !zone.is_empty() {
            for more in self.suggest(zone) {
                targets = format!("{targets} {more}").trim().to_owned();
            }
        }
        let lists = build_scope_lists(&targets, out_of_scope)?;
        let options = self.scope_options(seed);
        self.review(slug, &lists, &options, purpose)?;
        Ok((lists, options))
    }

    /// More targets that the operator accepted or typed. Discovery and the
    /// inventory are optional: without them the typed targets stand.
    fn suggest(&mut self, zone: &str) -> Vec<String> {
        let ctx = Context::background();
        let remembered = self.inventory.lookup(&ctx, zone).unwrap_or_default();
        if !remembered.is_empty() {
            self.console.info(&format!(
                "Reusing {} remembered asset(s) for {zone} from the inventory.",
                remembered.len()
            ));
        }
        self.console.info(&format!(
            "Checking passive scope suggestions (up to {}s)...",
            SCOPE_DISCOVERY_BUDGET.as_secs()
        ));
        let found = discover_scope(&ctx, zone, SCOPE_DISCOVERY_BUDGET, self.discovery);
        // Best effort: this run does not need what is remembered for later ones.
        let _ = self
            .inventory
            .record(&ctx, zone, "passive", &found.recommended);
        let recommended = merge_recommendations(&remembered, &found.recommended);
        let notes = found.notes.join("; ");
        self.console.info(&match recommended.len() {
            0 => format!(
                "Passive discovery found nothing: {notes}. Continuing with your typed targets."
            ),
            _ if !notes.is_empty() => format!(
                "Some passive sources did not respond: {notes}. Review the available suggestions or enter scope manually."
            ),
            count => format!("Passive discovery: {count} suggestion(s) in the {zone} zone."),
        });
        self.scope_suggestions(recommended).unwrap_or_default()
    }

    /// Everything is checked at first. `None` if the form was cancelled.
    fn scope_suggestions(&mut self, recommended: Vec<String>) -> Option<Vec<String>> {
        if recommended.is_empty() {
            return None;
        }
        let additional = Value::new(String::new());
        let choices = recommended
            .iter()
            .map(|host| Choice::new(host, host.clone()).selected(true))
            .collect();
        let rows = recommended.len().min(MAX_SUGGESTION_ROWS);
        let accepted = Value::new(recommended);
        let fields: Vec<Box<dyn Field>> = vec![
            Box::new(
                MultiSelect::new()
                    .title("Recommended in-scope entries")
                    .description("Passive discovery (CT logs + passive DNS) found these hosts in the target's zone.\nSPACE toggles, ENTER confirms — unchecked entries stay out of scope.\nYour typed targets remain in scope regardless.")
                    .filterable(true)
                    .height(i64::try_from(rows).unwrap_or(i64::MAX))
                    .options(choices)
                    .value(&accepted),
            ),
            Box::new(
                Input::new()
                    .title("Additional in-scope (optional)")
                    .description("Anything the discovery missed — same format as the target scope.")
                    .placeholder("admin.decepticon.red, 10.0.0.0/24")
                    .value(&additional),
            ),
        ];
        self.ask(Group::new(fields).title("Scope suggestions"))
            .ok()?;
        let mut more = accepted.get();
        more.push(additional.get().trim().to_owned());
        Some(more)
    }

    /// The optional controls that the runtime enforces. A cancelled form keeps
    /// the present ones.
    fn scope_options(&mut self, seed: ScopeOptions) -> ScopeOptions {
        let window = Value::new(seed.window_days().to_string());
        let forbidden = Value::new(seed.forbidden_destinations.join(", "));
        let cloud = Value::new(seed.allow_cloud_metadata);
        let tlds = Value::new(seed.allow_sensitive_tlds);
        let fields: Vec<Box<dyn Field>> = vec![
            Box::new(
                Input::new()
                    .title("Authorized window (days)")
                    .description("How long the engagement is authorized to run from now. Outside this window the agent pauses.")
                    .value(&window)
                    .validate(|days| match parse_days(days) {
                        Some(_) => Ok(()),
                        None => Err("enter a positive number of days".to_owned()),
                    }),
            ),
            Box::new(
                Input::new()
                    .title("Forbidden destinations (optional)")
                    .description("Always-denied hosts/IPs, in addition to the out-of-scope list and the built-in cloud-metadata guard.")
                    .value(&forbidden)
                    .validate(check_optional_targets),
            ),
            Box::new(allow_confirm(
                "Allow cloud-metadata endpoints?",
                "169.254.169.254 and friends. Default: blocked (recommended).",
                &cloud,
            )),
            Box::new(allow_confirm(
                "Allow sensitive TLDs (.gov/.mil/.edu/.int)?",
                "Default: blocked (recommended).",
                &tlds,
            )),
        ];
        let answered = self.ask(Group::new(fields).title("Scope options (optional)"));
        if answered.is_err() {
            return seed;
        }
        let forbidden = forbidden.get();
        ScopeOptions {
            window_days: parse_days(&window.get()).unwrap_or(seed.window_days()),
            forbidden_destinations: kept_targets(&forbidden),
            allow_cloud_metadata: cloud.get(),
            allow_sensitive_tlds: tlds.get(),
        }
    }

    /// Shows what will be enforced; only an explicit yes goes on.
    fn review(
        &mut self,
        slug: &str,
        lists: &ScopeLists,
        options: &ScopeOptions,
        purpose: Purpose,
    ) -> Result<(), Error> {
        let confirmed = Value::new(false);
        let fields: Vec<Box<dyn Field>> = vec![
            Box::new(
                Note::new()
                    .title("Review the generated scope")
                    .description(&render_scope_preview(slug, lists, options)),
            ),
            Box::new(
                Confirm::new()
                    .title(purpose.question())
                    .affirmative(purpose.verb())
                    .negative("Cancel")
                    .value(&confirmed),
            ),
        ];
        self.ask(Group::new(fields))
            .map_err(|error| error.wrap("scope review cancelled"))?;
        if !confirmed.get() {
            return Err(Error::new("scope review rejected"));
        }
        Ok(())
    }
}

fn target_input(targets: &Value<String>) -> Input {
    Input::new()
        .title("Target scope")
        .value(targets)
        .validate(check_targets)
}

fn out_of_scope_input(targets: &Value<String>) -> Input {
    Input::new()
        .title("Out of scope (optional)")
        .description("Entries the engagement must never touch; they override any in-scope match.")
        .value(targets)
        .validate(check_optional_targets)
}

fn allow_confirm(title: &str, description: &str, value: &Value<bool>) -> Confirm {
    Confirm::new()
        .title(title)
        .description(description)
        .affirmative("Allow")
        .negative("Block")
        .value(value)
}

#[expect(clippy::needless_pass_by_value, reason = "used with map_err")]
fn text(error: Error) -> String {
    error.to_string()
}

fn check_targets(targets: &str) -> Result<(), String> {
    let (kept, _) = dedupe_scope_targets(&split_scope_targets(targets)).map_err(text)?;
    if kept.is_empty() {
        return Err("enter at least one in-scope target".to_owned());
    }
    Ok(())
}

fn check_optional_targets(targets: &str) -> Result<(), String> {
    dedupe_scope_targets(&split_scope_targets(targets)).map_err(text)?;
    Ok(())
}

/// Nothing when an entry is unusable, which only input that ends within the form
/// can leave behind.
fn kept_targets(targets: &str) -> Vec<String> {
    dedupe_scope_targets(&split_scope_targets(targets))
        .map_or_else(|_| Vec::new(), |(kept, _)| kept)
}

fn parse_days(text: &str) -> Option<i64> {
    text.trim().parse().ok().filter(|&days| days > 0)
}

/// Remembered hosts first, each host once.
pub(super) fn merge_recommendations(remembered: &[String], live: &[String]) -> Vec<String> {
    let mut merged: Vec<String> = Vec::new();
    for host in remembered.iter().chain(live).map(|host| host.trim()) {
        if !host.is_empty() && !merged.iter().any(|known| known == host) {
            merged.push(host.to_owned());
        }
    }
    merged
}
