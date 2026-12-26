//! Word boundaries, including languages written without spaces.

use std::sync::LazyLock;

use icu_segmenter::options::WordBreakInvariantOptions;
use icu_segmenter::{WordSegmenter, WordSegmenterBorrowed};
use regex::Regex;

type Pattern = LazyLock<Option<Regex>>;

/// Words inside a segment. Hangul is kept apart from other scripts, as Node's
/// segmenter does.
static PARTS: Pattern = LazyLock::new(|| Regex::new(r"[가-힣]+|[\p{L}\p{M}\p{N}--가-힣]+").ok());
/// A segment without any of these is punctuation, even with combining marks.
static WORD: Pattern = LazyLock::new(|| Regex::new(r"[\p{L}\p{Nd}\p{Nl}]").ok());

thread_local! {
    static SEGMENTER: WordSegmenterBorrowed<'static> =
        WordSegmenter::new_dictionary(WordBreakInvariantOptions::default());
}

/// Start and end of every word; punctuation inside a segment separates words.
fn word_ranges(text: &str) -> Vec<(usize, usize)> {
    let (Some(parts), Some(word)) = (PARTS.as_ref(), WORD.as_ref()) else {
        return Vec::new();
    };
    let ends: Vec<usize> = SEGMENTER.with(|segmenter| segmenter.segment_str(text).collect());
    let segments = ends.windows(2).map(|ends| (ends[0], ends[1]));
    let words = segments.filter(|(start, end)| word.is_match(&text[*start..*end]));
    words
        .flat_map(|(start, end)| {
            let parts = parts.find_iter(&text[start..end]);
            parts.map(move |part| (start + part.start(), start + part.end()))
        })
        .collect()
}

pub fn previous_word(text: &str, cursor: usize) -> usize {
    let starts = word_ranges(text).into_iter().map(|(start, _)| start);
    starts
        .take_while(|start| *start < cursor)
        .last()
        .unwrap_or(0)
}

pub fn next_word(text: &str, cursor: usize) -> usize {
    let mut ends = word_ranges(text).into_iter().map(|(_, end)| end);
    ends.find(|end| *end > cursor).unwrap_or(text.len())
}
