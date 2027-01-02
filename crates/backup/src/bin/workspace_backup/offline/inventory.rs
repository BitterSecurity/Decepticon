//! Walk a workspace or verify a V1 backup, optionally copying entries into a private stage.
use super::filesystem::{
    create_file, directory, mode, names, preserve, read_file, stat_at, unchanged,
};
use super::manifest::{self, Entries, child_key, record};
use super::{MANIFEST, PRIVATE, WORKSPACE, check_interrupted};
use rustix::fd::OwnedFd;
use rustix::fs::{self, FileType, Mode, Stat};
use sha2::{Digest, Sha256};
use std::ffi::OsStr;
use std::io::{self, Read, Write};

const MAX_DEPTH: usize = 1024;

#[derive(Default, PartialEq, Eq)]
pub(super) struct Counts {
    pub(super) regular_files: u64,
    pub(super) directories: u64,
    pub(super) total_bytes: u64,
}

#[derive(PartialEq, Eq)]
pub(super) struct Inventory {
    pub(super) manifest: String,
    pub(super) counts: Counts,
}

fn digest(
    source: &OwnedFd,
    target: Option<&OwnedFd>,
    name: &OsStr,
    info: &Stat,
) -> io::Result<String> {
    let mut input = read_file(source, name, info)?;
    let mut output = target.map(|dir| create_file(dir, name)).transpose()?;
    let mut hash = Sha256::new();
    let mut buffer = vec![0; 128 * 1024];
    loop {
        check_interrupted()?;
        let count = match input.read(&mut buffer) {
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            result => result?,
        };
        if count == 0 {
            break;
        }
        hash.update(&buffer[..count]);
        if let Some(output) = &mut output {
            output.write_all(&buffer[..count])?;
        }
    }
    unchanged(info, input, name)?;
    if let Some(output) = output {
        preserve(output, info)?;
    }
    Ok(format!("{:x}", hash.finalize()))
}

// Python sorts by code point and represents undecodable filename bytes using surrogateescape.
fn walk(
    source: &OwnedFd,
    target: Option<&OwnedFd>,
    path: Vec<u32>,
    before: &Stat,
    entries: &mut Entries,
    counts: &mut Counts,
    depth: usize,
) -> io::Result<()> {
    if depth > MAX_DEPTH || mode(before).intersects(Mode::SUID | Mode::SGID) {
        return Err(io::Error::other(
            "directory is too deep or has set-ID permissions",
        ));
    }
    for name in names(source)? {
        check_interrupted()?;
        let info = stat_at(source, &name)?;
        if info.st_dev != before.st_dev || mode(&info).intersects(Mode::SUID | Mode::SGID) {
            return Err(io::Error::other(format!(
                "unsafe filesystem entry: {name:?}"
            )));
        }
        let key = child_key(&path, &name);
        match FileType::from_raw_mode(info.st_mode) {
            FileType::Directory => {
                let directory_fd = directory(source, &name)?;
                unchanged(&info, &directory_fd, &name)?;
                let output = target
                    .map(|dir| {
                        fs::mkdirat(dir, name.as_os_str(), PRIVATE)?;
                        directory(dir, &name)
                    })
                    .transpose()?;
                walk(
                    &directory_fd,
                    output.as_ref(),
                    key,
                    &info,
                    entries,
                    counts,
                    depth + 1,
                )?;
            }
            FileType::RegularFile if info.st_nlink == 1 => {
                let sha = digest(source, target, &name, &info)?;
                entries.insert(key, record(&info, "file", Some(sha)));
                counts.regular_files = counts
                    .regular_files
                    .checked_add(1)
                    .ok_or_else(|| io::Error::other("too many regular files in workspace"))?;
                counts.total_bytes = counts
                    .total_bytes
                    .checked_add(
                        u64::try_from(info.st_size)
                            .map_err(|_| io::Error::other("negative regular file size"))?,
                    )
                    .ok_or_else(|| io::Error::other("workspace byte count overflow"))?;
            }
            _ => {
                return Err(io::Error::other(format!(
                    "unsupported filesystem entry: {name:?}"
                )));
            }
        }
    }
    unchanged(before, source, ".")?;
    if let Some(target) = target {
        preserve(target, before)?;
    }
    entries.insert(path, record(before, "directory", None));
    counts.directories = counts
        .directories
        .checked_add(1)
        .ok_or_else(|| io::Error::other("too many directories in workspace"))?;
    Ok(())
}

pub(super) fn workspace(source: &OwnedFd, target: Option<&OwnedFd>) -> io::Result<Inventory> {
    let mut entries = Entries::new();
    let mut counts = Counts::default();
    walk(
        source,
        target,
        vec![u32::from(b'.')],
        &fs::fstat(source)?,
        &mut entries,
        &mut counts,
        0,
    )?;
    let manifest = manifest::encode(entries);
    Ok(Inventory { manifest, counts })
}

pub(super) fn bundle(bundle: &OwnedFd, target: Option<&OwnedFd>) -> io::Result<Inventory> {
    let before = fs::fstat(bundle)?;
    let mut children = names(bundle)?;
    children.sort_unstable();
    if children != [MANIFEST, WORKSPACE] {
        return Err(io::Error::other(
            "backup must contain workspace/ and manifest.json",
        ));
    }
    let tree = directory(bundle, WORKSPACE)?;
    let info = stat_at(bundle, MANIFEST)?;
    if fs::fstat(&tree)?.st_dev != before.st_dev
        || info.st_dev != before.st_dev
        || info.st_nlink != 1
        || FileType::from_raw_mode(info.st_mode) != FileType::RegularFile
        || mode(&info).intersects(Mode::SUID | Mode::SGID)
    {
        return Err(io::Error::other("unsafe workspace or manifest in backup"));
    }
    let manifest = workspace(&tree, target)?;
    let file = read_file(bundle, OsStr::new(MANIFEST), &info)?;
    let mut bytes = Vec::new();
    (&file)
        .take(manifest.manifest.len() as u64 + 1)
        .read_to_end(&mut bytes)?;
    manifest::verify(&bytes, &manifest.manifest)?;
    unchanged(&info, file, MANIFEST)?;
    unchanged(&before, bundle, ".")?;
    Ok(manifest)
}
