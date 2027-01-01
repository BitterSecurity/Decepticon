//! Produce an opaque byte-for-byte reference for the local restore drill.
//! Reads committed blobs without parsing Markdown or following symlinks.
use std::{
    env,
    io::{self, Write},
    process::Command,
};

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut buf = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        write!(buf, "{byte:02x}").unwrap();
    }
    buf
}

fn git(args: &[&str]) -> Vec<u8> {
    let output = Command::new("git").args(args).output().expect("git");
    assert!(output.status.success(), "git failed during snapshot");
    output.stdout
}

fn main() -> io::Result<()> {
    let revision = env::args().nth(1).expect("commit");
    let tree = git(&["ls-tree", "-rz", "--full-tree", &revision]);
    let mut rows = Vec::new();
    for entry in tree.split(|b| *b == 0).filter(|s| !s.is_empty()) {
        let mut parts = entry.splitn(2, |b| *b == b'\t');
        let meta = parts.next().unwrap();
        let path = parts.next().expect("tree entry");
        if !path.ends_with(b"/SKILL.md") && path != b"SKILL.md" {
            continue;
        }
        let fields: Vec<_> = str::from_utf8(meta).unwrap().split_whitespace().collect();
        assert!(
            matches!(fields[0], "100644" | "100755"),
            "expected regular file"
        );
        let bytes = git(&["cat-file", "blob", fields[2]]);
        rows.push((hex(path), hex(&bytes)));
    }
    assert!(!rows.is_empty(), "no source documents found");
    eprintln!("{} documents at {revision}", rows.len());
    // Distinct paths with identical bytes, an empty file, and non-UTF8 data.
    for (name, data) in [
        ("a", b"\0\xff\r\n".as_slice()),
        ("b", b"\0\xff\r\n"),
        ("empty", b""),
    ] {
        rows.push((hex(name.as_bytes()), hex(data)));
    }
    rows.sort_unstable();
    let mut out = io::BufWriter::new(io::stdout().lock());
    for (path, body) in rows {
        writeln!(out, "{path}\t{body}")?;
    }
    out.flush()
}
