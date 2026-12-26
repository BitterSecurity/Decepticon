//! `Content-Encoding: gzip` and `deflate`, as httpx decodes them with zlib.

use miniz_oxide::inflate::TINFLStatus;
use miniz_oxide::inflate::core::{DecompressorOxide, decompress, inflate_flags};
use quantum_agent_harness::prelude::Fail;

use crate::python_tool::python_error;

fn error(reason: &str) -> Fail {
    python_error(
        "DecodingError",
        format!("Error -3 while decompressing data: {reason}"),
    )
}

/// Undo the codings, last first. Unknown codings are left alone.
pub(super) fn decode(headers: &[(String, String)], mut body: Vec<u8>) -> Result<Vec<u8>, Fail> {
    let codings: Vec<&str> = headers
        .iter()
        .filter(|(name, _)| name == "content-encoding")
        .flat_map(|(_, value)| value.split(','))
        .map(str::trim)
        .collect();
    for coding in codings.into_iter().rev() {
        body = match coding.to_ascii_lowercase().as_str() {
            "gzip" => gunzip(&body)?,
            "deflate" => match zlib(&body) {
                Ok(body) => body,
                Err(_) => raw(&body)?.0,
            },
            _ => body,
        };
    }
    Ok(body)
}

/// Inflate a raw stream. Returns the output and, once the stream has ended, the
/// input after it; a stream cut short gives what there is, as zlib does.
fn raw(input: &[u8]) -> Result<(Vec<u8>, Option<&[u8]>), Fail> {
    let mut state = DecompressorOxide::new();
    let mut out = vec![0; input.len().saturating_mul(2).max(1024)];
    let (mut read, mut written) = (0, 0);
    loop {
        let flags = inflate_flags::TINFL_FLAG_USING_NON_WRAPPING_OUTPUT_BUF
            | inflate_flags::TINFL_FLAG_HAS_MORE_INPUT;
        let (status, consumed, produced) =
            decompress(&mut state, &input[read..], &mut out, written, flags);
        read += consumed;
        written += produced;
        match status {
            TINFLStatus::HasMoreOutput => out.resize(out.len().saturating_mul(2), 0),
            TINFLStatus::Done => {
                out.truncate(written);
                return Ok((out, Some(&input[read..])));
            }
            TINFLStatus::NeedsMoreInput | TINFLStatus::FailedCannotMakeProgress => {
                out.truncate(written);
                return Ok((out, None));
            }
            _ => return Err(error(block_error(input))),
        }
    }
}

/// zlib's reason when the first block is at fault, else its most common one.
fn block_error(input: &[u8]) -> &'static str {
    match input.first().map(|byte| byte >> 1 & 3) {
        Some(0) => "invalid stored block lengths",
        Some(3) => "invalid block type",
        _ => "invalid distance too far back",
    }
}

fn zlib(input: &[u8]) -> Result<Vec<u8>, Fail> {
    let Some((header, rest)) = input.split_at_checked(2) else {
        return Ok(Vec::new());
    };
    let check = u16::from_be_bytes([header[0], header[1]]);
    if check % 31 != 0 || header[0] & 0x0f != 8 || header[0] >> 4 > 7 || header[1] & 0x20 != 0 {
        return Err(error("incorrect header check"));
    }
    let (out, tail) = raw(rest)?;
    if let Some(sum) = tail.and_then(|tail| tail.first_chunk::<4>())
        && u32::from_be_bytes(*sum) != adler32(&out)
    {
        return Err(error("incorrect data check"));
    }
    Ok(out)
}

fn adler32(data: &[u8]) -> u32 {
    let (low, high) = data.iter().fold((1, 0), |(low, high), byte| {
        let low = (low + u32::from(*byte)) % 65_521;
        (low, (high + low) % 65_521)
    });
    high << 16 | low
}

fn crc32(data: &[u8]) -> u32 {
    !data.iter().fold(u32::MAX, |crc, byte| {
        (0..8).fold(crc ^ u32::from(*byte), |crc, _| {
            crc >> 1 ^ (0xedb8_8320 & (crc & 1).wrapping_neg())
        })
    })
}

fn gunzip(input: &[u8]) -> Result<Vec<u8>, Fail> {
    if !b"\x1f\x8b".starts_with(&input[..input.len().min(2)]) {
        return Err(error("incorrect header check"));
    }
    if input.get(2).is_some_and(|method| *method != 8) {
        return Err(error("unknown compression method"));
    }
    if input.get(3).is_some_and(|flags| flags & 0xe0 != 0) {
        return Err(error("unknown header flags set"));
    }
    let Some(data) = gzip_data(input) else {
        return Ok(Vec::new());
    };
    let (out, tail) = raw(data)?;
    let Some(tail) = tail else { return Ok(out) };
    let word = |at: usize| {
        let bytes = tail.get(at..)?.first_chunk::<4>()?;
        Some(u32::from_le_bytes(*bytes))
    };
    if word(0).is_some_and(|sum| sum != crc32(&out)) {
        return Err(error("incorrect data check"));
    }
    if word(4).is_some_and(|length| length != out.len() as u32) {
        return Err(error("incorrect length check"));
    }
    Ok(out)
}

/// What follows the gzip header, or `None` while the header is incomplete.
fn gzip_data(input: &[u8]) -> Option<&[u8]> {
    let flags = *input.get(3)?;
    let mut data = input.get(10..)?;
    if flags & 4 != 0 {
        let length = u16::from_le_bytes(*data.first_chunk::<2>()?);
        data = data.get(2 + usize::from(length)..)?;
    }
    for text in [8, 16] {
        if flags & text != 0 {
            let end = data.iter().position(|byte| *byte == 0)?;
            data = &data[end + 1..];
        }
    }
    if flags & 2 != 0 {
        data = data.get(2..)?;
    }
    Some(data)
}
