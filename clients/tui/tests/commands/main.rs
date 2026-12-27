//! Commands against loopback servers and temporary directories.

mod catalog;
#[path = "../common/mod.rs"]
mod common;
mod diagnostics;
mod inbox;
mod model;
mod prerequisites;
#[cfg(unix)]
mod replay;
mod scope;
mod screen;

use std::rc::Rc;

use decepticon_tui::env::Env;
use decepticon_tui::host::Host;

pub fn host(pairs: &[(&str, &str)]) -> Rc<Host> {
    Host::new(Env::from_pairs(pairs.iter().copied())).expect("host")
}
