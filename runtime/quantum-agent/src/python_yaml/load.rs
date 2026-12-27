//! `yaml.safe_load`, on the events of a YAML 1.2 parser.

use std::borrow::Cow;
use std::collections::HashMap;

use granit_parser::{Event, Parser, ScalarStyle, StrInput, Tag};
use serde_json::Value;

use super::node::{Fields, Key, Node};
use super::resolve::resolve;

/// The value of the only document in `text`, or why it cannot be read.
pub(crate) fn load(text: &str) -> Result<Node, String> {
    if let Some(ch) = text.chars().find(|ch| !is_printable(*ch)) {
        let code = u32::from(ch);
        return Err(format!("unacceptable character #x{code:04x}"));
    }
    let tabs = text.chars().enumerate().filter(|(_, ch)| *ch == '\t');
    let mut loader = Loader {
        events: Parser::new_from_str(text),
        anchors: HashMap::new(),
        tabs: tabs.map(|(at, _)| at).collect(),
    };
    let document = loader.document()?;
    if !loader.tabs.is_empty() {
        return Err("found character '\\t' that cannot start any token".into());
    }
    Ok(document)
}

fn is_printable(ch: char) -> bool {
    matches!(ch, '\t' | '\n' | '\r' | ' '..='~' | '\u{85}' | '\u{a0}'..='\u{fffd}' | '\u{10000}'..)
}

struct Loader<'a> {
    events: Parser<'a, StrInput<'a>>,
    /// Finished nodes, or nothing for the lists and maps still being read.
    anchors: HashMap<usize, Option<Node>>,
    /// The tabs outside quotes, blocks of text and comments, which YAML 1.1 refuses.
    tabs: Vec<usize>,
}

/// Whether the text of `event` may hold tabs.
fn may_hold_tabs(event: &Event<'_>) -> bool {
    match event {
        Event::Comment(..) => true,
        Event::Scalar(_, style, ..) => *style != ScalarStyle::Plain,
        _ => false,
    }
}

type Tagged<'a> = Option<Cow<'a, Tag>>;

/// The core tag of a scalar, list or map; only the ones listed are supported.
fn check_tag(tag: &Tagged<'_>, allowed: &str) -> Result<(), String> {
    match tag.as_deref().map(ToString::to_string) {
        Some(tag) if tag != "!" && tag != format!("tag:yaml.org,2002:{allowed}") => Err(format!(
            "could not determine a constructor for the tag '{tag}'"
        )),
        _ => Ok(()),
    }
}

fn scalar(text: &str, style: ScalarStyle, tag: &Tagged<'_>) -> Result<Node, String> {
    let open = tag.as_deref().is_none_or(|tag| tag.to_string() == "!");
    if open && style == ScalarStyle::Plain {
        return resolve(text);
    }
    check_tag(tag, "str")?;
    Ok(Node::text(text))
}

fn key(node: Node) -> Result<Key, String> {
    let text = match &node {
        Node::Scalar(Value::String(text)) => return Ok(Key::Text(text.clone())),
        Node::Scalar(value) => crate::python_value::text(value),
        Node::Plain { yaml, .. } => yaml.clone(),
        Node::List(_) | Node::Map(_) => return Err("found unhashable key".into()),
    };
    let yaml = match node {
        Node::Scalar(value) => value.to_string(),
        _ => text.clone(),
    };
    Ok(Key::Other { yaml, text })
}

/// The maps that a `<<` key names, with the first one last so that it wins.
fn merged_maps(value: &Node) -> Result<Vec<&Fields>, String> {
    let refused = |node: &Node| {
        let found = node.type_name();
        format!("expected a mapping or list of mappings for merging, but found {found}")
    };
    match value {
        Node::Map(fields) => Ok(vec![fields]),
        Node::List(items) => {
            let maps = items.iter().rev();
            let maps = maps.map(|item| match item {
                Node::Map(fields) => Ok(fields.as_ref()),
                other => Err(refused(other)),
            });
            maps.collect()
        }
        other => Err(refused(other)),
    }
}

impl<'a> Loader<'a> {
    fn next(&mut self) -> Result<Event<'a>, String> {
        loop {
            let (event, span) = match self.events.next() {
                Some(Ok(found)) => found,
                Some(Err(error)) => return Err(error.to_string()),
                None => return Ok(Event::StreamEnd),
            };
            if may_hold_tabs(&event) {
                let inside = span.start.index()..span.end.index();
                self.tabs.retain(|tab| !inside.contains(tab));
            }
            if !matches!(event, Event::Comment(..)) {
                return Ok(event);
            }
        }
    }

    fn document(&mut self) -> Result<Node, String> {
        let mut result = None;
        loop {
            match self.next()? {
                Event::StreamStart | Event::DocumentEnd => {}
                Event::StreamEnd => return Ok(result.unwrap_or(Node::Scalar(Value::Null))),
                Event::DocumentStart(..) if result.is_some() => {
                    return Err("expected a single document in the stream".into());
                }
                Event::DocumentStart(..) => {
                    let event = self.next()?;
                    result = Some(self.node(event)?);
                }
                event => return Err(format!("unexpected {event:?}")),
            }
        }
    }

    fn node(&mut self, event: Event<'a>) -> Result<Node, String> {
        let (anchor, node) = match event {
            Event::Alias(anchor) => {
                let found = self.anchors.get(&anchor).cloned().flatten();
                return found.ok_or_else(|| "found an alias inside its own value".into());
            }
            Event::Scalar(text, style, anchor, tag) => (anchor, scalar(&text, style, &tag)?),
            Event::SequenceStart(_, anchor, tag) => {
                check_tag(&tag, "seq")?;
                self.anchors.insert(anchor, None);
                (anchor, self.list()?)
            }
            Event::MappingStart(_, anchor, tag) => {
                check_tag(&tag, "map")?;
                self.anchors.insert(anchor, None);
                (anchor, self.map()?)
            }
            event => return Err(format!("unexpected {event:?}")),
        };
        self.anchors.insert(anchor, Some(node.clone()));
        Ok(node)
    }

    fn list(&mut self) -> Result<Node, String> {
        let mut items = Vec::new();
        loop {
            match self.next()? {
                Event::SequenceEnd => return Ok(Node::list(items)),
                event => items.push(self.node(event)?),
            }
        }
    }

    /// Reads a map. Merged fields come first, and the last of equal keys wins.
    fn map(&mut self) -> Result<Node, String> {
        let mut merged = Fields::new();
        let mut own = Vec::new();
        loop {
            let event = self.next()?;
            let special = match &event {
                Event::MappingEnd => {
                    merged.extend(own);
                    return Ok(Node::map(merged));
                }
                Event::Scalar(text, ScalarStyle::Plain, _, None) => text.clone().into_owned(),
                _ => String::new(),
            };
            let name = match special.as_str() {
                "<<" => None,
                "=" => Some("=".into()),
                _ => Some(key(self.node(event)?)?),
            };
            let value = self.next()?;
            let value = self.node(value)?;
            match name {
                Some(name) => own.push((name, value)),
                None => {
                    for fields in merged_maps(&value)? {
                        let fields = fields.iter();
                        merged.extend(fields.map(|(key, item)| (key.clone(), item.clone())));
                    }
                }
            }
        }
    }
}
