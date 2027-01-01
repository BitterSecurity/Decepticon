//! Parse Git's NUL-terminated ls-tree records before staging any documents.
use std::io;

pub(super) struct Document<'a> {
    pub path: &'a [u8],
    pub oid: &'a str,
}

fn invalid() -> io::Error {
    io::Error::other("invalid tree entry")
}

pub(super) fn documents(tree: &[u8], oid_len: usize) -> io::Result<Vec<Document<'_>>> {
    let mut documents = Vec::new();
    let records = tree.strip_suffix(b"\0").ok_or_else(invalid)?;
    for record in records.split(|b| *b == 0) {
        let mut parts = record.splitn(2, |b| *b == b'\t');
        let meta = parts.next().ok_or_else(invalid)?;
        let path = parts.next().filter(|p| !p.is_empty()).ok_or_else(invalid)?;
        if path != b"SKILL.md" && !path.ends_with(b"/SKILL.md") {
            continue;
        }
        let fields: Vec<_> = meta.split(|b| *b == b' ').collect();
        let [b"100644" | b"100755", b"blob", oid] = fields.as_slice() else {
            return Err(io::Error::other("source must be a regular file"));
        };
        if oid.len() != oid_len || !oid.iter().all(u8::is_ascii_hexdigit) {
            return Err(invalid());
        }
        documents.push(Document {
            path,
            oid: str::from_utf8(oid).map_err(|_| invalid())?,
        });
    }
    if documents.is_empty() {
        return Err(io::Error::other("empty snapshot refused"));
    }
    Ok(documents)
}

#[cfg(test)]
mod tests {
    use super::documents;

    #[test]
    fn preserves_path_bytes_and_accepts_both_object_formats() {
        for len in [40, 64] {
            let id = "a".repeat(len);
            let mut tree = format!("100644 blob {id}\tREADME\x00100755 blob {id}\t").into_bytes();
            tree.extend_from_slice(b"\xff\t\n/SKILL.md\0");
            let rows = documents(&tree, len).unwrap();
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].path, b"\xff\t\n/SKILL.md");
            assert_eq!(rows[0].oid, id);
        }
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
            let err = documents(tree.as_bytes(), 40).err().unwrap();
            assert!(!err.to_string().contains("private"));
        }
    }
}
