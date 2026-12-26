//! Candidate ROP gadgets: the raw bytes that end in a return opcode.

use std::collections::HashSet;

use quantum_agent_harness::prelude::Fail;
use serde_json::{Value, json};

use crate::python_tool::python_error;

#[derive(Clone, Debug)]
pub(super) struct RopGadget<'a> {
    offset: i64,
    bytes: &'a [u8],
    ret_opcode: u8,
}

impl RopGadget<'_> {
    pub(super) fn to_json(&self) -> Value {
        json!({
            "offset": format!("0x{:x}", self.offset),
            "hex": data_encoding::HEXLOWER.encode(self.bytes),
            "length": self.bytes.len(),
            "ret": format!("0x{:02x}", self.ret_opcode),
        })
    }
}

/// Distinct byte runs of up to `max_length` bytes before each return opcode.
/// A negative length starts past the opcode and leaves an empty run, as the
/// Python slice does.
pub(super) fn find_rop_gadgets(data: &[u8], max_length: i64) -> Vec<RopGadget<'_>> {
    let mut seen = HashSet::new();
    let mut gadgets = Vec::new();
    for (at, byte) in data.iter().enumerate() {
        if !matches!(byte, 0xC2 | 0xC3 | 0xCA | 0xCB) {
            continue;
        }
        let offset = (at as i64).saturating_sub(max_length).max(0);
        let start = usize::try_from(offset).unwrap_or(at + 1).min(at + 1);
        let bytes = &data[start..=at];
        if seen.insert(bytes) {
            gadgets.push(RopGadget {
                offset,
                bytes,
                ret_opcode: *byte,
            });
        }
    }
    gadgets
}

/// Python `bytes.fromhex`: pairs of digits, with ASCII space between pairs.
fn from_hex(text: &str) -> Result<Vec<u8>, Fail> {
    let invalid = |at: usize| {
        python_error(
            "ValueError",
            format!("non-hexadecimal number found in fromhex() arg at position {at}"),
        )
    };
    if let Some(at) = text.chars().position(|ch| !ch.is_ascii()) {
        return Err(invalid(at));
    }
    let digit = |at: usize| {
        text.as_bytes()
            .get(at)
            .and_then(|byte| char::from(*byte).to_digit(16))
            .ok_or_else(|| invalid(at))
    };
    let mut bytes = Vec::new();
    let mut at = 0;
    loop {
        while matches!(text.as_bytes().get(at), Some(b' ' | b'\t'..=b'\r')) {
            at += 1;
        }
        if at >= text.len() {
            return Ok(bytes);
        }
        bytes.push((digit(at)? * 16 + digit(at + 1)?) as u8);
        at += 2;
    }
}

/// Keeps the gadgets that contain the bytes written in `pattern_hex`.
pub(super) fn filter_gadgets_by_pattern<'a>(
    gadgets: Vec<RopGadget<'a>>,
    pattern_hex: &str,
) -> Result<Vec<RopGadget<'a>>, Fail> {
    let pattern = from_hex(pattern_hex)?;
    let matches = |bytes: &[u8]| {
        pattern.is_empty() || bytes.windows(pattern.len()).any(|part| part == pattern)
    };
    Ok(gadgets
        .into_iter()
        .filter(|gadget| matches(gadget.bytes))
        .collect())
}
