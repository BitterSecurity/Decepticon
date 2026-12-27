//! The forms' colours: recessed graphite fields with a raised silver focus.

use super::background::is_dark;
use super::form::{Confirm, Error, Field, FieldStyles, Form, Group, Styles, Value, theme_base};
use super::style::Style;
use super::{
    COLOR_BORDER, COLOR_FOCUS, COLOR_GROUND, COLOR_MUTED, COLOR_RAISED, COLOR_SURFACE, COLOR_TEXT,
};

struct Ramp {
    text: &'static str,
    focus: &'static str,
    muted: &'static str,
    surface: &'static str,
    raised: &'static str,
    border: &'static str,
    ink: &'static str,
}

const DARK: Ramp = Ramp {
    text: COLOR_TEXT,
    focus: COLOR_FOCUS,
    muted: COLOR_MUTED,
    surface: COLOR_SURFACE,
    raised: COLOR_RAISED,
    border: COLOR_BORDER,
    ink: COLOR_GROUND,
};

/// Keeps the text legible on a light terminal.
const LIGHT: Ramp = Ramp {
    text: "#343434",
    focus: "#141414",
    muted: "#666666",
    surface: "#f4f4f4",
    raised: "#dedede",
    border: "#aaaaaa",
    ink: "#f4f4f4",
};

pub fn decepticon_theme(is_dark: bool) -> Styles {
    let ramp = if is_dark { DARK } else { LIGHT };
    let base = theme_base();
    let mut focused = paint(base.focused, &ramp);
    let mut blurred = paint(base.blurred, &ramp);
    focused.base = focused
        .base
        .border_foreground(ramp.focus)
        .background(ramp.surface)
        .padding_right(1);
    blurred.base = blurred.base.border_foreground(ramp.border);
    Styles {
        form_base: base.form_base.foreground(ramp.text),
        group_base: base.group_base.foreground(ramp.text),
        group_title: Style::new()
            .foreground(ramp.focus)
            .bold(true)
            .padding_bottom(1),
        group_description: Style::new().foreground(ramp.muted),
        focused,
        blurred,
    }
}

fn paint(field: FieldStyles, ramp: &Ramp) -> FieldStyles {
    let strong = |style: Style| style.foreground(ramp.focus).bold(true);
    let field = paint_options(field, ramp);
    let mut input = field.input;
    input.text = input.text.foreground(ramp.text).background(ramp.surface);
    input.placeholder = input
        .placeholder
        .foreground(ramp.muted)
        .background(ramp.surface);
    input.prompt = input.prompt.foreground(ramp.muted);
    FieldStyles {
        base: field.base.foreground(ramp.text),
        title: field.title.foreground(ramp.text).bold(true),
        description: field.description.foreground(ramp.muted),
        error_indicator: strong(field.error_indicator),
        error_message: strong(field.error_message),
        input,
        input_cursor: field.input_cursor.foreground(ramp.focus),
        focused_button: field
            .focused_button
            .background(ramp.focus)
            .foreground(ramp.ink)
            .bold(true),
        blurred_button: field
            .blurred_button
            .background(ramp.raised)
            .foreground(ramp.text),
        card: field
            .card
            .foreground(ramp.text)
            .border_foreground(ramp.border),
        note_title: strong(field.note_title),
        ..field
    }
}

/// Every part of an option has a background of its own. It stays legible when
/// the terminal's background was detected wrongly.
fn paint_options(field: FieldStyles, ramp: &Ramp) -> FieldStyles {
    let on_surface = |style: Style, color| style.foreground(color).background(ramp.surface);
    let on_raised = |style: Style| style.foreground(ramp.focus).background(ramp.raised);
    FieldStyles {
        selected_option: on_raised(field.selected_option).bold(true),
        // Also the look of an option under the cursor that is not checked.
        unselected_option: on_surface(field.unselected_option, ramp.text),
        selected_prefix: on_raised(field.selected_prefix),
        unselected_prefix: on_surface(field.unselected_prefix, ramp.muted),
        select_selector: on_surface(field.select_selector, ramp.focus),
        multi_select_selector: on_surface(field.multi_select_selector, ramp.focus),
        ..field
    }
}

/// The theme for the background that the terminal has now.
pub fn form_theme() -> Styles {
    decepticon_theme(is_dark())
}

/// Asks one question in the same theme as onboarding.
pub fn run_field(field: impl Field + 'static) -> Result<(), Error> {
    run_themed(field, form_theme())
}

/// Asks one question in the light colours, whatever the background is. The Go
/// launcher does so in `remove`.
pub fn run_light_field(field: impl Field + 'static) -> Result<(), Error> {
    run_themed(field, decepticon_theme(false))
}

fn run_themed(field: impl Field + 'static, theme: Styles) -> Result<(), Error> {
    let group = Group::new(vec![Box::new(field)]);
    Form::new(vec![group]).with_theme(theme).run()
}

/// What a yes-or-no prompt shows.
#[derive(Debug, Clone, Copy)]
pub struct Question<'a> {
    pub title: &'a str,
    pub description: &'a str,
    pub affirmative: &'a str,
    pub negative: &'a str,
}

impl Question<'_> {
    /// Asks with "no" selected. A prompt that fails or is aborted is a "no",
    /// because the user agreed to nothing.
    pub fn ask(&self) -> bool {
        self.answer().unwrap_or(false)
    }

    /// The same, but tells when the prompt failed or was aborted.
    pub fn answer(&self) -> Result<bool, Error> {
        let answer = Value::new(false);
        run_field(self.field(&answer)).map(|()| answer.get())
    }

    pub fn field(&self, answer: &Value<bool>) -> Confirm {
        Confirm::new()
            .title(self.title)
            .description(self.description)
            .affirmative(self.affirmative)
            .negative(self.negative)
            .value(answer)
    }
}
