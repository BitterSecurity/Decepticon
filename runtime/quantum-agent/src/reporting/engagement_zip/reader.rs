//! ZIP reader that accepts, refuses and names entries as Python's `zipfile`
//! does, including its path clean-up and its overlapped-entry check.

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;

use miniz_oxide::inflate::stream::{InflateState, inflate};
use miniz_oxide::{DataFormat, MZError, MZFlush, MZStatus};

use super::super::export::{ExportError, decode_utf8, mkdir_p, os_error};
use super::failure;
use super::writer::{CRC32, DEFLATED, UTF8_NAME};
use crate::python_value::python_repr_str;

const END_SIZE: u64 = 22;
const LOCATOR_SIZE: u64 = 20;
const END64_SIZE: u64 = 56;
const CENTRAL_SIZE: usize = 46;
const LOCAL_SIZE: usize = 30;
const MAX_COMMENT: u64 = 0xFFFF;
const MAX_EXTRACT_VERSION: u8 = 63;
const STORED: u16 = 0;
const ENCRYPTED: u16 = 0x1;
const PATCHED: u16 = 0x20;
const STRONG_ENCRYPTION: u16 = 0x40;
const CHUNK: usize = 64 * 1024;
/// Code page 437, the name encoding of entries without the UTF-8 flag.
const CP437_HIGH: &str = "ÇüéâäàåçêëèïîìÄÅÉæÆôöòûùÿÖÜ¢£¥₧ƒáíóúñÑªº¿⌐¬½¼¡«»░▒▓│┤╡╢╖╕╣║╗╝╜╛┐└┴┬├─┼╞╟╚╔╩╦╠═╬╧╨╤╥╙╘╒╓╫╪┘┌█▄▌▐▀αßΓπΣσµτΦΘΩδ∞φε∩≡±≥≤⌠⌡÷≈°∙·√ⁿ²■\u{a0}";

fn bad_zip(message: impl Into<String>) -> ExportError {
    failure("BadZipFile", message)
}

fn u16_at(data: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([data[at], data[at + 1]])
}

fn u32_at(data: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([data[at], data[at + 1], data[at + 2], data[at + 3]])
}

fn u64_at(data: &[u8], at: usize) -> u64 {
    u64::from(u32_at(data, at)) | u64::from(u32_at(data, at + 4)) << 32
}

fn decode_name(raw: &[u8], flags: u16) -> Result<String, ExportError> {
    if flags & UTF8_NAME != 0 {
        return decode_utf8(raw);
    }
    Ok(raw
        .iter()
        .map(|byte| match byte.checked_sub(128) {
            None => char::from(*byte),
            Some(high) => CP437_HIGH.chars().nth(high.into()).unwrap_or('\u{fffd}'),
        })
        .collect())
}

/// Python cuts a name at its first NUL byte.
fn until_nul(name: &str) -> String {
    name.split('\0').next().unwrap_or("").into()
}

pub(crate) struct Entry {
    /// Name as stored, which the local header must repeat.
    stored_name: String,
    name: String,
    flags: u16,
    method: u16,
    /// Unix type and permission bits.
    mode: u32,
    crc: u32,
    compressed: u64,
    size: u64,
    /// Start of the local header. Python allows bytes in front of the archive.
    offset: i128,
    /// Start of the next local header, or of the central directory.
    end: i128,
}

/// Size and position of the central directory; `location` is where it must end.
struct Directory {
    location: i128,
    size: i128,
    offset: i128,
}

pub(crate) struct Archive {
    file: File,
    entries: Vec<Entry>,
}

struct Source<'a> {
    file: &'a mut File,
    path: &'a Path,
}

