//! The block-style output of PyYAML 6.0.3's `yaml.dump(value, sort_keys=False,
//! allow_unicode=True)` with indented sequences.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::LazyLock;

use regex::Regex;
use serde_json::Value;

use super::node::{Fields, Node};

const WIDTH: usize = 80;
/// Longest key, less the length of its `!!str` tag, that needs no `? ` marker.
const SIMPLE_KEY: usize = 128 - "!!str".len();

/// Plain text that YAML 1.1 reads as something other than a string.
static NOT_TEXT: LazyLock<Regex> = LazyLock::new(|| {
    let patterns = [
        "yes|Yes|YES|no|No|NO|true|True|TRUE|false|False|FALSE|on|On|ON|off|Off|OFF",
        r"[-+]?(?:[0-9][0-9_]*)\.[0-9_]*(?:[eE][-+][0-9]+)?",
        r"\.[0-9][0-9_]*(?:[eE][-+][0-9]+)?",
        r"[-+]?[0-9][0-9_]*(?::[0-5]?[0-9])+\.[0-9_]*",
        r"[-+]?\.(?:inf|Inf|INF)|\.(?:nan|NaN|NAN)",
        "[-+]?0b[0-1_]+|[-+]?0[0-7_]+|[-+]?(?:0|[1-9][0-9_]*)",
        "[-+]?0x[0-9a-fA-F_]+|[-+]?[1-9][0-9_]*(?::[0-5]?[0-9])+",
        "<<|=|~|null|Null|NULL|",
        "[0-9][0-9][0-9][0-9]-[0-9][0-9]-[0-9][0-9]",
        r"[0-9][0-9][0-9][0-9]-[0-9][0-9]?-[0-9][0-9]?(?:[Tt]|[ \t]+)[0-9][0-9]?:[0-9][0-9]:[0-9][0-9](?:\.[0-9]*)?(?:[ \t]*(?:Z|[-+][0-9][0-9]?(?::[0-9][0-9])?))?",
    ];
    Regex::new(&format!("^(?:{})$", patterns.join("|"))).expect("fixed pattern")
});

fn is_break(ch: char) -> bool {
    matches!(ch, '\n' | '\u{85}' | '\u{2028}' | '\u{2029}')
}

fn is_separator(ch: Option<&char>) -> bool {
    ch.is_none_or(|ch| is_break(*ch) || matches!(ch, '\0' | ' ' | '\t' | '\r'))
}

/// Whether PyYAML writes `ch` as itself when it analyzes a scalar.
fn is_plain_character(ch: char) -> bool {
    matches!(ch, '\n' | ' '..='~' | '\u{85}' | '\u{a0}'..='\u{fffd}' | '\u{10000}'..='\u{10fffe}')
        && ch != '\u{feff}'
}

/// Which styles can hold a string.
struct Analysis {
    multiline: bool,
    plain: bool,
    single_quoted: bool,
}

/// Whether `text` holds a character sequence with a meaning in block YAML.
fn has_indicator(text: &[char]) -> bool {
    let starts = |prefix: [char; 3]| text.starts_with(&prefix);
    if starts(['-'; 3]) || starts(['.'; 3]) {
        return true;
    }
    text.iter().enumerate().any(|(index, ch)| {
        let ends_word = is_separator(text.get(index + 1));
        if index == 0 {
            "#,[]{}&*!|>'\"%@`".contains(*ch) || ("?:-".contains(*ch) && ends_word)
        } else {
            (*ch == ':' && ends_word) || (*ch == '#' && is_separator(text.get(index - 1)))
        }
    })
}

