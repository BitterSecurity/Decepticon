//! Terminal input and output.

pub mod input;
mod key;
pub mod keypress;
pub mod mouse;
pub mod selection;

pub use input::{Input, InputReader};
pub use key::Key;
pub use mouse::{MouseEvent, MouseKind};