impl Source<'_> {
    /// Up to `size` bytes from `at`.
    fn read(&mut self, at: u64, size: u64) -> Result<Vec<u8>, ExportError> {
        let mut data = Vec::new();
        self.file
            .seek(SeekFrom::Start(at))
            .and_then(|_| (&*self.file).take(size).read_to_end(&mut data))
            .map_err(|error| os_error(self.path, error))?;
        Ok(data)
    }

    fn directory(&mut self) -> Result<Directory, ExportError> {
        let not_zip = || bad_zip("File is not a zip file");
        let length = self
            .file
            .seek(SeekFrom::End(0))
            .map_err(|error| os_error(self.path, error))?;
        if length < END_SIZE {
            return Err(not_zip());
        }
        let tail = self.read(length - END_SIZE, END_SIZE)?;
        if tail.starts_with(b"PK\x05\x06") && tail.ends_with(&[0, 0]) {
            return self.directory64(length - END_SIZE, &tail);
        }
        let from = length.saturating_sub(MAX_COMMENT + END_SIZE);
        let data = self.read(from, MAX_COMMENT + END_SIZE)?;
        let start = data
            .windows(4)
            .rposition(|window| window == b"PK\x05\x06")
            .ok_or_else(not_zip)?;
        let end = data
            .get(start..start + END_SIZE as usize)
            .ok_or_else(not_zip)?;
        self.directory64(from + start as u64, end)
    }

    /// Applies the ZIP64 end record when the archive has one.
    fn directory64(&mut self, end_at: u64, end: &[u8]) -> Result<Directory, ExportError> {
        let plain = Directory {
            location: end_at.into(),
            size: u32_at(end, 12).into(),
            offset: u32_at(end, 16).into(),
        };
        let Some(locator_at) = end_at.checked_sub(LOCATOR_SIZE) else {
            return Ok(plain);
        };
        let locator = self.read(locator_at, LOCATOR_SIZE)?;
        if !locator.starts_with(b"PK\x06\x07") {
            return Ok(plain);
        }
        if u32_at(&locator, 4) != 0 || u32_at(&locator, 16) > 1 {
            return Err(bad_zip(
                "zipfiles that span multiple disks are not supported",
            ));
        }
        let record_at = u64_at(&locator, 8);
        let expected_at = locator_at
            .checked_sub(END64_SIZE)
            .filter(|expected| record_at <= *expected)
            .ok_or_else(|| bad_zip("Corrupt zip64 end of central directory locator"))?;
        let mut extra = expected_at - record_at;
        let mut record = self.read(record_at, END64_SIZE)?;
        if !record.starts_with(b"PK\x06\x06") && extra != 0 {
            extra = 0;
            record = self.read(expected_at, END64_SIZE)?;
        }
        if !record.starts_with(b"PK\x06\x06") {
            return Err(bad_zip("Zip64 end of central directory record not found"));
        }
        let size = i128::from(u64_at(&record, 40));
        let offset = i128::from(u64_at(&record, 48));
        let record_size = i128::from(u64_at(&record, 4)) + 12;
        if offset + size != record_at.into() || record_size != i128::from(END64_SIZE + extra) {
            return Err(bad_zip("Corrupt zip64 end of central directory record"));
        }
        Ok(Directory {
            location: (expected_at - extra).into(),
            size,
            offset,
        })
    }
}

/// Cuts up to `size` bytes off the front, as a file read does.
fn cut<'a>(data: &mut &'a [u8], size: usize) -> &'a [u8] {
    let (head, tail) = data.split_at(size.min(data.len()));
    *data = tail;
    head
}

/// Reads one central directory record. Gives the entry and its declared size.
fn central_entry(data: &mut &[u8]) -> Result<(Entry, u64), ExportError> {
    let fixed = cut(data, CENTRAL_SIZE);
    if fixed.len() != CENTRAL_SIZE {
        return Err(bad_zip("Truncated central directory"));
    }
    if !fixed.starts_with(b"PK\x01\x02") {
        return Err(bad_zip("Bad magic number for central directory"));
    }
    let lengths = [28, 30, 32].map(|at| usize::from(u16_at(fixed, at)));
    let raw_name = cut(data, lengths[0]);
    let flags = u16_at(fixed, 8);
    let stored_name = decode_name(raw_name, flags)?;
    let extra = cut(data, lengths[1]);
    cut(data, lengths[2]);
    if fixed[6] > MAX_EXTRACT_VERSION {
        return Err(failure(
            "NotImplementedError",
            format!("zip file version {:.1}", f64::from(fixed[6]) / 10.0),
        ));
    }
    let mut entry = Entry {
        name: until_nul(&stored_name),
        stored_name,
        flags,
        method: u16_at(fixed, 10),
        mode: u32_at(fixed, 38) >> 16,
        crc: u32_at(fixed, 16),
        compressed: u32_at(fixed, 20).into(),
        size: u32_at(fixed, 24).into(),
        offset: u32_at(fixed, 42).into(),
        end: 0,
    };
    entry.apply_extra(extra, CRC32.checksum(raw_name))?;
    let declared = CENTRAL_SIZE + lengths.iter().sum::<usize>();
    Ok((entry, declared as u64))
}

