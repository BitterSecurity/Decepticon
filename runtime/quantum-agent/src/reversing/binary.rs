//! ELF, PE and Mach-O header identification.

use std::io::Read;

use quantum_agent_harness::prelude::Fail;
use serde_json::{Value, json};

use crate::python_text::{ReadError, path_text};
use crate::python_tool::python_error;

/// Only this much of the file is read, so large images stay cheap.
const HEADER_BYTES: u64 = 4096;
const MAX_PROGRAM_HEADERS: u64 = 64;
const PT_GNU_STACK: u64 = 0x6474_E551;
const PT_GNU_RELRO: u64 = 0x6474_E552;

#[derive(Clone, Debug, Default)]
pub(crate) struct BinaryInfo {
    pub(crate) path: String,
    pub(crate) format: &'static str,
    pub(crate) architecture: Option<String>,
    pub(crate) bitness: Option<u8>,
    pub(crate) endianness: Option<&'static str>,
    pub(crate) entry_point: Option<u64>,
    pub(crate) nx: Option<bool>,
    pub(crate) pie: Option<bool>,
    pub(crate) relro: Option<&'static str>,
    /// Always unknown: headers alone do not show it.
    pub(crate) canary: Option<bool>,
    pub(crate) size: u64,
    pub(crate) notes: Vec<String>,
}

impl BinaryInfo {
    pub(crate) fn to_json(&self) -> Value {
        json!({
            "path": self.path,
            "format": self.format,
            "architecture": self.architecture,
            "bitness": self.bitness,
            "endianness": self.endianness,
            "entry_point": self.entry_point.map(|entry| format!("0x{entry:x}")),
            "nx": self.nx,
            "pie": self.pie,
            "relro": self.relro,
            "canary": self.canary,
            "size": self.size,
            "notes": self.notes,
        })
    }
}

/// Longer magics first: a Java class starts like a fat Mach-O.
const MAGICS: &[(&[u8], &str)] = &[
    (b"\xca\xfe\xba\xbe\x00\x00\x00", "java-class"),
    (b"\x7fELF", "elf"),
    (b"\xcf\xfa\xed\xfe", "macho64"),
    (b"\xce\xfa\xed\xfe", "macho32"),
    (b"\xca\xfe\xba\xbe", "macho-fat"),
    (b"\xfe\xed\xfa\xce", "macho-big"),
    (b"\xfe\xed\xfa\xcf", "macho-big64"),
    (b"\x00asm", "wasm"),
    (b"MZ", "pe"),
];

fn architecture(name: Option<&str>, machine: u64) -> String {
    name.map_or_else(|| format!("unknown (0x{machine:x})"), Into::into)
}

fn elf_machine(machine: u64) -> Option<&'static str> {
    Some(match machine {
        0x03 => "x86",
        0x3E => "x86_64",
        0x28 => "arm",
        0xB7 => "arm64",
        0x08 => "mips",
        0xF3 => "riscv",
        0x14 => "powerpc",
        0x15 => "powerpc64",
        0x2B => "sparc",
        0x16 => "s390",
        _ => return None,
    })
}

fn pe_machine(machine: u64) -> Option<&'static str> {
    Some(match machine {
        0x014C => "x86",
        0x8664 => "x86_64",
        0x01C0 => "arm",
        0xAA64 => "arm64",
        0x0200 => "ia64",
        0x0166 => "mips",
        _ => return None,
    })
}

/// Reads unsigned integers of either byte order.
#[derive(Clone, Copy)]
struct Fields<'a> {
    data: &'a [u8],
    little: bool,
}

impl Fields<'_> {
    fn get(self, at: usize, size: usize) -> Option<u64> {
        let bytes = self.data.get(at..at.checked_add(size)?)?;
        let join = |value, byte: &u8| (value << 8) | u64::from(*byte);
        Some(if self.little {
            bytes.iter().rev().fold(0, join)
        } else {
            bytes.iter().fold(0, join)
        })
    }
}

