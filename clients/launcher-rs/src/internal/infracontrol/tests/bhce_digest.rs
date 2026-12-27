use super::super::bhce_digest::verify_bhce_admin_digest;
use super::super::memory::{parse_meminfo, parse_vm_stat};
use super::golden;

#[test]
fn digests_from_the_go_library_verify() {
    for line in golden("digests.tsv").lines() {
        let (secret, digest) = line.split_once('\t').unwrap();
        let plenty = || Ok(1 << 40);
        verify_bhce_admin_digest("argon2", digest, secret, plenty).unwrap();
        let error = verify_bhce_admin_digest("argon2", digest, "other", plenty).unwrap_err();
        assert_eq!(
            error.to_string(),
            "BHCE admin password does not match its persisted account; refusing ad activation"
        );
    }
}

#[test]
fn malformed_digests_fail_as_in_go() {
    let rows: Vec<[String; 3]> = serde_json::from_str(&golden("digest-errors.json")).unwrap();
    assert_eq!(rows.len(), 16);
    for [method, digest, want] in rows {
        let error =
            verify_bhce_admin_digest(&method, &digest, "secret", || Ok(1 << 40)).unwrap_err();
        assert_eq!(error.to_string(), want, "{digest}");
    }
}

#[test]
fn line_breaks_and_trailing_bits_in_base64_are_accepted() {
    let digests = golden("digests.tsv");
    let (secret, digest) = digests.lines().next().unwrap().split_once('\t').unwrap();
    for (from, to) in [("MDEyMzQ1", "MDEyMzQ1\r\n"), ("OA==", "OB==")] {
        assert!(digest.contains(from));
        let digest = digest.replace(from, to);
        verify_bhce_admin_digest("argon2", &digest, secret, || Ok(1 << 40)).unwrap();
    }
}

#[test]
fn low_memory_refuses_the_check() {
    let digests = golden("digests.tsv");
    let (secret, digest) = digests.lines().next().unwrap().split_once('\t').unwrap();
    let error = verify_bhce_admin_digest("argon2", digest, secret, || {
        Ok(8 * 1024 + 256 * 1024 * 1024 - 1)
    })
    .unwrap_err();
    assert_eq!(
        error.to_string(),
        "not enough free memory to verify BHCE admin credential safely"
    );
}

#[test]
fn available_memory_is_read_from_the_platform_reports() {
    let meminfo = "MemTotal:       100 kB\nMemFree:  1 kB\nMemAvailable:    2048 kB\n";
    assert_eq!(parse_meminfo(meminfo).unwrap(), 2048 * 1024);
    assert!(parse_meminfo("MemTotal: 100 kB\n").is_err());
    assert!(parse_meminfo("MemAvailable: x kB\n").is_err());
    let vm_stat = "Mach Virtual Memory Statistics: (page size of 16384 bytes)\n\
                   Pages free:                    100.\nPages active:  7.\n\
                   Pages inactive:                 20.\n";
    assert_eq!(parse_vm_stat(vm_stat, 16384).unwrap(), 120 * 16384);
}