impl Entry {
    fn apply_extra(&mut self, mut extra: &[u8], name_crc: u32) -> Result<(), ExportError> {
        while extra.len() >= 4 {
            let kind = u16_at(extra, 0);
            let length = usize::from(u16_at(extra, 2));
            cut(&mut extra, 4);
            if length > extra.len() {
                return Err(bad_zip(format!(
                    "Corrupt extra field {kind:04x} (size={length})"
                )));
            }
            let field = cut(&mut extra, length);
            match kind {
                0x0001 => self.apply_zip64(field)?,
                0x7075 => self.apply_unicode_name(field, name_crc)?,
                _ => {}
            }
        }
        Ok(())
    }

    fn apply_zip64(&mut self, mut field: &[u8]) -> Result<(), ExportError> {
        let mut next = |name: &str| {
            let value = cut(&mut field, 8);
            if value.len() != 8 {
                return Err(bad_zip(format!(
                    "Corrupt zip64 extra field. {name} not found."
                )));
            }
            Ok(u64_at(value, 0))
        };
        let unset = u64::from(u32::MAX);
        if self.size == unset || self.size == u64::MAX {
            self.size = next("File size")?;
        }
        if self.compressed == unset {
            self.compressed = next("Compress size")?;
        }
        if self.offset == unset.into() {
            self.offset = next("Header offset")?.into();
        }
        Ok(())
    }

    fn apply_unicode_name(&mut self, field: &[u8], name_crc: u32) -> Result<(), ExportError> {
        if field.len() < 5 {
            return Err(bad_zip("Corrupt unicode path extra field (0x7075)"));
        }
        if field[0] != 1 || u32_at(field, 1) != name_crc {
            return Ok(());
        }
        let name = std::str::from_utf8(&field[5..]).map_err(|_| {
            bad_zip("Corrupt unicode path extra field (0x7075): invalid utf-8 bytes")
        })?;
        if !name.is_empty() {
            self.name = until_nul(name);
        }
        Ok(())
    }

    pub(crate) fn name(&self) -> &str {
        &self.name
    }

    pub(crate) fn mode(&self) -> u32 {
        self.mode
    }

    pub(crate) fn is_dir(&self) -> bool {
        self.name.ends_with('/')
    }
}

/// The path parts an entry may use: no root, drive, `.` or `..`.
fn safe_parts(name: &str, windows: bool) -> Vec<String> {
    if !windows {
        return name
            .split('/')
            .filter(|part| !matches!(*part, "" | "." | ".."))
            .map(str::to_owned)
            .collect();
    }
    let name = name.replace('/', "\\");
    let relative = match name.strip_prefix("\\\\") {
        Some(share) => share.splitn(3, '\\').nth(2).unwrap_or(""),
        None if name.chars().nth(1) == Some(':') => name.split_once(':').map_or("", |(_, r)| r),
        None => &name,
    };
    relative
        .split('\\')
        .filter(|part| !matches!(*part, "" | "." | ".."))
        .map(|part| {
            part.replace([':', '<', '>', '|', '"', '?', '*'], "_")
                .trim_end_matches([' ', '.'])
                .to_owned()
        })
        .filter(|part| !part.is_empty())
        .collect()
}

/// Python `os.path.normpath` for `/` paths.
fn normalize(path: &str) -> String {
    let root = match path.len() - path.trim_start_matches('/').len() {
        0 => "",
        2 => "//",
        _ => "/",
    };
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." if root.is_empty() && parts.last().is_none_or(|last| *last == "..") => {
                parts.push(part);
            }
            ".." => {
                parts.pop();
            }
            _ => parts.push(part),
        }
    }
    match (root, parts.is_empty()) {
        ("", true) => ".".into(),
        _ => format!("{root}{}", parts.join("/")),
    }
}

impl Archive {
    pub(crate) fn open(path: &Path) -> Result<Self, ExportError> {
        if path.is_dir() {
            return Err(failure(
                "IsADirectoryError",
                format!("[Errno 21] Is a directory: '{}'", path.display()),
            ));
        }
        let mut file = File::open(path).map_err(|error| os_error(path, error))?;
        let mut source = Source {
            file: &mut file,
            path,
        };
        let directory = source.directory()?;
        let start = directory.location - directory.size;
        let start_at =
            u64::try_from(start).map_err(|_| bad_zip("Bad offset for central directory"))?;
        let size = u64::try_from(directory.size).unwrap_or(u64::MAX);
        let data = source.read(start_at, size)?;
        let mut data = data.as_slice();
        let (mut entries, mut total) = (Vec::new(), 0);
        while total < size {
            let (mut entry, declared) = central_entry(&mut data)?;
            entry.offset += start - directory.offset;
            entries.push(entry);
            total += declared;
        }
        let mut order: Vec<usize> = (0..entries.len()).collect();
        order.sort_by_key(|index| entries[*index].offset);
        let mut end = start;
        for index in order.into_iter().rev() {
            entries[index].end = end;
            end = entries[index].offset;
        }
        Ok(Self { file, entries })
    }

