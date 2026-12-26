//! A small element tree over nmap XML, with the errors of Python's expat parser
//! for documents that end early or close the wrong tag.

use quantum_agent_harness::prelude::Fail;
use quick_xml::events::attributes::AttrError;
use quick_xml::events::{BytesStart, Event};
use quick_xml::{Reader, XmlVersion};

use crate::python_tool::python_error;

pub(super) const PARSE_ERROR: &str = "ParseError";

#[derive(Default)]
pub(super) struct Element {
    name: String,
    attributes: Vec<(String, String)>,
    /// Text before the first child.
    pub text: String,
    children: Vec<Element>,
}

impl Element {
    pub(super) fn attribute(&self, name: &str) -> Option<&str> {
        let found = self.attributes.iter().find(|(key, _)| key == name);
        found.map(|(_, value)| value.as_str())
    }

    /// Children reached by a path of tag names, in document order.
    pub(super) fn all(&self, path: &[&str]) -> Vec<&Element> {
        let mut found = vec![self];
        for name in path {
            found = found
                .iter()
                .flat_map(|element| &element.children)
                .filter(|child| child.name == *name)
                .collect();
        }
        found
    }

    pub(super) fn first(&self, path: &[&str]) -> Option<&Element> {
        self.all(path).into_iter().next()
    }
}

struct Tree<'a> {
    text: &'a str,
    open: Vec<Element>,
    root: Option<Element>,
}

impl Tree<'_> {
    fn error(&self, reason: &str, offset: usize) -> Fail {
        let mut offset = offset.min(self.text.len());
        while !self.text.is_char_boundary(offset) {
            offset -= 1;
        }
        let before = &self.text[..offset];
        let line = before.matches('\n').count() + 1;
        let column = before.rsplit('\n').next().unwrap_or("").chars().count();
        python_error(
            PARSE_ERROR,
            format!("{reason}: line {line}, column {column}"),
        )
    }

    fn malformed(&self, offset: usize) -> Fail {
        self.error("not well-formed (invalid token)", offset)
    }

    /// Expat points behind the name of a reference that never ends.
    fn unreadable(&self, offset: usize) -> Fail {
        let reference = self
            .text
            .get(offset..)
            .and_then(|rest| rest.strip_prefix('&'));
        let name = reference.map_or(0, |rest| {
            let end = rest.find(|ch: char| !ch.is_alphanumeric() && !"#._-:".contains(ch));
            end.unwrap_or(rest.len()) + 1
        });
        self.malformed(offset + name)
    }

    /// Text before the root: expat reads it as a name first.
    fn stray_text(&self, offset: usize) -> Fail {
        let rest = self.text.get(offset..).unwrap_or("");
        let is_name = |ch: char| ch.is_alphanumeric() || "_:-.".contains(ch);
        let name = rest.find(|ch| !is_name(ch)).unwrap_or(rest.len());
        let starts = rest.starts_with(|ch: char| ch.is_alphabetic() || "_:".contains(ch));
        match rest[name..].chars().next() {
            _ if !starts => self.malformed(offset),
            Some(next) if !next.is_whitespace() => self.malformed(offset + name),
            _ => self.error("syntax error", offset),
        }
    }

    fn element(&self, start: &BytesStart, offset: usize) -> Result<Element, Fail> {
        let mut element = Element {
            name: start.name().as_ref().to_owned(),
            ..Element::default()
        };
        for attribute in start.attributes() {
            let attribute = attribute.map_err(|error| match error {
                AttrError::Duplicated(at, _) => self.error("duplicate attribute", offset + 1 + at),
                AttrError::ExpectedEq(at)
                | AttrError::ExpectedValue(at)
                | AttrError::UnquotedValue(at)
                | AttrError::ExpectedQuote(at, _) => self.malformed(offset + 1 + at),
            })?;
            let value = attribute
                .normalized_value(XmlVersion::default())
                .map_err(|_| self.malformed(offset))?;
            let name = attribute.key.as_ref().to_owned();
            element.attributes.push((name, value.into_owned()));
        }
        Ok(element)
    }

    fn open(&mut self, element: Element, offset: usize) -> Result<(), Fail> {
        if self.open.is_empty() && self.root.is_some() {
            return Err(self.error("junk after document element", offset));
        }
        self.open.push(element);
        Ok(())
    }

    fn close(&mut self) {
        let Some(element) = self.open.pop() else {
            return;
        };
        match self.open.last_mut() {
            Some(parent) => parent.children.push(element),
            None => self.root = Some(element),
        }
    }

    fn text(&mut self, text: &str, offset: usize) -> Result<(), Fail> {
        let offset = offset + (text.len() - text.trim_start().len());
        match self.open.last_mut() {
            Some(element) if element.children.is_empty() => element.text.push_str(text),
            Some(_) => {}
            None if text.trim().is_empty() => {}
            None if self.root.is_some() => {
                return Err(self.error("junk after document element", offset));
            }
            None => return Err(self.stray_text(offset)),
        }
        Ok(())
    }

    /// Adds one event; false at the end of the document.
    fn event(&mut self, event: Event, offset: usize) -> Result<bool, Fail> {
        match event {
            Event::Start(start) => self.open(self.element(&start, offset)?, offset)?,
            Event::Empty(start) => {
                self.open(self.element(&start, offset)?, offset)?;
                self.close();
            }
            Event::End(end) => {
                let expected = self.open.last().map(|element| element.name.as_str());
                if expected != Some(end.name().as_ref()) {
                    return Err(self.error("mismatched tag", offset + 2));
                }
                self.close();
            }
            Event::Text(text) => self.text(text.as_ref(), offset)?,
            Event::CData(text) => self.text(text.as_ref(), offset)?,
            Event::GeneralRef(reference) => {
                let name = format!("&{};", reference.as_ref());
                let text = quick_xml::escape::unescape(&name)
                    .map_err(|_| self.error("undefined entity", offset))?;
                self.text(&text, offset)?;
            }
            Event::DocType(declaration) => {
                // defusedxml refuses entity declarations but allows a plain DTD.
                if let Some((_, entity)) = declaration.as_ref().split_once("<!ENTITY") {
                    let name = entity.split_whitespace().find(|word| *word != "%");
                    let message = format!(
                        "EntitiesForbidden(name='{}', system_id=None, public_id=None)",
                        name.unwrap_or("")
                    );
                    return Err(python_error("EntitiesForbidden", message));
                }
            }
            Event::Eof => return Ok(false),
            _ => {}
        }
        Ok(true)
    }
}

