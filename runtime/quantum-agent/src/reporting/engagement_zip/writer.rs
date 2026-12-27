//! Streaming ZIP writer with the entry layout of Python's `zipfile`.

use std::fs::File;
use std::io::{BufWriter, Read, Seek, SeekFrom, Write};
use std::path::Path;

use chrono::{DateTime, Datelike, Local, Timelike};
use crc::{CRC_32_ISO_HDLC, Crc};
use miniz_oxide::deflate::CompressionLevel;
use miniz_oxide::deflate::core::CompressorOxide;
use miniz_oxide::deflate::stream::deflate;
use miniz_oxide::{DataFormat, MZFlush, MZStatus};

use super::super::export::{ExportError, os_error};
use super::failure;

pub(crate) static CRC32: Crc<u32> = Crc::<u32>::new(&CRC_32_ISO_HDLC);
pub(crate) const DEFLATED: u16 = 8;
pub(crate) const UTF8_NAME: u16 = 0x800;
const ZIP64_LIMIT: u64 = (1 << 31) - 1;
const MAX_ENTRIES: usize = 0xFFFF;
const CHUNK: usize = 64 * 1024;
const VERSION: u16 = 20;
const ZIP64_VERSION: u16 = 45;
/// Marks the mode bits in the central directory as Unix ones.
const UNIX: u8 = 3;

pub(crate) enum WriteError {
    /// The source file failed. Its entry stays, cut where reading stopped.
    Source,
    Archive(ExportError),
}

pub(crate) struct Member {
    name: String,
    mode: u32,
    date: u16,
    time: u16,
    size: u64,
}

impl Member {
    pub(crate) fn new(
        name: &str,
        mode: u32,
        modified: DateTime<Local>,
        size: u64,
    ) -> Result<Self, ExportError> {
        if modified.year() < 1980 {
            return Err(failure(
                "ValueError",
                "ZIP does not support timestamps before 1980",
            ));
        }
        let date = (modified.year() as u32 - 1980) << 9 | modified.month() << 5 | modified.day();
        let time = modified.hour() << 11 | modified.minute() << 5 | (modified.second() / 2);
        let short = |value: u32| {
            u16::try_from(value)
                .map_err(|_| failure("error", "'H' format requires 0 <= number <= 65535"))
        };
        Ok(Self {
            name: name.into(),
            mode,
            date: short(date)?,
            time: short(time)?,
            size,
        })
    }
}

struct Entry {
    member: Member,
    zip64: bool,
    crc: u32,
    compressed: u64,
    size: u64,
    offset: u64,
}

impl Entry {
    fn flags(&self) -> u16 {
        if self.member.name.is_ascii() {
            0
        } else {
            UTF8_NAME
        }
    }

    fn version(&self) -> u16 {
        if self.zip64 { ZIP64_VERSION } else { VERSION }
    }

    /// The fields that the local and the central header share.
    fn common(&self, compressed: u32, size: u32, extra: usize) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend(self.version().to_le_bytes());
        out.extend(self.flags().to_le_bytes());
        out.extend(DEFLATED.to_le_bytes());
        out.extend(self.member.time.to_le_bytes());
        out.extend(self.member.date.to_le_bytes());
        out.extend(self.crc.to_le_bytes());
        out.extend(compressed.to_le_bytes());
        out.extend(size.to_le_bytes());
        out.extend((self.member.name.len() as u16).to_le_bytes());
        out.extend((extra as u16).to_le_bytes());
        out
    }

    fn local_header(&self) -> Vec<u8> {
        let mut out = b"PK\x03\x04".to_vec();
        if self.zip64 {
            let extra = zip64_extra(&[self.size, self.compressed]);
            out.extend(self.common(u32::MAX, u32::MAX, extra.len()));
            out.extend(self.member.name.as_bytes());
            out.extend(extra);
        } else {
            out.extend(self.common(self.compressed as u32, self.size as u32, 0));
            out.extend(self.member.name.as_bytes());
        }
        out
    }

    fn central_header(&self) -> Vec<u8> {
        let mut large = Vec::new();
        let (mut compressed, mut size) = (self.compressed as u32, self.size as u32);
        if self.size > ZIP64_LIMIT || self.compressed > ZIP64_LIMIT {
            large.extend([self.size, self.compressed]);
            (compressed, size) = (u32::MAX, u32::MAX);
        }
        let mut offset = self.offset as u32;
        if self.offset > ZIP64_LIMIT {
            large.push(self.offset);
            offset = u32::MAX;
        }
        let extra = zip64_extra(&large);
        let created = if large.is_empty() {
            self.version()
        } else {
            ZIP64_VERSION
        };
        let mut out = b"PK\x01\x02".to_vec();
        out.extend([created as u8, UNIX]);
        out.extend(self.common(compressed, size, extra.len()));
        out.extend([0; 6]); // no comment, first volume, no internal attributes
        out.extend((self.member.mode << 16).to_le_bytes());
        out.extend(offset.to_le_bytes());
        out.extend(self.member.name.as_bytes());
        out.extend(extra);
        out
    }
}

fn zip64_extra(values: &[u64]) -> Vec<u8> {
    if values.is_empty() {
        return Vec::new();
    }
    let mut out = 1u16.to_le_bytes().to_vec();
    out.extend((values.len() as u16 * 8).to_le_bytes());
    out.extend(values.iter().flat_map(|value| value.to_le_bytes()));
    out
}

pub(crate) struct Writer {
    file: BufWriter<File>,
    entries: Vec<Entry>,
    /// Where the next entry, or the central directory, starts.
    end: u64,
}