    pub(crate) fn entries(&self) -> &[Entry] {
        &self.entries
    }

    /// Extracts every entry below `target`. Of entries with one name, the last
    /// one is written.
    pub(crate) fn extract_all(mut self, target: &str) -> Result<(), ExportError> {
        let last: HashMap<&str, usize> = self
            .entries
            .iter()
            .enumerate()
            .map(|(index, entry)| (entry.name.as_str(), index))
            .collect();
        let order: Vec<usize> = self
            .entries
            .iter()
            .map(|entry| last[entry.name.as_str()])
            .collect();
        for index in order {
            self.extract(index, target)?;
        }
        Ok(())
    }

    pub(crate) fn extract(&mut self, index: usize, target: &str) -> Result<(), ExportError> {
        let entry = &self.entries[index];
        let parts = safe_parts(&entry.name, cfg!(windows));
        if parts.is_empty() && !entry.is_dir() {
            return Err(failure("ValueError", "Empty filename."));
        }
        let path = normalize(&format!("{target}/{}", parts.join("/")));
        let path = Path::new(&path);
        if let Some(parent) = path.parent().filter(|parent| !parent.exists()) {
            mkdir_p(parent)?;
        }
        if entry.is_dir() {
            if !path.is_dir() {
                fs::create_dir(path).map_err(|error| os_error(path, error))?;
            }
            return Ok(());
        }
        let data_at = check_local_header(&mut self.file, entry, path)?;
        self.file
            .seek(SeekFrom::Start(data_at))
            .map_err(|error| os_error(path, error))?;
        let mut data = EntryData::new(&mut self.file, entry, path);
        let mut output = File::create(path).map_err(|error| os_error(path, error))?;
        data.copy_to(&mut output)
    }
}

/// Python `repr` of the raw name bytes.
fn bytes_repr(raw: &[u8]) -> String {
    let quote = if raw.contains(&b'\'') && !raw.contains(&b'"') {
        '"'
    } else {
        '\''
    };
    let body: String = raw
        .iter()
        .map(|byte| match byte {
            b'\\' => "\\\\".into(),
            b'\n' => "\\n".into(),
            b'\r' => "\\r".into(),
            b'\t' => "\\t".into(),
            byte if char::from(*byte) == quote => format!("\\{quote}"),
            0x20..=0x7e => char::from(*byte).to_string(),
            byte => format!("\\x{byte:02x}"),
        })
        .collect();
    format!("b{quote}{body}{quote}")
}

/// Checks the local header and gives the position of the entry data.
fn check_local_header(file: &mut File, entry: &Entry, path: &Path) -> Result<u64, ExportError> {
    let at = u64::try_from(entry.offset)
        .map_err(|_| failure("OSError", "[Errno 22] Invalid argument"))?;
    let mut source = Source { file, path };
    let header = source.read(at, LOCAL_SIZE as u64)?;
    if header.len() != LOCAL_SIZE {
        return Err(bad_zip("Truncated file header"));
    }
    if !header.starts_with(b"PK\x03\x04") {
        return Err(bad_zip("Bad magic number for file header"));
    }
    let name_length = u64::from(u16_at(&header, 26));
    let raw_name = source.read(at + LOCAL_SIZE as u64, name_length)?;
    check_flags(entry)?;
    let name = python_repr_str(&entry.stored_name);
    if decode_name(&raw_name, u16_at(&header, 6))? != entry.stored_name {
        return Err(bad_zip(format!(
            "File name in directory {name} and header {} differ.",
            bytes_repr(&raw_name)
        )));
    }
    let data_at = at + LOCAL_SIZE as u64 + name_length + u64::from(u16_at(&header, 28));
    let overlaps = i128::from(data_at) + i128::from(entry.compressed) > entry.end;
    // Python only warns when two records name the same local header.
    if overlaps && entry.end != entry.offset {
        return Err(bad_zip(format!(
            "Overlapped entries: {name} (possible zip bomb)"
        )));
    }
    if entry.flags & ENCRYPTED != 0 {
        return Err(failure(
            "RuntimeError",
            format!("File {name} is encrypted, password required for extraction"),
        ));
    }
    if !matches!(entry.method, STORED | DEFLATED) {
        return Err(failure(
            "NotImplementedError",
            "That compression method is not supported",
        ));
    }
    Ok(data_at)
}

