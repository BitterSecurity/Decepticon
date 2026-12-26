//! Styles of forms.

use std::rc::Rc;

use crate::internal::ui::style::{Border, Style};
use crate::internal::ui::widget::text_input::StateStyles;

/// The styles of one form. Fields share them.
pub type Theme = Rc<Styles>;

#[derive(Clone, Debug)]
pub struct Styles {
    pub form_base: Style,
    pub group_base: Style,
    pub group_title: Style,
    pub group_description: Style,
    pub focused: FieldStyles,
    pub blurred: FieldStyles,
}

#[derive(Clone, Debug)]
pub struct FieldStyles {
    pub base: Style,
    pub title: Style,
    pub description: Style,
    pub error_indicator: Style,
    pub error_message: Style,
    pub select_selector: Style,
    pub multi_select_selector: Style,
    pub selected_option: Style,
    pub selected_prefix: Style,
    pub unselected_option: Style,
    pub unselected_prefix: Style,
    pub input: StateStyles,
    pub input_cursor: Style,
    pub focused_button: Style,
    pub blurred_button: Style,
    pub card: Style,
    pub note_title: Style,
}

/// The layout that all themes start from.
pub fn theme_base() -> Styles {
    let button = Style::new().padding(0, 2).margin_right(1);
    let base = Style::new()
        .padding_left(1)
        .border_style(Border::THICK)
        .border_left(true);
    let text = |value: &str| Style::new().set_string(value);
    let focused = FieldStyles {
        card: base.clone(),
        base,
        title: Style::new(),
        description: Style::new(),
        error_indicator: text(" *"),
        error_message: text(" *"),
        select_selector: text("> "),
        multi_select_selector: text("> "),
        selected_option: Style::new(),
        selected_prefix: text("[•] "),
        unselected_option: Style::new(),
        unselected_prefix: text("[ ] "),
        input: StateStyles {
            prompt: Style::new(),
            text: Style::new(),
            placeholder: Style::new().foreground("8"),
        },
        input_cursor: Style::new(),
        focused_button: button.clone().foreground("0").background("7"),
        blurred_button: button.foreground("7").background("0"),
        note_title: Style::new(),
    };
    let blurred_base = focused.base.clone().border_style(Border::HIDDEN);
    let blurred = FieldStyles {
        card: blurred_base.clone(),
        base: blurred_base,
        multi_select_selector: text("  "),
        ..focused.clone()
    };
    Styles {
        form_base: Style::new(),
        group_base: Style::new(),
        group_title: Style::new(),
        group_description: Style::new(),
        focused,
        blurred,
    }
}

/// The default theme, for fields that are shown before they get another one.
pub fn theme_charm(is_dark: bool) -> Styles {
    let pick = |light, dark| if is_dark { dark } else { light };
    let normal = pick("252", "235");
    let indigo = pick("#5A56E0", "#7571F9");
    let green = pick("#02BA84", "#02BF87");
    let red = pick("#FF4672", "#ED567A");
    let fuchsia = "#F780E2";

    let mut styles = theme_base();
    let base = styles.focused;
    let title = base.title.foreground(indigo).bold(true);
    let description = base.description.foreground(pick("", "243"));
    let focused_base = base.base.border_foreground("238");
    let focused = FieldStyles {
        card: focused_base.clone(),
        base: focused_base,
        note_title: base
            .note_title
            .foreground(indigo)
            .bold(true)
            .margin_bottom(1),
        error_indicator: base.error_indicator.foreground(red),
        error_message: base.error_message.foreground(red),
        select_selector: base.select_selector.foreground(fuchsia),
        multi_select_selector: base.multi_select_selector.foreground(fuchsia),
        selected_option: base.selected_option.foreground(green),
        selected_prefix: Style::new()
            .foreground(pick("#02CF92", "#02A877"))
            .set_string("✓ "),
        unselected_prefix: Style::new().foreground(pick("", "243")).set_string("• "),
        unselected_option: base.unselected_option.foreground(normal),
        focused_button: base
            .focused_button
            .foreground("#FFFDF5")
            .background(fuchsia),
        blurred_button: base
            .blurred_button
            .foreground(normal)
            .background(pick("237", "252")),
        input: StateStyles {
            prompt: base.input.prompt.foreground(fuchsia),
            text: base.input.text,
            placeholder: base.input.placeholder.foreground(pick("248", "238")),
        },
        input_cursor: base.input_cursor.foreground(green),
        title: title.clone(),
        description: description.clone(),
    };
    let blurred_base = focused.base.clone().border_style(Border::HIDDEN);
    styles.blurred = FieldStyles {
        card: blurred_base.clone(),
        base: blurred_base,
        ..focused.clone()
    };
    styles.focused = focused;
    styles.group_title = title;
    styles.group_description = description;
    styles
}

/// The theme and focus of a field.
pub(super) struct Appearance {
    theme: Theme,
    themed: bool,
    pub focused: bool,
}

impl Default for Appearance {
    fn default() -> Self {
        Appearance {
            theme: Rc::new(theme_charm(false)),
            themed: false,
            focused: false,
        }
    }
}

impl Appearance {
    /// Returns whether the theme was taken; only the first one is.
    pub fn set_theme(&mut self, theme: &Theme) -> bool {
        if self.themed {
            return false;
        }
        self.theme = Rc::clone(theme);
        self.themed = true;
        true
    }

    pub fn styles(&self) -> &FieldStyles {
        match self.focused {
            true => &self.theme.focused,
            false => &self.theme.blurred,
        }
    }

    pub fn focused_styles(&self) -> &FieldStyles {
        &self.theme.focused
    }
}
