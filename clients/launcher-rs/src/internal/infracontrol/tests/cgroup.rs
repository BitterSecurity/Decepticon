use std::path::{Path, PathBuf};

use tempfile::TempDir;

use super::super::cgroup::bhce_cgroup_memory_available;

const LIMIT: &str = "2147483648\n";
const USED: &str = "1610612736\n";
const LEFT: u64 = 536_870_912;

struct Cgroup {
    dir: TempDir,
    root: PathBuf,
    mount_root: &'static str,
}

impl Cgroup {
    fn new(mount_root: &'static str, files: &[(&str, &str)]) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("sys");
        std::fs::create_dir(&root).unwrap();
        let cgroup = Self {
            dir,
            root,
            mount_root,
        };
        for (name, value) in files {
            cgroup.write(name, value);
        }
        cgroup
    }

    fn write(&self, name: &str, value: &str) {
        let path = self.root.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, value).unwrap();
    }

    fn available_at(&self, base: &Path, membership: &str) -> Option<u64> {
        let group = self.dir.path().join("cgroup");
        let mounts = self.dir.path().join("mountinfo");
        let kind = if base.ends_with("memory") {
            "cgroup"
        } else {
            "cgroup2"
        };
        std::fs::write(&group, membership).unwrap();
        let line = format!(
            "1 0 0:1 {} {} rw - {kind} cgroup rw\n",
            self.mount_root,
            base.display()
        );
        std::fs::write(&mounts, line).unwrap();
        bhce_cgroup_memory_available(&self.root, &group, &mounts).ok()
    }

    fn available(&self, membership: &str) -> Option<u64> {
        self.available_at(&self.root, membership)
    }
}

#[test]
fn the_v2_limit_minus_usage_is_available() {
    let cgroup = Cgroup::new("/", &[("memory.max", LIMIT), ("memory.current", USED)]);
    assert_eq!(cgroup.available("0::/\n"), Some(LEFT));
}

#[test]
fn the_v1_controller_is_measured_below_its_own_mount() {
    let cgroup = Cgroup::new(
        "/",
        &[
            ("memory/memory.limit_in_bytes", LIMIT),
            ("memory/memory.usage_in_bytes", USED),
        ],
    );
    let base = cgroup.root.join("memory");
    assert_eq!(cgroup.available_at(&base, "5:memory:/\n"), Some(LEFT));
}

#[test]
fn a_nested_limit_counts_and_traversal_is_refused() {
    let cgroup = Cgroup::new(
        "/",
        &[
            ("memory.max", "max\n"),
            ("memory.current", "0\n"),
            ("nested/memory.max", "1073741824\n"),
            ("nested/memory.current", "536870912\n"),
        ],
    );
    assert_eq!(cgroup.available("0::/nested\n"), Some(LEFT));
    assert_eq!(cgroup.available("0::/../../escape\n"), None);
}

#[test]
fn the_mount_root_maps_the_process_path() {
    let cgroup = Cgroup::new(
        "/runner",
        &[
            ("memory.max", "max\n"),
            ("memory.current", "0\n"),
            ("work/memory.max", LIMIT),
            ("work/memory.current", USED),
        ],
    );
    assert_eq!(cgroup.available("0::/runner/work\n"), Some(LEFT));
    // A namespace-relative `/` has no proven relation to this non-root mount.
    cgroup.write("memory.max", LIMIT);
    cgroup.write("memory.current", USED);
    assert_eq!(cgroup.available("0::/\n"), None);
}

#[test]
fn a_root_without_memory_files_is_skipped_but_partial_data_is_refused() {
    let cgroup = Cgroup::new(
        "/",
        &[("work/memory.max", LIMIT), ("work/memory.current", USED)],
    );
    assert_eq!(cgroup.available("0::/work\n"), Some(LEFT));
    std::fs::remove_file(cgroup.root.join("work/memory.current")).unwrap();
    assert_eq!(cgroup.available("0::/work\n"), None);
    std::fs::remove_file(cgroup.root.join("work/memory.max")).unwrap();
    assert_eq!(cgroup.available("0::/work\n"), None);
}

#[test]
fn no_memory_controller_means_no_limit() {
    let cgroup = Cgroup::new("/", &[]);
    assert_eq!(cgroup.available("5:cpu:/\n"), Some(u64::MAX));
    assert_eq!(cgroup.available("garbage\n"), None);
}
