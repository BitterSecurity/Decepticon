//! Column widths of characters and grapheme clusters.

use std::sync::LazyLock;

use unicode_segmentation::UnicodeSegmentation;

use super::width_table::WIDTHS;
use crate::internal::platform::go;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Width {
    Zero,
    Ambiguous,
    Wide,
}

const VARIATION_SELECTOR_16: char = '\u{fe0f}';

static EAST_ASIAN: LazyLock<bool> =
    LazyLock::new(|| go::parse_bool(&go::getenv("RUNEWIDTH_EASTASIAN")));

/// Columns one character takes on its own.
pub fn char_width(c: char) -> usize {
    let code = u32::from(c);
    if code < 0x80 {
        return usize::from(!c.is_ascii_control());
    }
    let index = WIDTHS.partition_point(|&(_, end, _)| end < code);
    match WIDTHS.get(index) {
        Some(&(start, _, width)) if start <= code => match width {
            Width::Zero => 0,
            Width::Wide => 2,
            Width::Ambiguous if *EAST_ASIAN => 2,
            Width::Ambiguous => 1,
        },
        _ => 1,
    }
}

/// Splits off the first grapheme cluster of `text` and measures it.
pub fn first_cluster(text: &str) -> (&str, usize) {
    let cluster = text.graphemes(true).next().unwrap_or_default();
    (cluster, cluster_width(cluster))
}

pub fn cluster_width(cluster: &str) -> usize {
    let mut chars = cluster.chars();
    let Some(first) = chars.next() else {
        return 0;
    };
    if first < ' ' {
        return 0;
    }
    match chars.next() {
        Some(VARIATION_SELECTOR_16) => 2,
        _ => char_width(first),
    }
}