fn check_flags(entry: &Entry) -> Result<(), ExportError> {
    if entry.flags & PATCHED != 0 {
        return Err(failure(
            "NotImplementedError",
            "compressed patched data (flag bit 5)",
        ));
    }
    if entry.flags & STRONG_ENCRYPTION != 0 {
        return Err(failure(
            "NotImplementedError",
            "strong encryption (flag bit 6)",
        ));
    }
    Ok(())
}

/// The data of one entry, never longer than its declared size.
struct EntryData<'a> {
    file: &'a mut File,
    entry: &'a Entry,
    path: &'a Path,
    compressed_left: u64,
    left: u64,
    inflater: Option<Box<InflateState>>,
    pending: Vec<u8>,
}

impl<'a> EntryData<'a> {
    fn new(file: &'a mut File, entry: &'a Entry, path: &'a Path) -> Self {
        let inflater = (entry.method == DEFLATED).then(|| InflateState::new_boxed(DataFormat::Raw));
        Self {
            file,
            entry,
            path,
            compressed_left: entry.compressed,
            left: entry.size,
            inflater,
            pending: Vec::new(),
        }
    }

    fn copy_to(&mut self, output: &mut File) -> Result<(), ExportError> {
        let mut digest = CRC32.digest();
        loop {
            let (mut chunk, ended) = self.next_chunk()?;
            chunk.truncate(usize::try_from(self.left).unwrap_or(usize::MAX));
            self.left -= chunk.len() as u64;
            digest.update(&chunk);
            let ended = ended || self.left == 0;
            if ended && digest.clone().finalize() != self.entry.crc {
                return Err(bad_zip(format!(
                    "Bad CRC-32 for file {}",
                    python_repr_str(&self.entry.name)
                )));
            }
            output
                .write_all(&chunk)
                .map_err(|error| os_error(self.path, error))?;
            if ended {
                return Ok(());
            }
        }
    }

    /// Reads more compressed bytes, or none when the entry has no more.
    fn read_compressed(&mut self) -> Result<Vec<u8>, ExportError> {
        if self.compressed_left == 0 {
            return Ok(Vec::new());
        }
        let size = self.compressed_left.min(CHUNK as u64);
        let mut data = Vec::new();
        (&*self.file)
            .take(size)
            .read_to_end(&mut data)
            .map_err(|error| os_error(self.path, error))?;
        if data.is_empty() {
            return Err(failure("EOFError", ""));
        }
        self.compressed_left -= data.len() as u64;
        Ok(data)
    }

    /// The next piece of data and whether the compressed data has ended.
    fn next_chunk(&mut self) -> Result<(Vec<u8>, bool), ExportError> {
        let mut chunk = vec![0; CHUNK];
        let mut written = 0;
        loop {
            if self.pending.is_empty() || self.inflater.is_none() {
                self.pending = self.read_compressed()?;
            }
            let Some(inflater) = &mut self.inflater else {
                return Ok((std::mem::take(&mut self.pending), self.compressed_left == 0));
            };
            let space = &mut chunk[written..];
            let step = inflate(inflater, &self.pending, space, MZFlush::None);
            self.pending.drain(..step.bytes_consumed);
            written += step.bytes_written;
            let ended = match step.status {
                Ok(MZStatus::StreamEnd) => true,
                Ok(_) => false,
                // No progress is possible: the data stops before its last block.
                Err(MZError::Buf) => self.compressed_left == 0 || !self.pending.is_empty(),
                Err(_) => {
                    return Err(failure(
                        "error",
                        "Error -3 while decompressing data: invalid deflate data",
                    ));
                }
            };
            if ended || written == CHUNK {
                chunk.truncate(written);
                return Ok((chunk, ended));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_names_cannot_leave_the_target() {
        for (name, parts) in [
            ("..\\..\\x", vec!["x"]),
            ("C:\\Windows\\a", vec!["Windows", "a"]),
            ("C:a/../b", vec!["a", "b"]),
            ("\\\\host\\share\\a", vec!["a"]),
            ("a/.. ./b", vec!["a", "b"]),
            ("a:b?/c. ", vec!["b_", "c"]),
        ] {
            assert_eq!(safe_parts(name, true), parts, "{name}");
        }
    }

    #[test]
    fn code_page_437_covers_every_high_byte() {
        assert_eq!(CP437_HIGH.chars().count(), 128);
    }
}