/// Parses a UTF-8 document. An invalid byte counts only once expat reaches it.
pub(super) fn parse(document: &[u8]) -> Result<Element, Fail> {
    let end = match std::str::from_utf8(document) {
        Ok(text) => return parse_text(text),
        Err(error) => error.valid_up_to(),
    };
    let before = String::from_utf8_lossy(&document[..end]);
    // A mistake ahead of the byte reads the same with and without the rest.
    let alone = parse_text(&before).map(|_| ());
    let whole = parse_text(&String::from_utf8_lossy(document)).map(|_| ());
    match (alone, whole) {
        (Err(Fail::Py(_, first)), Err(Fail::Py(kind, second))) if first == second => {
            Err(Fail::Py(kind, second))
        }
        _ => {
            let tree = Tree {
                text: &before,
                open: Vec::new(),
                root: None,
            };
            Err(tree.malformed(end))
        }
    }
}

fn parse_text(text: &str) -> Result<Element, Fail> {
    let mut reader = Reader::from_str(text);
    reader.config_mut().check_end_names = false;
    let mut tree = Tree {
        text,
        open: Vec::new(),
        root: None,
    };
    loop {
        let offset = reader.buffer_position() as usize;
        let event = reader
            .read_event()
            .map_err(|_| tree.unreadable(reader.error_position() as usize))?;
        if !tree.event(event, offset)? {
            break;
        }
    }
    match tree.root.take() {
        Some(root) if tree.open.is_empty() => Ok(root),
        _ => Err(tree.error("no element found", text.len())),
    }
}
