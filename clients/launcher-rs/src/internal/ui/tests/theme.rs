use std::collections::BTreeMap;

use super::golden;
use crate::internal::ui::ansi::color::Color;
use crate::internal::ui::form::{FieldStyles, Styles, theme_base, theme_charm};
use crate::internal::ui::{decepticon_theme, style::Style};

fn field_styles(field: &FieldStyles) -> Vec<&Style> {
    vec![
        &field.base,
        &field.title,
        &field.description,
        &field.error_indicator,
        &field.error_message,
        &field.select_selector,
        &field.multi_select_selector,
        &field.selected_option,
        &field.selected_prefix,
        &field.unselected_option,
        &field.unselected_prefix,
        &field.input.prompt,
        &field.input.text,
        &field.input.placeholder,
        &field.input_cursor,
        &field.focused_button,
        &field.blurred_button,
        &field.card,
        &field.note_title,
    ]
}

fn rendered(styles: &Styles) -> Vec<String> {
    let mut all = vec![
        &styles.form_base,
        &styles.group_base,
        &styles.group_title,
        &styles.group_description,
    ];
    all.extend(field_styles(&styles.focused));
    all.extend(field_styles(&styles.blurred));
    all.iter().map(|style| style.render("ab\nc")).collect()
}

#[test]
fn themes_match_the_original() {
    for (name, want) in golden::<BTreeMap<String, Vec<String>>>("theme.json") {
        let (theme, dark) = name.split_once(' ').unwrap();
        let styles = match theme {
            "decepticon" => decepticon_theme(dark == "true"),
            "charm" => theme_charm(dark == "true"),
            _ => theme_base(),
        };
        for (index, (got, want)) in rendered(&styles).iter().zip(&want).enumerate() {
            assert_eq!(got, want, "{name}, style {index}");
        }
    }
}

#[test]
fn selected_option_carries_own_background() {
    for dark in [true, false] {
        let theme = decepticon_theme(dark);
        assert!(
            theme.focused.selected_option.get_background().is_some(),
            "dark={dark}: the active row can disappear when canvas detection flips"
        );
    }
}

#[test]
fn unselected_option_carries_own_background() {
    for dark in [true, false] {
        let theme = decepticon_theme(dark);
        for field in [&theme.focused, &theme.blurred] {
            assert!(
                field.unselected_option.get_background().is_some(),
                "dark={dark}: an unchecked row can disappear on the terminal's background"
            );
        }
    }
}

#[test]
fn forms_follow_the_background() {
    for (dark, text) in [(true, "#d4d4d4"), (false, "#343434")] {
        let option = decepticon_theme(dark).focused.unselected_option;
        assert_eq!(option.get_foreground(), Color::parse(text));
    }
}
