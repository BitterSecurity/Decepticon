//! Terminal columns taken by text. Ink measures with string-width 8, while
//! wrap-ansi counts with string-width 7; the two disagree about some symbols.

use unicode_segmentation::UnicodeSegmentation;

use super::ansi;
use super::unicode::{
    EMOJI, FLAGS, IGNORABLE, MODIFIED, PICTOGRAPHIC, PRESENTATION, VARIATION, WIDE, ZERO,
};

const VARIATION_SELECTOR: char = '\u{fe0f}';
const KEYCAP: char = '\u{20e3}';

fn contains(table: &[(u32, u32)], ch: char) -> bool {
    let point = u32::from(ch);
    let index = table.partition_point(|range| range.1 < point);
    table.get(index).is_some_and(|range| range.0 <= point)
}

pub fn is_wide(ch: char) -> bool {
    contains(WIDE, ch)
}

fn columns(ch: char) -> usize {
    if is_wide(ch) { 2 } else { 1 }
}

fn region(ch: char) -> Option<u8> {
    let offset = u32::from(ch).checked_sub(0x1f1e6)?;
    u8::try_from(offset)
        .ok()
        .filter(|offset| *offset < 26)
        .map(|offset| b'A' + offset)
}

fn is_flag(cluster: &str) -> bool {
    let letters: Option<Vec<u8>> = cluster.chars().map(region).collect();
    letters.is_some_and(|pair| FLAGS.as_bytes().chunks(2).any(|flag| flag == pair))
}

fn is_keycap(cluster: &str) -> bool {
    cluster.starts_with(|ch: char| ch.is_ascii_digit() || matches!(ch, '#' | '*'))
        && matches!(&cluster[1..], "\u{20e3}" | "\u{fe0f}\u{20e3}")
}

/// Emoji clusters that are two columns wide although their base is not.
fn is_emoji(cluster: &str) -> bool {
    if is_keycap(cluster) || is_flag(cluster) {
        return true;
    }
    let mut chars = cluster.chars();
    let (first, second, rest) = (chars.next(), chars.next(), chars.next());
    let pair = |ch| match second {
        Some(VARIATION_SELECTOR) => contains(VARIATION, ch),
        Some('\u{1f3fb}'..='\u{1f3ff}') => contains(MODIFIED, ch),
        _ => false,
    };
    if rest.is_none() && first.is_some_and(pair) {
        return true;
    }
    cluster.contains('\u{200d}')
        && cluster.encode_utf16().count() <= 50
        && cluster
            .chars()
            .filter(|ch| contains(PICTOGRAPHIC, *ch))
            .count()
            >= 2
}

fn is_leading_jamo(point: u32) -> bool {
    matches!(point, 0x1100..=0x115f | 0xa960..=0xa97c)
}

fn is_vowel_jamo(point: u32) -> bool {
    matches!(point, 0x1160..=0x11a7 | 0xd7b0..=0xd7c6)
}

fn is_trailing_jamo(point: u32) -> bool {
    matches!(point, 0x11a8..=0x11ff | 0xd7cb..=0xd7fb)
}

fn is_jamo(point: u32) -> bool {
    is_leading_jamo(point) || is_vowel_jamo(point) || is_trailing_jamo(point)
}

/// Hangul syllables spelled with jamo; `None` when the cluster is not Hangul.
fn hangul(cluster: &str) -> Option<usize> {
    let letters: Vec<char> = cluster.chars().filter(|ch| !contains(ZERO, *ch)).collect();
    let point = |index: usize| letters.get(index).map_or(0, |ch| u32::from(*ch));
    if !is_jamo(point(0)) {
        return None;
    }
    let mut width = 0;
    let mut index = 0;
    while index < letters.len() {
        if !is_jamo(point(index)) {
            return Some(
                width
                    + letters[index..]
                        .iter()
                        .map(|ch| columns(*ch))
                        .sum::<usize>(),
            );
        }
        if is_leading_jamo(point(index)) && is_vowel_jamo(point(index + 1)) {
            width += 2;
            index += if is_trailing_jamo(point(index + 2)) {
                3
            } else {
                2
            };
        } else {
            width += columns(letters[index]);
            index += 1;
        }
    }
    Some(width)
}

/// Columns of one grapheme cluster.
pub fn cluster(cluster: &str) -> usize {
    let visible = cluster.trim_start_matches(|ch| contains(ZERO, ch));
    let mut chars = visible.chars();
    let Some(first) = chars.next() else {
        return 0;
    };
    if is_emoji(cluster) {
        return 2;
    }
    hangul(visible).unwrap_or_else(|| {
        let forms = chars.filter(|ch| ('\u{ff00}'..='\u{ffef}').contains(ch));
        columns(first) + forms.map(columns).sum::<usize>()
    })
}

/// Columns of a string, ignoring escape sequences.
pub fn width(text: &str) -> usize {
    if text.bytes().all(|byte| (0x20..0x7f).contains(&byte)) {
        return text.len();
    }
    ansi::strip(text).graphemes(true).map(cluster).sum()
}

/// Columns of the widest line.
pub fn widest(text: &str) -> usize {
    text.split('\n').map(width).max().unwrap_or(0)
}

fn is_skipped(cluster: &str, first: char) -> bool {
    let mark = matches!(
        u32::from(first),
        0x00..=0x1f | 0x7f..=0x9f | 0x200b..=0x200f | 0xfeff | 0x300..=0x36f | 0x1ab0..=0x1aff
            | 0x1dc0..=0x1dff | 0x20d0..=0x20ff | 0xfe20..=0xfe2f | 0xfe00..=0xfe0f
    );
    mark || (cluster.chars().count() == 1 && contains(IGNORABLE, first))
}

/// The columns wrap-ansi counts.
pub fn wrap_width(text: &str) -> usize {
    let measure = |cluster: &str| {
        let Some(first) = cluster.chars().next() else {
            return 0;
        };
        if is_skipped(cluster, first) {
            return 0;
        }
        let emoji =
            is_keycap(cluster) || is_flag(cluster) || cluster.chars().any(|ch| contains(EMOJI, ch));
        if emoji { 2 } else { columns(first) }
    };
    ansi::strip(text).graphemes(true).map(measure).sum()
}

/// The columns slice-ansi counts for one grapheme cluster.
pub fn slice_width(cluster: &str) -> usize {
    let double = |ch| {
        is_wide(ch)
            || region(ch).is_some()
            || contains(PRESENTATION, ch)
            || matches!(ch, VARIATION_SELECTOR | KEYCAP)
    };
    if cluster.chars().any(double) { 2 } else { 1 }
}
