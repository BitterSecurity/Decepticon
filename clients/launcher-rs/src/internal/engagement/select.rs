//! Picks the engagement to open, or creates one.

use std::path::Path;

use chrono::Utc;

use super::direct_scope::{create_direct_engagement, write_draft_scope};
use super::discovery::DiscoveryConfig;
use super::lifecycle::is_started;
use super::picker::{Outcome, Picker, PickerItem};
use super::scope_read::read_scope_summary;
use super::wizard::{Terminal, Wizard};
use super::workspace::{choice_for_engagement, scan_engagements};
use super::{Choice, engagement_dir};
use crate::internal::inventory::{self, Store};
use crate::internal::platform::go::{Context, Error};
use crate::internal::ui;
use crate::internal::ui::tea::{Output, Program};

/// Runs the picker on the terminal. The inventory at `inventory_dsn` only adds
/// suggestions: on a first run, before the stack is up, there is none.
pub fn select(home: impl AsRef<Path>, inventory_dsn: &str) -> Result<Choice, Error> {
    let home = home.as_ref();
    let inventory = open_inventory(inventory_dsn);
    let item = pick(home)?;
    let mut wizard = Wizard {
        home,
        inventory: &inventory,
        discovery: &DiscoveryConfig::default(),
        console: &mut Terminal,
    };
    open(&mut wizard, &item)
}

fn open_inventory(dsn: &str) -> Store {
    if dsn.is_empty() {
        return Store::default();
    }
    inventory::open(&Context::background(), dsn).unwrap_or_default()
}

fn pick(home: &Path) -> Result<PickerItem, Error> {
    let entries = scan_engagements(home).unwrap_or_else(|error| {
        ui::warning(&format!("Could not scan engagements: {error}"));
        Vec::new()
    });
    let mut picker = Picker::new(home, entries);
    Program::new(&mut picker, Output::Stdout)
        .run()
        .map_err(|error| Error::new(format!("engagement picker failed: {error}")))?;
    match picker.outcome {
        Outcome::Picked(item) => Ok(item),
        Outcome::Pending | Outcome::Quit => Err(Error::new("engagement picker cancelled")),
    }
}

/// Creates the engagement, or offers to change the scope of one that has not
/// started.
pub(super) fn open(wizard: &mut Wizard<'_>, item: &PickerItem) -> Result<Choice, Error> {
    let home = wizard.home;
    let Some(slug) = item.slug() else {
        let (slug, lists, options) = wizard.new_engagement()?;
        return create_direct_engagement(home, &slug, &lists, &options, Utc::now());
    };
    let root = engagement_dir(home, slug);
    let draft = read_scope_summary(&root).enforced && !is_started(&root);
    if draft && wizard.wants_edit(slug) {
        let (lists, options) = wizard.edit_draft(slug)?;
        write_draft_scope(home, slug, &lists, &options, Utc::now())?;
    }
    Ok(choice_for_engagement(home, slug))
}
