//! Compiled patterns and small matching helpers.

use std::sync::LazyLock;

use fancy_regex::{Regex, RegexBuilder};

use super::rules;

/// Why text is shown without formatting.
#[derive(Debug)]
pub enum Failure {
    #[expect(dead_code, reason = "shown in debug output")]
    Pattern(Box<fancy_regex::Error>),
    /// Too many nested blocks.
    Depth,
    /// No rule matches the rest of the text.
    Stuck,
}

impl From<fancy_regex::Error> for Failure {
    fn from(error: fancy_regex::Error) -> Self {
        Self::Pattern(Box::new(error))
    }
}

pub type Captures<'t> = fancy_regex::Captures<'t, str>;
pub type Result<T> = std::result::Result<T, Failure>;

pub struct Pattern(LazyLock<fancy_regex::Result<Regex>>);

/// Text longer than this many steps is shown unformatted instead of hanging.
const STEPS: usize = 20_000_000;

macro_rules! pattern {
    ($source:expr) => {
        Pattern(LazyLock::new(|| {
            RegexBuilder::new($source).backtrack_limit(STEPS).build()
        }))
    };
}

impl Pattern {
    fn regex(&self) -> Result<&Regex> {
        self.0
            .as_ref()
            .map_err(|error| Failure::from(error.clone()))
    }

    pub fn captures<'t>(&self, text: &'t str) -> Result<Option<Captures<'t>>> {
        Ok(self.regex()?.captures(text)?)
    }

    pub fn captures_at<'t>(&self, text: &'t str, start: usize) -> Result<Option<Captures<'t>>> {
        Ok(self.regex()?.captures_from_pos(text, start)?)
    }

    pub fn is_match(&self, text: &str) -> Result<bool> {
        Ok(self.regex()?.is_match(text)?)
    }

    pub fn matched<'t>(&self, text: &'t str) -> Result<Option<&'t str>> {
        Ok(self.regex()?.find(text)?.map(|found| found.as_str()))
    }
}

/// Group `index`, or an empty string when it did not take part.
pub fn group<'t>(captures: &Captures<'t>, index: usize) -> &'t str {
    captures.get(index).map_or("", |found| found.as_str())
}

pub struct Rules {
    pub newline: Pattern,
    pub code: Pattern,
    pub fences: Pattern,
    pub heading: Pattern,
    pub hr: Pattern,
    pub blockquote: Pattern,
    pub list: Pattern,
    pub html: Pattern,
    pub def: Pattern,
    pub table: Pattern,
    pub lheading: Pattern,
    pub paragraph: Pattern,
    pub block_text: Pattern,
    pub escape: Pattern,
    pub tag: Pattern,
    pub link: Pattern,
    pub reflink: Pattern,
    pub nolink: Pattern,
    pub reflink_search: Pattern,
    pub any_punctuation: Pattern,
    pub block_skip: Pattern,
    pub em_strong_left: Pattern,
    pub em_strong_right_star: Pattern,
    pub em_strong_right_underscore: Pattern,
    pub codespan: Pattern,
    pub br: Pattern,
    pub del: Pattern,
    pub autolink: Pattern,
    pub url: Pattern,
    pub backpedal: Pattern,
    pub inline_text: Pattern,
}