fn analyze(text: &[char]) -> Analysis {
    let edge = |ch: Option<&char>| ch.is_some_and(|ch| *ch == ' ' || is_break(*ch));
    let follows = |first: fn(char) -> bool, second: fn(char) -> bool| {
        text.windows(2)
            .any(|pair| first(pair[0]) && second(pair[1]))
    };
    let is_space = |ch| ch == ' ';
    let multiline = text.iter().any(|ch| is_break(*ch));
    let escaped = !text.iter().all(|ch| is_plain_character(*ch));
    let single_quoted = !escaped && !follows(is_break, is_space) && !follows(is_space, is_break);
    Analysis {
        multiline,
        plain: single_quoted
            && !multiline
            && !edge(text.first())
            && !edge(text.last())
            && !has_indicator(text),
        single_quoted,
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Style {
    Plain,
    Single,
    Double,
}

/// The position flags of PyYAML's `Emitter`.
#[derive(Default)]
struct Emitter {
    out: String,
    column: usize,
    /// The last character was white space.
    whitespace: bool,
    /// The line holds only indentation and `-`, `?` or `:` markers.
    indention: bool,
    anchors: Anchors,
}

/// Names for the lists and maps that occur more than once.
#[derive(Default)]
struct Anchors {
    names: HashMap<usize, Option<String>>,
    written: HashSet<usize>,
    count: usize,
}

fn identity(node: &Node) -> Option<usize> {
    match node {
        Node::Scalar(_) => None,
        Node::List(items) => Some(Rc::as_ptr(items) as usize),
        Node::Map(fields) => Some(Rc::as_ptr(fields) as usize),
    }
}

impl Anchors {
    fn collect(&mut self, node: &Node) {
        let Some(id) = identity(node) else {
            return;
        };
        if let Some(name) = self.names.get_mut(&id) {
            if name.is_none() {
                self.count += 1;
                *name = Some(format!("id{:03}", self.count));
            }
            return;
        }
        self.names.insert(id, None);
        match node {
            Node::Scalar(_) => {}
            Node::List(items) => items.iter().for_each(|item| self.collect(item)),
            Node::Map(fields) => fields.values().for_each(|item| self.collect(item)),
        }
    }

    /// The `&name` of a first use or the `*name` of a later one.
    fn mark(&mut self, node: &Node) -> Option<(String, bool)> {
        let id = identity(node)?;
        let name = self.names.get(&id)?.clone()?;
        let again = !self.written.insert(id);
        let sigil = if again { '*' } else { '&' };
        Some((format!("{sigil}{name}"), again))
    }
}

impl Emitter {
    fn write(&mut self, text: &str) {
        self.out.push_str(text);
        self.column += text.chars().count();
    }

    fn write_chars(&mut self, text: &[char]) {
        self.out.extend(text);
        self.column += text.len();
    }

    fn indicator(&mut self, text: &str, spaced: bool) {
        if spaced && !self.whitespace {
            self.write(" ");
        }
        self.write(text);
        self.whitespace = false;
        self.indention = false;
    }

    /// A `-`, `?` or `:` marker that lets a collection begin on its line.
    fn marker(&mut self, text: &str) {
        let indention = self.indention;
        self.indicator(text, true);
        self.indention = indention;
    }

    fn line_break(&mut self, ch: char) {
        self.out.push(ch);
        self.whitespace = true;
        self.indention = true;
        self.column = 0;
    }

    fn indent(&mut self, indent: usize) {
        if !self.indention || self.column > indent || (self.column == indent && !self.whitespace) {
            self.line_break('\n');
        }
        if self.column < indent {
            self.whitespace = true;
            self.write(&" ".repeat(indent - self.column));
        }
    }

    /// Writes `node`, whose nested collections are indented by `indent`.
    fn node(&mut self, node: &Node, indent: usize) {
        if let Some((mark, again)) = self.anchors.mark(node) {
            self.indicator(&mark, true);
            if again {
                return;
            }
        }
        match node {
            Node::Scalar(value) => self.scalar(value, indent),
            Node::List(items) if items.is_empty() => self.indicator("[]", true),
            Node::Map(fields) if fields.is_empty() => self.indicator("{}", true),
            Node::List(items) => {
                for item in items.iter() {
                    self.indent(indent);
                    self.marker("-");
                    self.node(item, indent + 2);
                }
            }
            Node::Map(fields) => self.map(fields, indent),
        }
    }

    fn map(&mut self, fields: &Fields, indent: usize) {
        for (name, item) in fields {
            self.indent(indent);
            let key: Vec<char> = name.chars().collect();
            let simple =
                !key.is_empty() && key.len() < SIMPLE_KEY && !key.iter().any(|ch| is_break(*ch));
            if simple {
                self.string(&key, None);
                self.indicator(":", false);
            } else {
                self.marker("?");
                self.string(&key, Some(indent + 2));
                self.indent(indent);
                self.marker(":");
            }
            self.node(item, indent + 2);
        }
    }

    fn scalar(&mut self, value: &Value, indent: usize) {
        let text = match value {
            Value::String(text) => {
                let text: Vec<char> = text.chars().collect();
                return self.string(&text, Some(indent));
            }
            Value::Number(number) => float_text(&number.to_string()),
            other => other.to_string(),
        };
        self.indicator(&text, true);
    }

    /// Writes a string, folded to lines at `fold` unless it is a simple key.
    fn string(&mut self, text: &[char], fold: Option<usize>) {
        let found = analyze(text);
        let not_text = NOT_TEXT.is_match(&text.iter().collect::<String>());
        let style = if found.plain && !not_text {
            Style::Plain
        } else if found.single_quoted && (fold.is_some() || !found.multiline) {
            Style::Single
        } else {
            Style::Double
        };
        match style {
            Style::Double => self.double_quoted(text, fold),
            Style::Plain => {
                self.indicator("", true);
                self.words(text, fold, false);
            }
            Style::Single => {
                self.indicator("'", true);
                self.words(text, fold, true);
                self.indicator("'", false);
            }
        }
    }

    /// Writes runs of spaces, line breaks and other characters.
    fn words(&mut self, text: &[char], fold: Option<usize>, quoted: bool) {
        let class = |ch: &char| (*ch == ' ', is_break(*ch));
        let mut at = 0;
        for run in text.chunk_by(|a, b| class(a) == class(b)) {
            let end = at + run.len();
            let inside = !quoted || (at != 0 && end != text.len());
            match fold {
                Some(indent) if run == [' '] && self.column > WIDTH && inside => {
                    self.fold(indent);
                }
                Some(indent) if is_break(run[0]) => {
                    if run[0] == '\n' {
                        self.line_break('\n');
                    }
                    run.iter().for_each(|ch| self.line_break(*ch));
                    self.fold(indent);
                }
                _ if quoted => {
                    let escaped = run.iter().collect::<String>().replace('\'', "''");
                    self.write(&escaped);
                }
                _ => self.write_chars(run),
            }
            at = end;
        }
    }

    fn fold(&mut self, indent: usize) {
        self.indent(indent);
        self.whitespace = false;
        self.indention = false;
    }

    fn double_quoted(&mut self, text: &[char], fold: Option<usize>) {
        self.indicator("\"", true);
        let mut start = 0;
        for (end, ch) in text.iter().enumerate() {
            let escape = double_quoted_escape(*ch);
            if let Some(escape) = &escape {
                self.write_chars(&text[start..end]);
                self.write(escape);
                start = end + 1;
            }
            let Some(indent) = fold else {
                continue;
            };
            let may_break = end > 0 && end + 1 < text.len() && (*ch == ' ' || start >= end);
            if may_break && self.column + end > WIDTH + start {
                if start < end {
                    self.write_chars(&text[start..end]);
                    start = end;
                }
                self.write("\\");
                self.fold(indent);
                if text[start] == ' ' {
                    self.write("\\");
                }
            }
        }
        self.write_chars(&text[start..]);
        self.indicator("\"", false);
    }
}

fn double_quoted_escape(ch: char) -> Option<String> {
    let name = match ch {
        '\0' => '0',
        '\u{7}' => 'a',
        '\u{8}' => 'b',
        '\t' => 't',
        '\n' => 'n',
        '\u{b}' => 'v',
        '\u{c}' => 'f',
        '\r' => 'r',
        '\u{1b}' => 'e',
        '"' => '"',
        '\\' => '\\',
        '\u{85}' => 'N',
        '\u{2028}' => 'L',
        '\u{2029}' => 'P',
        ' '..='~' => return None,
        '\u{a0}'..='\u{fffd}' if ch != '\u{feff}' => return None,
        _ => {
            return Some(match u32::from(ch) {
                code @ 0..=0xff => format!("\\x{code:02X}"),
                code @ 0x100..=0xffff => format!("\\u{code:04X}"),
                code => format!("\\U{code:08X}"),
            });
        }
    };
    Some(format!("\\{name}"))
}

/// Adds the fraction that YAML 1.1 floats need before an exponent.
fn float_text(number: &str) -> String {
    if number.contains('.') {
        return number.to_owned();
    }
    number.replacen('e', ".0e", 1)
}

pub(super) fn dump(fields: Fields) -> String {
    let root = Node::map(fields);
    let mut emitter = Emitter {
        whitespace: true,
        indention: true,
        ..Emitter::default()
    };
    emitter.anchors.collect(&root);
    emitter.node(&root, 0);
    emitter.indent(0);
    emitter.out
}