fn parse_elf(data: &[u8], info: &mut BinaryInfo) {
    if data.len() < 0x34 {
        info.notes.push("truncated ELF header".into());
        return;
    }
    let wide = data[4] == 2;
    let little = data[5] == 1;
    let fields = Fields { data, little };
    info.bitness = Some(if wide { 64 } else { 32 });
    info.endianness = Some(if little { "little" } else { "big" });
    let machine = fields.get(0x12, 2).unwrap_or_default();
    info.architecture = Some(architecture(elf_machine(machine), machine));
    info.pie = Some(fields.get(0x10, 2) == Some(3));
    if wide && data.len() < 0x40 {
        return;
    }
    let (word, table, entry_size, count) = if wide {
        (8, 0x20, 0x36, 0x38)
    } else {
        (4, 0x1C, 0x2A, 0x2C)
    };
    info.entry_point = fields.get(0x18, word);
    let table = Table {
        at: fields.get(table, word).unwrap_or_default(),
        entry_size: fields.get(entry_size, 2).unwrap_or_default(),
        count: fields.get(count, 2).unwrap_or_default(),
        // 32-bit headers keep the flags after the sizes.
        flags_at: if wide { 4 } else { 24 },
    };
    parse_program_headers(fields, &table, info);
}

/// Where the program headers are and how they are laid out.
struct Table {
    at: u64,
    entry_size: u64,
    count: u64,
    flags_at: usize,
}

fn parse_program_headers(fields: Fields, table: &Table, info: &mut BinaryInfo) {
    let length = fields.data.len();
    for index in 0..table.count.min(MAX_PROGRAM_HEADERS) {
        let at = u128::from(table.at) + u128::from(index) * u128::from(table.entry_size);
        let within = |at: &usize| at.saturating_add(table.flags_at.max(8)) <= length;
        let Some(at) = usize::try_from(at).ok().filter(within) else {
            break;
        };
        let Some(flags) = fields.get(at + table.flags_at, 4) else {
            info.notes.push("program header parse error".into());
            break;
        };
        match fields.get(at, 4) {
            Some(PT_GNU_STACK) => info.nx = Some(flags & 1 == 0),
            // Full RELRO also needs DT_BIND_NOW, which is not in the headers.
            Some(PT_GNU_RELRO) => info.relro = Some("partial"),
            _ => {}
        }
    }
}

fn parse_pe(data: &[u8], info: &mut BinaryInfo) {
    let fields = Fields { data, little: true };
    let Some(offset) = fields.get(0x3C, 4) else {
        info.notes.push("truncated DOS header".into());
        return;
    };
    let offset = offset as usize;
    if offset + 24 > data.len() || !data[offset..].starts_with(b"PE\0\0") {
        info.notes.push("no PE signature".into());
        return;
    }
    let machine = fields.get(offset + 4, 2).unwrap_or_default();
    info.architecture = Some(architecture(pe_machine(machine), machine));
    info.endianness = Some("little");
    let optional = offset + 24;
    let Some(magic) = fields.get(optional, 2) else {
        return;
    };
    info.bitness = Some(if magic == 0x20B { 64 } else { 32 });
    info.entry_point = fields.get(optional + 16, 4);
    if let Some(characteristics) = fields.get(optional + 70, 2) {
        info.nx = Some(characteristics & 0x100 != 0);
        info.pie = Some(characteristics & 0x40 != 0);
    }
}

fn read_header(info: &mut BinaryInfo) -> std::io::Result<Vec<u8>> {
    info.size = std::fs::metadata(&info.path)?.len();
    let mut data = Vec::new();
    std::fs::File::open(&info.path)?
        .take(HEADER_BYTES)
        .read_to_end(&mut data)?;
    Ok(data)
}

/// Header summary of the file at `path`; an unreadable file is noted in it.
pub(crate) fn identify_binary(path: &str) -> Result<BinaryInfo, Fail> {
    let mut info = BinaryInfo {
        path: path_text(path),
        format: "unknown",
        ..BinaryInfo::default()
    };
    let data = match read_header(&mut info) {
        Ok(data) => data,
        Err(error) => match ReadError::new(&error, &info.path) {
            ReadError::Os(message) => {
                info.notes.push(format!("read error: {message}"));
                return Ok(info);
            }
            ReadError::Other(_) => {
                return Err(python_error(
                    "ValueError",
                    "stat: embedded null character in path",
                ));
            }
        },
    };
    if let Some((_, format)) = MAGICS.iter().find(|(magic, _)| data.starts_with(magic)) {
        info.format = format;
    }
    match info.format {
        "elf" => parse_elf(&data, &mut info),
        "pe" => parse_pe(&data, &mut info),
        format if format.starts_with("macho") => {
            info.bitness = Some(if format.contains("64") { 64 } else { 32 });
            info.endianness = Some(if format.contains("big") {
                "big"
            } else {
                "little"
            });
            info.architecture = Some("unknown (parse deferred to radare2)".into());
        }
        _ => {}
    }
    Ok(info)
}
