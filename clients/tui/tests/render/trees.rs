//! Random element trees against Ink itself.

use decepticon_tui::ui::{Border, BoxNode, Level, Node, Text, column, draw, row};
use ratatui::style::Color;
use serde_json::Value;

fn color(value: &Value) -> Option<Color> {
    let hex = value.as_str()?.trim_start_matches('#');
    let part = |start: usize| u8::from_str_radix(&hex[start..start + 2], 16).expect("hex");
    Some(Color::Rgb(part(0), part(2), part(4)))
}

fn text_node(value: &Value) -> Text {
    let style = &value["style"];
    let on = |name: &str| style[name].as_bool().unwrap_or(false);
    let mut text = Text::default();
    text.style.color = color(&style["color"]);
    text.style.background = color(&style["backgroundColor"]);
    text.style.dim = on("dimColor");
    text.style.bold = on("bold");
    text.style.italic = on("italic");
    text.style.underline = on("underline");
    text.style.strikethrough = on("strikethrough");
    text.style.inverse = on("inverse");
    text.truncate = style["wrap"].is_string();
    for child in value["children"].as_array().expect("children") {
        text = match child.as_str() {
            Some(content) => text.span(content),
            None => text.span(text_node(child)),
        };
    }
    text
}

fn box_node(value: &Value) -> BoxNode {
    let style = &value["style"];
    let number = |name: &str| style[name].as_f64().map(|value| value as f32);
    let mut node = if style["flexDirection"] == "column" {
        column()
    } else {
        row()
    };
    let layout = &mut node.layout;
    layout.grow = number("flexGrow").unwrap_or(0.0);
    layout.shrink = number("flexShrink").unwrap_or(1.0);
    layout.basis = number("flexBasis");
    layout.wrap = style["flexWrap"].is_string();
    layout.column_gap = number("columnGap").unwrap_or(0.0);
    layout.width = number("width");
    layout.height = number("height");
    layout.min_height = number("minHeight");
    layout.margin_top = number("marginTop").unwrap_or(0.0);
    layout.margin_bottom = number("marginBottom").unwrap_or(0.0);
    layout.margin_left = number("marginLeft").unwrap_or(0.0);
    layout.margin_right = number("marginRight").unwrap_or(0.0);
    layout.padding_x = number("paddingX").unwrap_or(0.0);
    layout.border = match style["borderStyle"].as_str() {
        Some("round") => Border::Round,
        Some(_) => Border::Top,
        None => Border::None,
    };
    node.border_color = color(&style["borderColor"]);
    node.background = color(&style["backgroundColor"]);
    node.clip = style["overflowY"].is_string();
    node.children(
        value["children"]
            .as_array()
            .expect("children")
            .iter()
            .map(node_of),
    )
}

fn node_of(value: &Value) -> Node {
    if value["type"] == "box" {
        box_node(value).into()
    } else {
        text_node(value).into()
    }
}

fn level(value: &Value) -> Level {
    match value.as_u64() {
        Some(0) => Level::None,
        Some(1) => Level::Basic,
        Some(2) => Level::Ansi256,
        _ => Level::TrueColor,
    }
}

#[test]
fn random_trees_look_like_ink() {
    let path = std::env::var("INK_TREES").unwrap_or_else(|_| {
        concat!(env!("CARGO_MANIFEST_DIR"), "/tests/golden/ink_trees.json").into()
    });
    let recorded = std::fs::read_to_string(path).expect("golden");
    let cases: Vec<Value> = serde_json::from_str(&recorded).expect("cases");
    let mut failed = Vec::new();
    for (index, case) in cases.iter().enumerate() {
        let columns = case["columns"].as_u64().expect("columns") as usize;
        let frame = draw(node_of(&case["tree"]), columns, level(&case["level"]));
        let output = frame.lines().join("\n");
        if output != case["output"].as_str().expect("output") {
            failed.push((index, output));
        }
    }
    if let Ok(path) = std::env::var("INK_FAILED") {
        let indexes: Vec<String> = failed.iter().map(|(index, _)| index.to_string()).collect();
        std::fs::write(path, indexes.join(" ")).expect("write");
    }
    if let Some((index, output)) = failed
        .iter()
        .min_by_key(|(index, _)| cases[*index]["tree"].to_string().len())
    {
        let case = &cases[*index];
        panic!(
            "{} of {} trees differ; case {index} at {} columns: {}\n--- ink\n{:?}\n--- here\n{output:?}",
            failed.len(),
            cases.len(),
            case["columns"],
            case["tree"],
            case["output"].as_str().unwrap_or_default()
        );
    }
}
