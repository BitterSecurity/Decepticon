//! The one question asked of the terminfo database: does this terminal's entry
//! have the `Tc` or `RGB` extension?

use std::path::{Path, PathBuf};

use super::Profile;
use crate::internal::platform::go;

const MAX_FILE_LENGTH: usize = 4096;
const MAGIC: i32 = 0o432;
const MAGIC_WIDE_NUMBERS: i32 = 0o1036;

pub fn profile(term: &str) -> Profile {
    if term.is_empty() || term == "dumb" {
        return Profile::NoTty;
    }
    let entry = directories().and_then(|directories| {
        directories
            .iter()
            .find_map(|directory| read_entry(directory, term))
    });
    let names = entry.as_deref().and_then(extended_booleans);
    let true_color = |name: &&[u8]| [b"Tc".as_slice(), b"RGB"].contains(name);
    match names {
        Some(names) if names.iter().any(true_color) => Profile::TrueColor,
        _ => Profile::Ansi,
    }
}

fn directories() -> Option<Vec<PathBuf>> {
    let mut directories = Vec::new();
    let terminfo = go::getenv("TERMINFO");
    if !terminfo.is_empty() {
        directories.push(PathBuf::from(terminfo));
    }
    directories.push(go::user_home_dir().ok()?.join(".terminfo"));
    let more = go::getenv("TERMINFO_DIRS");
    if !more.is_empty() {
        directories.extend(more.split(':').map(PathBuf::from));
    }
    directories
        .extend(["/etc/terminfo", "/lib/terminfo", "/usr/share/terminfo"].map(PathBuf::from));
    Some(directories)
}

fn read_entry(directory: &Path, term: &str) -> Option<Vec<u8>> {
    let first = term.chars().next()?;
    let by_letter = directory.join(first.to_string()).join(term);
    let by_number = directory
        .join(format!("{:x}", term.as_bytes()[0]))
        .join(term);
    std::fs::read(by_letter)
        .or_else(|_| std::fs::read(by_number))
        .ok()
}

struct Reader<'a> {
    bytes: &'a [u8],
    position: usize,
}

impl<'a> Reader<'a> {
    fn take(&mut self, count: usize) -> Option<&'a [u8]> {
        let bytes = self.bytes.get(self.position..self.position + count)?;
        self.position += count;
        Some(bytes)
    }

    /// Sections start at even offsets.
    fn align(&mut self) {
        self.position += self.position % 2;
    }

    fn shorts(&mut self, count: usize) -> Option<Vec<i32>> {
        let bytes = self.take(count * 2)?;
        self.align();
        let (pairs, _) = bytes.as_chunks::<2>();
        Some(
            pairs
                .iter()
                .map(|&pair| i16::from_le_bytes(pair).into())
                .collect(),
        )
    }

    /// A header of counts, none of which may be negative.
    fn counts(&mut self, count: usize) -> Option<Vec<usize>> {
        let values = self.shorts(count)?;
        values
            .into_iter()
            .map(|value| usize::try_from(value).ok())
            .collect()
    }
}

/// Names of the extended boolean capabilities, or `None` for a damaged entry.
fn extended_booleans(bytes: &[u8]) -> Option<Vec<&[u8]>> {
    if bytes.len() >= MAX_FILE_LENGTH {
        return None;
    }
    let mut reader = Reader { bytes, position: 0 };
    let number_width = match reader.shorts(1)?[0] {
        MAGIC => 2,
        MAGIC_WIDE_NUMBERS => 4,
        _ => return None,
    };
    let header = reader.counts(5)?;
    let [names, booleans, numbers, strings, table] = header[..] else {
        return None;
    };
    reader.take(names)?;
    reader.take(booleans)?;
    reader.align();
    reader.take(numbers * number_width)?;
    reader.take(strings * 2)?;
    reader.take(table)?;
    reader.align();
    if reader.position >= bytes.len() {
        return Some(Vec::new());
    }
    read_extension(&mut reader, number_width)
}

fn read_extension<'a>(reader: &mut Reader<'a>, number_width: usize) -> Option<Vec<&'a [u8]>> {
    let header = reader.counts(5)?;
    let [booleans, numbers, strings, offsets, table] = header[..] else {
        return None;
    };
    if booleans + numbers + strings * 2 != offsets {
        return None;
    }
    reader.take(booleans)?;
    reader.align();
    reader.take(numbers * number_width)?;
    let offsets = reader.shorts(offsets)?;
    let table = reader.take(table)?;
    if reader.position != reader.bytes.len() {
        return None;
    }
    // Names follow the string values, and their offsets count from there.
    let (values, names) = offsets.split_at(strings);
    let mut names_start = 0;
    for &offset in values {
        if let Ok(offset) = usize::try_from(offset) {
            names_start = offset + c_string(table, offset)?.len() + 1;
        }
    }
    let table = table.get(names_start..)?;
    names[..booleans]
        .iter()
        .filter_map(|&offset| usize::try_from(offset).ok())
        .map(|offset| c_string(table, offset))
        .collect()
}

fn c_string(table: &[u8], offset: usize) -> Option<&[u8]> {
    let rest = table.get(offset..)?;
    let end = rest.iter().position(|&byte| byte == 0)?;
    Some(&rest[..end])
}
