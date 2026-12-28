//! Terminal input and output.

mod fullscreen;
pub mod input;
mod key;
pub mod keypress;
pub mod kitty;
pub mod modes;
pub mod mouse;
pub mod output;
pub mod selection;
pub mod tty;

pub use input::{Input, InputReader};
pub use key::Key;
pub use mouse::{MouseEvent, MouseKind};