impl Writer {
    pub(crate) fn create(path: &Path) -> Result<Self, ExportError> {
        let file = File::create(path).map_err(|error| os_error(path, error))?;
        Ok(Self {
            file: BufWriter::new(file),
            entries: Vec::new(),
            end: 0,
        })
    }

    pub(crate) fn add(&mut self, member: Member, source: &mut impl Read) -> Result<(), WriteError> {
        let mut entry = Entry {
            zip64: member.size as f64 * 1.05 > ZIP64_LIMIT as f64,
            member,
            crc: 0,
            compressed: 0,
            size: 0,
            offset: self.end,
        };
        let archive =
            |error: std::io::Error| WriteError::Archive(failure("OSError", error.to_string()));
        self.file
            .seek(SeekFrom::Start(self.end))
            .and_then(|_| self.file.write_all(&entry.local_header()))
            .map_err(archive)?;
        let source_read = self.compress(&mut entry, source).map_err(archive)?;
        if !entry.zip64 && entry.size.max(entry.compressed) > ZIP64_LIMIT {
            return Err(WriteError::Archive(failure(
                "RuntimeError",
                "File size too large, try using force_zip64",
            )));
        }
        // The header is written again, now with the CRC and the sizes.
        let header = entry.local_header();
        self.file
            .seek(SeekFrom::Start(entry.offset))
            .and_then(|_| self.file.write_all(&header))
            .map_err(archive)?;
        self.end = entry.offset + header.len() as u64 + entry.compressed;
        self.entries.push(entry);
        if source_read {
            Ok(())
        } else {
            Err(WriteError::Source)
        }
    }

    /// Writes the data of one entry. Gives `false` when the source failed.
    fn compress(&mut self, entry: &mut Entry, source: &mut impl Read) -> std::io::Result<bool> {
        let mut compressor =
            CompressorOxide::with_format_and_level(DataFormat::Raw, CompressionLevel::DefaultLevel);
        let mut digest = CRC32.digest();
        let mut input = vec![0; CHUNK];
        let mut output = vec![0; CHUNK];
        let mut source_read = true;
        loop {
            let count = source.read(&mut input).unwrap_or_else(|_| {
                source_read = false;
                0
            });
            digest.update(&input[..count]);
            entry.size += count as u64;
            let flush = if count == 0 {
                MZFlush::Finish
            } else {
                MZFlush::None
            };
            let mut pending = &input[..count];
            loop {
                let step = deflate(&mut compressor, pending, &mut output, flush);
                self.file.write_all(&output[..step.bytes_written])?;
                entry.compressed += step.bytes_written as u64;
                pending = &pending[step.bytes_consumed..];
                match step.status {
                    Ok(MZStatus::StreamEnd) => {
                        entry.crc = digest.finalize();
                        return Ok(source_read);
                    }
                    Ok(_) if count == 0 || !pending.is_empty() => {}
                    Ok(_) => break,
                    Err(error) => {
                        return Err(std::io::Error::other(format!("deflate: {error:?}")));
                    }
                }
            }
        }
    }

    /// Writes the central directory and the end records.
    pub(crate) fn finish(&mut self) -> Result<(), ExportError> {
        self.write_directory()
            .map_err(|error| failure("OSError", error.to_string()))
    }

    fn write_directory(&mut self) -> std::io::Result<()> {
        self.file.seek(SeekFrom::Start(self.end))?;
        let mut size = 0u64;
        for entry in &self.entries {
            let header = entry.central_header();
            size += header.len() as u64;
            self.file.write_all(&header)?;
        }
        let count = self.entries.len();
        if count > MAX_ENTRIES || self.end > ZIP64_LIMIT || size > ZIP64_LIMIT {
            self.file
                .write_all(&zip64_end(count as u64, size, self.end))?;
        }
        let count = count.min(MAX_ENTRIES) as u16;
        let mut out = b"PK\x05\x06\0\0\0\0".to_vec();
        out.extend(count.to_le_bytes());
        out.extend(count.to_le_bytes());
        out.extend((size.min(u32::MAX.into()) as u32).to_le_bytes());
        out.extend((self.end.min(u32::MAX.into()) as u32).to_le_bytes());
        out.extend([0; 2]);
        self.file.write_all(&out)?;
        self.file.flush()
    }
}

/// The ZIP64 end record and its locator.
fn zip64_end(count: u64, size: u64, offset: u64) -> Vec<u8> {
    let mut out = b"PK\x06\x06".to_vec();
    out.extend(44u64.to_le_bytes());
    out.extend(ZIP64_VERSION.to_le_bytes());
    out.extend(ZIP64_VERSION.to_le_bytes());
    out.extend([0; 8]);
    for value in [count, count, size, offset] {
        out.extend(value.to_le_bytes());
    }
    out.extend(b"PK\x06\x07\0\0\0\0");
    out.extend((offset + size).to_le_bytes());
    out.extend(1u32.to_le_bytes());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn large_entries_use_zip64_fields() {
        let mut member = Member::new("big", 0o100644, Local::now(), 0).unwrap();
        member.size = 3 << 30;
        let entry = Entry {
            member,
            zip64: true,
            crc: 1,
            compressed: 5 << 30,
            size: 6 << 30,
            offset: 7 << 30,
        };
        let local = entry.local_header();
        assert_eq!(local[18..26], [0xFF; 8]);
        assert_eq!(local[37..45], (6u64 << 30).to_le_bytes());
        assert_eq!(local[45..53], (5u64 << 30).to_le_bytes());
        let central = entry.central_header();
        assert_eq!(central[42..46], [0xFF; 4]);
        assert_eq!(central[69..77], (7u64 << 30).to_le_bytes());
    }
}
