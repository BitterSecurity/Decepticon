//! Text that carries escape sequences: measuring, cutting, wrapping and
//! recolouring it exactly as the Go launcher's terminal libraries do.

pub mod color;
mod parser;
pub mod sgr;
mod text;
mod width;
mod width_table;

pub use color::Color;
pub use text::{cut, string_width, strip, strip_bytes, truncate, wrap};
pub use width::{char_width, cluster_width};