pub static RULES: Rules = Rules {
    newline: pattern!(rules::BLOCK_NEWLINE),
    code: pattern!(rules::BLOCK_CODE),
    fences: pattern!(rules::BLOCK_FENCES),
    heading: pattern!(rules::BLOCK_HEADING),
    hr: pattern!(rules::BLOCK_HR),
    blockquote: pattern!(rules::BLOCK_BLOCKQUOTE),
    list: pattern!(rules::BLOCK_LIST),
    html: pattern!(rules::BLOCK_HTML),
    def: pattern!(rules::BLOCK_DEF),
    table: pattern!(rules::BLOCK_TABLE),
    lheading: pattern!(rules::BLOCK_LHEADING),
    paragraph: pattern!(rules::BLOCK_PARAGRAPH),
    block_text: pattern!(rules::BLOCK_TEXT),
    escape: pattern!(rules::INLINE_ESCAPE),
    tag: pattern!(rules::INLINE_TAG),
    link: pattern!(rules::INLINE_LINK),
    reflink: pattern!(rules::INLINE_REFLINK),
    nolink: pattern!(rules::INLINE_NOLINK),
    reflink_search: pattern!(rules::INLINE_REFLINK_SEARCH),
    any_punctuation: pattern!(rules::INLINE_ANY_PUNCTUATION),
    block_skip: pattern!(rules::INLINE_BLOCK_SKIP),
    em_strong_left: pattern!(rules::INLINE_EM_STRONG_L_DELIM),
    em_strong_right_star: pattern!(rules::INLINE_EM_STRONG_R_DELIM_AST),
    em_strong_right_underscore: pattern!(rules::INLINE_EM_STRONG_R_DELIM_UND),
    codespan: pattern!(rules::INLINE_CODE),
    br: pattern!(rules::INLINE_BR),
    del: pattern!(rules::INLINE_DEL),
    autolink: pattern!(rules::INLINE_AUTOLINK),
    url: pattern!(rules::INLINE_URL),
    backpedal: pattern!(rules::INLINE_BACKPEDAL),
    inline_text: pattern!(rules::INLINE_TEXT),
};

/// A pattern without look-around, for text that is already parsed.
pub struct Plain(LazyLock<Option<regex::Regex>>);

macro_rules! plain {
    ($source:expr) => {
        Plain(LazyLock::new(|| regex::Regex::new($source).ok()))
    };
}

impl Plain {
    /// Replace every match; `$1` stands for a group.
    pub fn replace(&self, text: &str, with: &str) -> String {
        match &*self.0 {
            Some(regex) => regex.replace_all(text, with).into_owned(),
            None => text.into(),
        }
    }

    pub fn remove(&self, text: &str) -> String {
        self.replace(text, "")
    }

    /// Replace every match by what `with` makes of its first group.
    pub fn replace_with(&self, text: &str, with: impl Fn(&str) -> Option<String>) -> String {
        let Some(regex) = &*self.0 else {
            return text.into();
        };
        let replace = |found: &regex::Captures<'_>| {
            let name = found.get(1).map_or("", |name| name.as_str());
            with(name).unwrap_or_else(|| found[0].into())
        };
        regex.replace_all(text, replace).into_owned()
    }

    pub fn all<'t>(&self, text: &'t str) -> Vec<&'t str> {
        self.ranges(text).map(|range| &text[range]).collect()
    }

    pub fn ranges(&self, text: &str) -> impl Iterator<Item = std::ops::Range<usize>> {
        let found = self.0.iter().flat_map(|regex| regex.find_iter(text));
        found.map(|found| found.range())
    }
}

pub struct TextRules {
    /// Any escape sequence.
    pub escape: Plain,
    /// Escape sequences and emoji by the table library's older rules.
    pub cell_escape: Plain,
    pub cell_emoji: Plain,
    pub cell_style: Plain,
    /// A style in wrapped text.
    pub style: Plain,
    pub emoji_name: Plain,
    /// A list item at the end of the line before it.
    pub joined_item: Plain,
}

pub static TEXT: TextRules = TextRules {
    escape: plain!(rules::TEXT_ESCAPE),
    cell_escape: plain!(rules::TEXT_CELL_ESCAPE),
    cell_emoji: plain!(rules::TEXT_CELL_EMOJI),
    cell_style: plain!(r"\x1b\[(?:[0-9]*;){0,5}[0-9]*m"),
    style: plain!(r"\x1b\[[0-9]{1,3}(?:;[0-9]{1,3})*m"),
    emoji_name: plain!(r":([A-Za-z0-9_+-]+?):"),
    joined_item: plain!(rules::TEXT_JOINED_ITEM),
};
