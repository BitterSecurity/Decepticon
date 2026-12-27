//! Lists that take the prompt's place until something is chosen.

mod command;
mod question;
mod text_input;

pub use command::{CommandPicker, PickerAction};
pub use question::{QuestionAction, QuestionPicker};

use crate::terminal::MouseEvent;

/// One entry up or down for a turn of the wheel.
fn stepped(index: usize, event: &MouseEvent, count: usize) -> usize {
    if event.delta < 0 {
        index.saturating_sub(1)
    } else {
        (index + 1).min(count.saturating_sub(1))
    }
}
