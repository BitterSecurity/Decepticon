//! PostgreSQL text COPY rows. Hex keeps arbitrary bytes out of the framing.
use std::io::{self, Write};

fn hex(out: &mut impl Write, data: &[u8]) -> io::Result<()> {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut buffer = [0; 4096];
    for chunk in data.chunks(buffer.len() / 2) {
        for (pair, &byte) in buffer.as_chunks_mut::<2>().0.iter_mut().zip(chunk) {
            pair[0] = DIGITS[usize::from(byte >> 4)];
            pair[1] = DIGITS[usize::from(byte & 15)];
        }
        out.write_all(&buffer[..chunk.len() * 2])?;
    }
    Ok(())
}

pub(super) fn row(out: &mut impl Write, path: &[u8], body: &[u8]) -> io::Result<()> {
    hex(out, path)?;
    out.write_all(b"\t")?;
    hex(out, body)?;
    out.write_all(b"\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_binary_data_and_empty_fields() {
        let mut out = Vec::new();
        row(&mut out, b"a\t\n", b"\0\xff\r\n\\.").unwrap();
        row(&mut out, b"b", b"").unwrap();
        assert_eq!(out, b"61090a\t00ff0d0a5c2e\n62\t\n");
    }

    #[test]
    fn encodes_across_chunks_and_reports_short_writes() {
        let body: Vec<u8> = (0..=255).cycle().take(4097).collect();
        let mut expected = String::from("61\t");
        for byte in &body {
            use std::fmt::Write;
            write!(expected, "{byte:02x}").unwrap();
        }
        expected.push('\n');
        let mut out = Vec::new();
        row(&mut out, b"a", &body).unwrap();
        assert_eq!(out, expected.as_bytes());
        let mut short = [0; 10];
        assert_eq!(
            row(&mut short.as_mut_slice(), b"a", &body)
                .unwrap_err()
                .kind(),
            io::ErrorKind::WriteZero
        );
    }
}
