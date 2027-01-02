//! V1 manifest encoding. Preserve key order, byte escapes, whitespace and final newline.
use super::filesystem::mode;
use rustix::fs::Stat;
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fmt::Write as _;
use std::io;
use std::os::unix::ffi::OsStrExt;

pub(super) type Entries = BTreeMap<Vec<u32>, String>;

pub(super) fn child_key(path: &[u32], name: &OsStr) -> Vec<u32> {
    let mut key = if path == [u32::from(b'.')] {
        Vec::new()
    } else {
        path.to_vec()
    };
    if !key.is_empty() {
        key.push(u32::from(b'/'));
    }
    for chunk in name.as_bytes().utf8_chunks() {
        key.extend(chunk.valid().chars().map(u32::from));
        key.extend(chunk.invalid().iter().map(|byte| 0xdc00 + u32::from(*byte)));
    }
    key
}

fn json_key(output: &mut String, path: Vec<u32>) {
    output.push('"');
    for point in path {
        match point {
            8 => output.push_str(r"\b"),
            9 => output.push_str(r"\t"),
            10 => output.push_str(r"\n"),
            12 => output.push_str(r"\f"),
            13 => output.push_str(r"\r"),
            34 => output.push_str(r#"\""#),
            92 => output.push_str(r"\\"),
            32..=126 => output.push(point as u8 as char),
            0..=0xffff => write!(output, "\\u{point:04x}").unwrap(),
            _ => {
                let offset = point - 0x10000;
                write!(
                    output,
                    "\\u{:04x}\\u{:04x}",
                    0xd800 + (offset >> 10),
                    0xdc00 + (offset & 0x3ff)
                )
                .unwrap();
            }
        }
    }
    output.push('"');
}

pub(super) fn record(info: &Stat, kind: &str, digest: Option<String>) -> String {
    let mtime = i128::from(info.st_mtime) * 1_000_000_000 + i128::from(info.st_mtime_nsec);
    let mut entry = format!(
        r#"{{"kind": "{kind}", "mode": {}, "mtime_ns": {mtime}"#,
        mode(info).bits()
    );
    if let Some(digest) = digest {
        write!(entry, r#", "sha256": "{digest}""#).unwrap();
    }
    entry.push('}');
    entry
}

pub(super) fn encode(entries: Entries) -> String {
    let mut manifest = String::from(r#"{"entries": {"#);
    for (index, (path, entry)) in entries.into_iter().enumerate() {
        if index > 0 {
            manifest.push_str(", ");
        }
        json_key(&mut manifest, path);
        manifest.push_str(": ");
        manifest.push_str(&entry);
    }
    manifest.push_str("}, \"version\": 1}\n");
    manifest
}

pub(super) fn verify(bytes: &[u8], expected: &str) -> io::Result<()> {
    if bytes != expected.as_bytes() {
        return Err(io::Error::other(
            "backup workspace does not match its manifest",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn v1_keys_preserve_raw_bytes_and_unicode_order() {
        let root = [u32::from(b'.')];
        let nested = child_key(&root, OsStr::new("dir"));
        let entries = Entries::from([
            (child_key(&root, OsStr::new("🙂")), "{}".into()),
            (
                child_key(&nested, OsStr::from_bytes(b"\xff\n")),
                "{}".into(),
            ),
            (child_key(&root, OsStr::new("\u{e000}")), "{}".into()),
        ]);
        assert_eq!(
            encode(entries),
            concat!(
                r#"{"entries": {"dir/\udcff\n": {}, "\ue000": {}, "\ud83d\ude42": {}}, "version": 1}"#,
                "\n"
            )
        );
    }

    #[test]
    fn verification_requires_exact_bytes() {
        let expected = encode(Entries::new());
        verify(expected.as_bytes(), &expected).unwrap();
        for bytes in [
            expected.trim_end(),
            &format!("{expected} "),
            &expected.replace('1', "2"),
        ] {
            assert_eq!(
                verify(bytes.as_bytes(), &expected).unwrap_err().to_string(),
                "backup workspace does not match its manifest"
            );
        }
    }
}
