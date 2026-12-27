//! The parts of PyYAML 6.0.3 that the ported programs depend on: what
//! `yaml.safe_load` makes of a document, and the exact text of `yaml.dump`.

mod emit;
mod load;
mod node;
mod resolve;

pub(crate) use emit::{Style, dump};
pub(crate) use load::load;
pub(crate) use node::{Fields, Node, fields, replace};

#[cfg(test)]
mod tests;
