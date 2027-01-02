//! Anonymous installation identity for an already enabled telemetry client.
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::Path;
use uuid::{Uuid, Variant, Version};

const MAX_ID_FILE_BYTES: u64 = 64;

// Both Python and Rust store a hyphenated random UUID, sometimes with a newline.
fn parse(raw: &str) -> Option<&str> {
    let value = raw.trim();
    let id = Uuid::parse_str(value).ok()?;
    (value.len() == 36
        && id.get_variant() == Variant::RFC4122
        && id.get_version() == Some(Version::Random))
    .then_some(value)
}

fn read(path: &Path) -> Option<String> {
    #[cfg(unix)]
    let file = {
        use rustix::fs::{Mode, OFlags};
        let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK;
        File::from(rustix::fs::open(path, flags, Mode::empty()).ok()?)
    };
    #[cfg(not(unix))]
    let file = {
        if !path.symlink_metadata().ok()?.is_file() {
            return None;
        }
        File::open(path).ok()?
    };
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut raw = String::new();
    file.take(MAX_ID_FILE_BYTES + 1)
        .read_to_string(&mut raw)
        .ok()?;
    if raw.len() as u64 > MAX_ID_FILE_BYTES {
        return None;
    }
    parse(&raw).map(str::to_owned)
}

pub(super) fn load(directory: &Path) -> String {
    let path = directory.join("install_id");
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    // Existing files belong to the user. Never repair or truncate one on read.
    // Keep the ephemeral fallback even when the directory is read-only.
    let _ = fs::create_dir_all(directory);
    match options.open(&path) {
        Ok(mut file) => {
            let id = Uuid::new_v4().to_string();
            let _ = file.write_all(id.as_bytes());
            id
        }
        Err(_) => read(&path).unwrap_or_else(|| Uuid::new_v4().to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "1e9a73a6-c8bd-4e1e-be02-78f4b11de4e1";

    #[test]
    fn preserves_a_python_id_and_mints_once_for_new_installs() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("telemetry");
        let first = load(&dir);
        assert_eq!(parse(&first), Some(first.as_str()));
        assert_eq!(load(&dir), first);
        let file = dir.join("install_id");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(file.metadata().unwrap().permissions().mode() & 0o077, 0);
        }
        let original = format!("{ID}\r\n");
        fs::write(&file, &original).unwrap();
        assert_eq!(load(&dir), ID);
        assert_eq!(fs::read_to_string(file).unwrap(), original);
    }

    #[test]
    fn corrupt_files_are_preserved_and_never_become_identifiers() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("install_id");
        for raw in [
            b"private-test-marker".to_vec(),
            vec![],
            vec![0xff],
            Uuid::nil().to_string().into_bytes(),
            ID.replace("-4", "-1").into_bytes(),
            format!("{ID}{}", " ".repeat(29)).into_bytes(),
        ] {
            fs::write(&file, &raw).unwrap();
            let id = load(dir.path());
            assert_eq!(parse(&id), Some(id.as_str()));
            assert_ne!(id, ID);
            assert_ne!(load(dir.path()), id);
            assert_eq!(fs::read(&file).unwrap(), raw);
        }
    }

    #[test]
    fn a_directory_in_place_of_the_file_is_left_intact() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("install_id");
        fs::create_dir(&file).unwrap();
        assert_ne!(load(dir.path()), load(dir.path()));
        assert!(file.is_dir());
    }

    #[cfg(unix)]
    #[test]
    fn ignores_linked_identifiers_and_leaves_the_target_alone() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("other");
        fs::write(&target, ID).unwrap();
        std::os::unix::fs::symlink(&target, dir.path().join("install_id")).unwrap();
        assert_ne!(load(dir.path()), ID);
        assert_eq!(fs::read_to_string(target).unwrap(), ID);
    }
}
