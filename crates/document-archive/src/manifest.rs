//! Parse Git's NUL-terminated ls-tree records before staging any documents.
use std::io;

pub(super) struct Document<'a> {
    pub path: &'a [u8],
    pub oid: &'a str,
}

fn invalid() -> io::Error {
    io::Error::other("invalid tree entry")
}

// A raw, NUL-delimited diff from the empty tree has one header and
// one path per addition. Preserve modes and object IDs as well as names.
#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct Entry<'a> {
    path: &'a [u8],
    mode: &'a [u8],
    oid: &'a [u8],
}

fn additions(raw: &[u8], oid_len: usize) -> io::Result<Vec<Entry<'_>>> {
    let mut fields = raw
        .strip_suffix(b"\0")
        .ok_or_else(invalid)?
        .split(|b| *b == 0);
    let mut entries = Vec::new();
    while let Some(header) = fields.next() {
        let parts: Vec<_> = header.split(|b| *b == b' ').collect();
        let [b":000000", mode, zero, oid, b"A"] = parts.as_slice() else {
            return Err(invalid());
        };
        if zero.len() != oid_len || !zero.iter().all(|b| *b == b'0') {
            return Err(invalid());
        }
        let path = fields
            .next()
            .filter(|p| !p.is_empty())
            .ok_or_else(invalid)?;
        entries.push(Entry { path, mode, oid });
    }
    Ok(entries)
}

pub(super) fn documents<'a>(
    tree: &'a [u8],
    inventory: &[u8],
    oid_len: usize,
) -> io::Result<Vec<Document<'a>>> {
    let mut actual = Vec::new();
    let mut documents = Vec::new();
    let records = tree.strip_suffix(b"\0").ok_or_else(invalid)?;
    for record in records.split(|b| *b == 0) {
        let mut parts = record.splitn(2, |b| *b == b'\t');
        let meta = parts.next().ok_or_else(invalid)?;
        let path = parts.next().filter(|p| !p.is_empty()).ok_or_else(invalid)?;
        let fields: Vec<_> = meta.split(|b| *b == b' ').collect();
        let [mode, kind, oid] = fields.as_slice() else {
            return Err(invalid());
        };
        if oid.len() != oid_len || !oid.iter().all(u8::is_ascii_hexdigit) {
            return Err(invalid());
        }
        actual.push(Entry { path, mode, oid });
        if path != b"SKILL.md" && !path.ends_with(b"/SKILL.md") {
            continue;
        }
        if !matches!(*mode, b"100644" | b"100755") || *kind != b"blob" {
            return Err(io::Error::other("source must be a regular file"));
        }
        documents.push(Document {
            path,
            oid: str::from_utf8(oid).map_err(|_| invalid())?,
        });
    }
    // Diff order may be configured locally. Compare raw path bytes including
    // multiplicity so that duplicating a record cannot mask a missing one.
    let mut expected = additions(inventory, oid_len)?;
    actual.sort_unstable();
    expected.sort_unstable();
    if actual != expected {
        return Err(io::Error::other("source inventory mismatch"));
    }
    if documents.is_empty() {
        return Err(io::Error::other("empty snapshot refused"));
    }
    Ok(documents)
}

#[cfg(test)]
mod tests {
    use super::documents;

    fn addition(mode: &str, oid: &str, path: &[u8]) -> Vec<u8> {
        let mut record = format!(":000000 {mode} {} {oid} A\0", "0".repeat(oid.len())).into_bytes();
        record.extend_from_slice(path);
        record.push(0);
        record
    }

    #[test]
    fn preserves_path_bytes_and_accepts_both_object_formats() {
        for len in [40, 64] {
            let id = "a".repeat(len);
            let mut tree = format!("100644 blob {id}\tREADME\x00100755 blob {id}\t").into_bytes();
            tree.extend_from_slice(b"\xff\t\n/SKILL.md\0");
            let mut raw = addition("100755", &id, b"\xff\t\n/SKILL.md");
            raw.extend(addition("100644", &id, b"README"));
            let rows = documents(&tree, &raw, len).unwrap();
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].path, b"\xff\t\n/SKILL.md");
            assert_eq!(rows[0].oid, id);
        }
    }

    #[test]
    fn complete_records_must_match_the_independent_inventory() {
        let id = "a".repeat(40);
        let first = format!("100644 blob {id}\tSKILL.md\0");
        let both = format!("{first}100644 blob {id}\tprivate/SKILL.md\0");
        let mut raw = addition("100644", &id, b"SKILL.md");
        assert!(documents(both.as_bytes(), &raw, 40).is_err());
        raw.extend(addition("100644", &id, b"private/SKILL.md"));
        let expected = raw.as_slice();
        assert_eq!(documents(both.as_bytes(), expected, 40).unwrap().len(), 2);
        for tree in [
            both.replacen(&id, &"b".repeat(40), 1),
            both.replacen("100644", "100755", 1),
            first.clone(),
            first.repeat(2),
            both.replace("private", "other"),
        ] {
            let err = documents(tree.as_bytes(), expected, 40).err().unwrap();
            assert_eq!(err.to_string(), "source inventory mismatch");
        }
        assert!(documents(both.as_bytes(), &raw[..raw.len() - 1], 40).is_err());
        assert!(documents(both.as_bytes(), b"SKILL.md\0private/SKILL.md", 40).is_err());
    }

    #[test]
    fn refuses_partial_or_malformed_records_even_after_valid_input() {
        let head = format!("100644 blob {}\tSKILL.md\0", "a".repeat(40));
        for tail in [
            "100644 blob abc\tprivate/SKILL.m",
            "\0",
            "100644 blob abc\tprivate/SKILL.md\0",
            "120000 blob abc\tprivate/SKILL.md\0",
            "100644 blob abc\t\0",
        ] {
            let tree = format!("{head}{tail}");
            let err = documents(tree.as_bytes(), b"SKILL.md\0", 40).err().unwrap();
            assert!(!err.to_string().contains("private"));
        }
    }
}
