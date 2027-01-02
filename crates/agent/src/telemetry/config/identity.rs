//! Anonymous installation identity for an already enabled telemetry client.
use super::local_files::LocalFiles;
use std::io::{Read, Write};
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

fn read(directory: &LocalFiles) -> Option<String> {
    let file = directory.open_regular("install_id")?;
    let mut raw = String::new();
    file.take(MAX_ID_FILE_BYTES + 1)
        .read_to_string(&mut raw)
        .ok()?;
    if raw.len() as u64 > MAX_ID_FILE_BYTES {
        return None;
    }
    parse(&raw).map(str::to_owned)
}

pub(super) fn load(directory: &LocalFiles) -> String {
    // Existing files belong to the user. Never repair or truncate one on read.
    // Keep the ephemeral fallback even when the directory is read-only.
    match directory.create_new("install_id") {
        Ok(mut file) => {
            let id = Uuid::new_v4().to_string();
            let _ = file.write_all(id.as_bytes());
            id
        }
        Err(_) => read(directory).unwrap_or_else(|| Uuid::new_v4().to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    const ID: &str = "1e9a73a6-c8bd-4e1e-be02-78f4b11de4e1";

    #[test]
    fn preserves_a_python_id_and_mints_once_for_new_installs() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("telemetry");
        let files = LocalFiles::open(root.path(), true).unwrap().unwrap();
        let first = load(&files);
        assert_eq!(parse(&first), Some(first.as_str()));
        assert_eq!(load(&files), first);
        let file = dir.join("install_id");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(file.metadata().unwrap().permissions().mode() & 0o077, 0);
        }
        let original = format!("{ID}\r\n");
        fs::write(&file, &original).unwrap();
        assert_eq!(load(&files), ID);
        assert_eq!(fs::read_to_string(file).unwrap(), original);
    }

    #[test]
    fn corrupt_files_are_preserved_and_never_become_identifiers() {
        let root = tempfile::tempdir().unwrap();
        let files = LocalFiles::open(root.path(), true).unwrap().unwrap();
        let file = root.path().join("telemetry/install_id");
        for raw in [
            b"private-test-marker".to_vec(),
            vec![],
            vec![0xff],
            Uuid::nil().to_string().into_bytes(),
            ID.replace("-4", "-1").into_bytes(),
            format!("{ID}{}", " ".repeat(29)).into_bytes(),
        ] {
            fs::write(&file, &raw).unwrap();
            let id = load(&files);
            assert_eq!(parse(&id), Some(id.as_str()));
            assert_ne!(id, ID);
            assert_ne!(load(&files), id);
            assert_eq!(fs::read(&file).unwrap(), raw);
        }
    }

    #[test]
    fn a_directory_in_place_of_the_file_is_left_intact() {
        let root = tempfile::tempdir().unwrap();
        let files = LocalFiles::open(root.path(), true).unwrap().unwrap();
        let file = root.path().join("telemetry/install_id");
        fs::create_dir(&file).unwrap();
        assert_ne!(load(&files), load(&files));
        assert!(file.is_dir());
    }

    #[cfg(unix)]
    #[test]
    fn ignores_linked_identifiers_and_leaves_the_target_alone() {
        let root = tempfile::tempdir().unwrap();
        let files = LocalFiles::open(root.path(), true).unwrap().unwrap();
        let target = root.path().join("other");
        fs::write(&target, ID).unwrap();
        std::os::unix::fs::symlink(&target, root.path().join("telemetry/install_id")).unwrap();
        assert_ne!(load(&files), ID);
        assert_eq!(fs::read_to_string(target).unwrap(), ID);
    }
}
