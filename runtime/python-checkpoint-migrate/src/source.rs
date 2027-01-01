//! Filesystem access for offline source inventories and private working copies.
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use super::{
    SourceFile, hex,
    manifest::{OPS, SHARDS},
};

pub(super) struct SourceStore {
    pub(super) dir: PathBuf,
    pub(super) files: Vec<SourceFile>,
}

pub(super) fn open_source(source: &Path) -> io::Result<SourceStore> {
    let dir = resolve_store(source)?;
    let mut files = Vec::new();
    for entry in fs::read_dir(&dir)? {
        let entry = entry?;
        let path = entry.path();
        if !entry.file_type()?.is_file() {
            return Err(io::Error::other("SOURCE contains a non-regular entry"));
        }
        let name = entry
            .file_name()
            .into_string()
            .map_err(|_| io::Error::other("SOURCE contains a non-UTF-8 file name"))?;
        let (sha256, bytes) = file_digest(&path)?;
        files.push(SourceFile {
            name,
            bytes,
            sha256,
        });
    }
    // Validate the inventory actually read, even if entries disappeared after discovery.
    if !files.iter().any(|file| file.name == OPS) {
        return Err(io::Error::other("missing ops file"));
    }
    if !files
        .iter()
        .any(|file| SHARDS.contains(&file.name.as_str()))
    {
        return Err(io::Error::other("missing checkpoint shard"));
    }
    files.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(SourceStore { dir, files })
}

fn resolve_store(source: &Path) -> io::Result<PathBuf> {
    let source = std::path::absolute(source)?;
    if looks_like_store(&source)? {
        return Ok(source);
    }
    let nested = source.join(".langgraph_api");
    if looks_like_store(&nested)? {
        return Ok(nested);
    }
    Err(io::Error::other(
        "SOURCE is not a stopped .langgraph_api store",
    ))
}

fn looks_like_store(dir: &Path) -> io::Result<bool> {
    // Check parents before probing markers inside a direct or nested store.
    for ancestor in dir.ancestors().collect::<Vec<_>>().into_iter().rev() {
        match fs::symlink_metadata(ancestor) {
            Ok(entry) if entry.is_symlink() => {
                return Err(io::Error::other("SOURCE path contains a symlink"));
            }
            Ok(entry) if !entry.is_dir() => return Ok(false),
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(error),
        }
    }
    // A marker link must be rejected by open_source, never followed here.
    let present = |name: &str| match fs::symlink_metadata(dir.join(name)) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    };
    if present(OPS)? {
        for name in SHARDS {
            if present(name)? {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

pub(super) fn refuse_live(store: &SourceStore) -> io::Result<()> {
    for file in &store.files {
        if file.name.ends_with(".pckl.tmp") || file.name.ends_with(".tmp") {
            return Err(io::Error::other("SOURCE is live; stop writers first"));
        }
    }
    if store.dir.join(".langgraph_checkpoint.1.pckl.tmp").exists() {
        return Err(io::Error::other("SOURCE is live; stop writers first"));
    }
    if live_writer_present(&store.dir)? {
        return Err(io::Error::other("SOURCE is live; stop writers first"));
    }
    Ok(())
}

fn live_writer_present(store: &Path) -> io::Result<bool> {
    let store = fs::canonicalize(store)?;
    let parent = store
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| *name == ".langgraph_api")
        .and_then(|_| store.parent().map(Path::to_path_buf));
    let proc = Path::new("/proc");
    if !proc.is_dir() {
        return Ok(false);
    }
    for entry in fs::read_dir(proc)? {
        let entry = entry?;
        let pid = entry.file_name();
        let Some(pid) = pid.to_str() else {
            continue;
        };
        if !pid.bytes().all(|byte| byte.is_ascii_digit()) {
            continue;
        }
        let base = proc.join(pid);
        if let Ok(cwd) = fs::read_link(base.join("cwd"))
            && (cwd == store || parent.as_ref().is_some_and(|path| cwd == *path))
        {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(super) fn hashes(store: &SourceStore) -> BTreeMap<String, String> {
    store
        .files
        .iter()
        .map(|file| (file.name.clone(), file.sha256.clone()))
        .collect()
}

pub(super) fn copy_store(source: &Path, dest: &Path) -> io::Result<()> {
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        if !entry.file_type()?.is_file() {
            return Err(io::Error::other("SOURCE contains a non-regular entry"));
        }
        let copied = dest.join(entry.file_name());
        fs::copy(entry.path(), &copied)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&copied, fs::Permissions::from_mode(0o600))?;
        }
    }
    Ok(())
}

fn file_digest(path: &Path) -> io::Result<(String, u64)> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut bytes = 0_u64;
    let mut buffer = [0_u8; 128 * 1024];
    loop {
        let count = file.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        hasher.update(&buffer[..count]);
        bytes += count as u64;
    }
    Ok((hex(&hasher.finalize()), bytes))
}
