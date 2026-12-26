use std::collections::BTreeMap;

use serde::Deserialize;

use super::golden;
use crate::internal::ui::ansi;
use crate::internal::ui::style::{
    Border, Position, Style, join_horizontal, join_vertical, style_runes, wrap,
};

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct TextCase {
    text: String,
    width: usize,
    strip: String,
    wrap: BTreeMap<String, String>,
    breaks: BTreeMap<String, String>,
    trunc: BTreeMap<String, String>,
    cut: BTreeMap<String, String>,
}

#[test]
fn text_operations_match_go() {
    for case in golden::<Vec<TextCase>>("text.json") {
        let text = &case.text;
        assert_eq!(ansi::string_width(text), case.width, "width of {text:?}");
        assert_eq!(ansi::strip(text), case.strip);
        type Operation = fn(&str, usize) -> String;
        let operations: [(_, Operation); 4] = [
            (&case.wrap, |text, n| wrap(text, n as i64, "")),
            (&case.breaks, |text, n| wrap(text, n as i64, ",.-; ")),
            (&case.trunc, |text, n| ansi::truncate(text, n, "…")),
            (&case.cut, |text, n| ansi::cut(text, 2, n)),
        ];
        for (index, (expected, operation)) in operations.iter().enumerate() {
            for (size, want) in *expected {
                let got = operation(text, size.parse().unwrap());
                assert_eq!(&got, want, "operation {index} at {size} on {text:?}");
            }
        }
    }
}

fn style(name: &str) -> Style {
    let new = Style::new;
    match name {
        "plain" => new(),
        "fg" => new().foreground("#d4d4d4"),
        "none" => new().foreground(""),
        "all" => new()
            .bold(true)
            .italic(true)
            .faint(true)
            .foreground("9")
            .background("236"),
        "off" => new().bold(false),
        "width" => new().width(14).background("#1c1c1c"),
        "narrow" => new().width(5).padding(0, 1),
        "padding" => new().padding(1, 2).background("4"),
        "height" => new().height(4).foreground("2"),
        "center" => new()
            .width(24)
            .align(Position::Center)
            .height(4)
            .align_vertical(Position::Center),
        "right" => new()
            .width(24)
            .align(Position::End)
            .align_vertical(Position::End)
            .height(3),
        "inline" => new().inline(true).padding(1, 1).foreground("#abc"),
        "reverse" => new()
            .reverse(true)
            .foreground("1")
            .background("2")
            .width(12),
        "underline" => new().underline(true).foreground("12"),
        "maxwidth" => new().max_width(6),
        "margin" => new()
            .margin_left(2)
            .margin_right(1)
            .margin_top(1)
            .margin_bottom(2),
        "inherit" => new()
            .margin_left(1)
            .bold(true)
            .inherit(&new().foreground("3").background("5").padding(2, 2)),
        "leftborder" => new()
            .padding_left(1)
            .border_style(Border::THICK)
            .border_left(true)
            .border_foreground("#eeeeee")
            .width(16),
        "rounded" => new()
            .border_style(Border::ROUNDED)
            .border_foreground("8")
            .padding(0, 1),
        "normal" => new()
            .border_style(Border::NORMAL)
            .border_sides([false, false, true, true])
            .width(12)
            .height(3),
        "hidden" => new().border_style(Border::HIDDEN).border_left(true),
        "value" => new().set_string("[•] ").foreground("#eeeeee"),
        other => panic!("no style {other}"),
    }
}

#[derive(Deserialize)]
struct StyleCases {
    texts: BTreeMap<String, String>,
    styles: BTreeMap<String, BTreeMap<String, String>>,
}

#[test]
fn styles_render_as_go() {
    let cases: StyleCases = golden("style.json");
    for (name, results) in &cases.styles {
        let style = style(name);
        for (key, want) in results {
            let got = match cases.texts.get(key) {
                Some(text) => style.render(text),
                None => style.to_string(),
            };
            assert_eq!(&got, want, "style {name}, text {key}");
        }
    }
}

#[test]
fn blocks_join_as_go() {
    let want: BTreeMap<String, String> = golden("join.json");
    let blocks = ["a\nbb\nccc\ndd", "日本", "x\ny\nzz"];
    let positions = [
        ("start", Position::Start),
        ("center", Position::Center),
        ("end", Position::End),
    ];
    for (name, position) in positions {
        assert_eq!(
            join_horizontal(position, &blocks),
            want[&format!("h-{name}")]
        );
        assert_eq!(join_vertical(position, &blocks), want[&format!("v-{name}")]);
    }
    let matched = Style::new().underline(true);
    let unmatched = Style::new().bold(true);
    assert_eq!(
        style_runes("matching", &[0, 1, 4, 7], &matched, &unmatched),
        want["runes"]
    );
}
