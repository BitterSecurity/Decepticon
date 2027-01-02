#![cfg(windows)]

use std::{ffi::c_void, fs, os::windows::ffi::OsStrExt, path::Path};

use decepticon_quantum_runtime::work_store::{WorkStore, WorkStoreError};
use windows_sys::Win32::{
    Foundation::LocalFree,
    Security::{
        ACCESS_ALLOWED_ACE, ACL,
        Authorization::{GetNamedSecurityInfoW, SE_FILE_OBJECT},
        CONTAINER_INHERIT_ACE, CreateWellKnownSid, DACL_SECURITY_INFORMATION, EqualSid, GetAce,
        GetSecurityDescriptorControl, OBJECT_INHERIT_ACE, OWNER_SECURITY_INFORMATION, PSID,
        SE_DACL_PROTECTED, WinLocalSystemSid,
    },
    Storage::FileSystem::FILE_ALL_ACCESS,
};

fn assert_private_acl(path: &Path, protected: bool) {
    let wide = path
        .as_os_str()
        .encode_wide()
        .chain([0])
        .collect::<Vec<_>>();
    let mut owner: PSID = std::ptr::null_mut();
    let mut acl: *mut ACL = std::ptr::null_mut();
    let mut descriptor = std::ptr::null_mut();
    // SAFETY: the path and all output pointers are valid for this call.
    let code = unsafe {
        GetNamedSecurityInfoW(
            wide.as_ptr(),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            &mut owner,
            std::ptr::null_mut(),
            &mut acl,
            std::ptr::null_mut(),
            &mut descriptor,
        )
    };
    assert_eq!(code, 0, "security query failed for {}", path.display());
    assert!(!descriptor.is_null());
    assert!(!owner.is_null());
    assert!(!acl.is_null());

    let mut control = 0;
    let mut revision = 0;
    // SAFETY: descriptor and acl were returned by GetNamedSecurityInfoW.
    assert_ne!(
        unsafe { GetSecurityDescriptorControl(descriptor, &mut control, &mut revision) },
        0
    );
    if protected {
        assert_ne!(control & SE_DACL_PROTECTED, 0);
    }
    assert_eq!(unsafe { (*acl).AceCount }, 2);

    let mut system = [0u8; 68];
    let mut system_size = system.len() as u32;
    // SAFETY: the buffer has the documented maximum SID size.
    assert_ne!(
        unsafe {
            CreateWellKnownSid(
                WinLocalSystemSid,
                std::ptr::null_mut(),
                system.as_mut_ptr().cast(),
                &mut system_size,
            )
        },
        0
    );
    let mut saw_owner = false;
    let mut saw_system = false;
    for index in 0..2 {
        let mut raw_ace: *mut c_void = std::ptr::null_mut();
        // SAFETY: index is below the checked AceCount.
        assert_ne!(unsafe { GetAce(acl, index, &mut raw_ace) }, 0);
        let ace = raw_ace.cast::<ACCESS_ALLOWED_ACE>();
        // SAFETY: the returned ACE is live until descriptor is freed.
        assert_eq!(unsafe { (*ace).Header.AceType }, 0);
        let expected_flags = if path.is_dir() {
            OBJECT_INHERIT_ACE | CONTAINER_INHERIT_ACE
        } else {
            0
        };
        if protected {
            assert_eq!(unsafe { (*ace).Header.AceFlags } as u32, expected_flags);
        }
        assert_eq!(unsafe { (*ace).Mask }, FILE_ALL_ACCESS);
        let sid = unsafe { &mut (*ace).SidStart as *mut u32 as PSID };
        saw_owner |= unsafe { EqualSid(sid, owner) } != 0;
        saw_system |= unsafe { EqualSid(sid, system.as_mut_ptr().cast()) } != 0;
    }
    assert!(saw_owner && saw_system);
    // SAFETY: GetNamedSecurityInfoW allocated descriptor with LocalAlloc.
    unsafe { LocalFree(descriptor) };
}

fn acl_bytes(path: &Path) -> Vec<u8> {
    let wide = path
        .as_os_str()
        .encode_wide()
        .chain([0])
        .collect::<Vec<_>>();
    let mut acl: *mut ACL = std::ptr::null_mut();
    let mut descriptor = std::ptr::null_mut();
    let code = unsafe {
        GetNamedSecurityInfoW(
            wide.as_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut acl,
            std::ptr::null_mut(),
            &mut descriptor,
        )
    };
    assert_eq!(code, 0);
    assert!(!acl.is_null());
    let bytes = unsafe { std::slice::from_raw_parts(acl.cast::<u8>(), (*acl).AclSize as usize) };
    let snapshot = bytes.to_vec();
    unsafe { LocalFree(descriptor) };
    snapshot
}

#[tokio::test]
async fn host_state_and_index_have_private_protected_acl() {
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("home");
    let store = WorkStore::open(&home).await.unwrap();
    store
        .create_from_first_message("acl-check", "Inspect scope")
        .await
        .unwrap();
    let state = home.join("state");
    let engagements = state.join("engagements");
    for path in [
        &home,
        &state,
        &engagements,
        &engagements.join("index.sqlite"),
    ] {
        assert_private_acl(path, true);
    }
    for suffix in ["-wal", "-shm"] {
        let sidecar = engagements.join(format!("index.sqlite{suffix}"));
        assert!(
            sidecar.exists(),
            "missing SQLite sidecar: {}",
            sidecar.display()
        );
        assert_private_acl(&sidecar, false);
    }
}

#[tokio::test]
async fn existing_home_acl_is_not_rewritten() {
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("existing-home");
    fs::create_dir(&home).unwrap();
    let before = acl_bytes(&home);
    let store = WorkStore::open(&home).await.unwrap();
    let work = store
        .create_from_first_message("existing-home-provision", "Inspect scope")
        .await
        .unwrap();
    store.provision(&work.id).await.unwrap().unwrap();
    assert_eq!(acl_bytes(&home), before);
    assert_private_acl(&home.join("state"), true);
}

#[tokio::test]
async fn nested_new_home_creates_private_parents_without_rewriting_existing_acl() {
    let root = tempfile::tempdir().unwrap();
    let existing = root.path().join("existing");
    fs::create_dir(&existing).unwrap();
    let before = acl_bytes(&existing);
    let home = existing.join("new-parent").join("home");
    let _store = WorkStore::open(&home).await.unwrap();
    assert_eq!(acl_bytes(&existing), before);
    for path in [
        existing.join("new-parent"),
        home.clone(),
        home.join("state"),
    ] {
        assert_private_acl(&path, true);
    }
}

#[tokio::test]
async fn existing_hardlinked_index_is_rejected_before_sqlite_reads_it() {
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("home");
    let engagements = home.join("state").join("engagements");
    fs::create_dir_all(&engagements).unwrap();
    let outside = root.path().join("outside.txt");
    let sentinel = b"external file must not become a SQLite index";
    fs::write(&outside, sentinel).unwrap();
    let index = engagements.join("index.sqlite");
    fs::hard_link(&outside, &index).unwrap();
    let canonical_index = home
        .canonicalize()
        .unwrap()
        .join("state")
        .join("engagements")
        .join("index.sqlite");

    match WorkStore::open(&home).await {
        Err(WorkStoreError::UnsafePath(path)) if path == canonical_index => {}
        Err(error) => panic!("expected unsafe index path, got {error}"),
        Ok(_) => panic!("hardlinked index was accepted"),
    }
    assert_eq!(fs::read(&outside).unwrap(), sentinel);
}

#[tokio::test]
async fn existing_hardlinked_sidecars_are_rejected_before_sqlite_reads_them() {
    for suffix in ["-wal", "-shm", "-journal"] {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        let engagements = home.join("state").join("engagements");
        fs::create_dir_all(&engagements).unwrap();
        let outside = root.path().join("outside.txt");
        let sentinel = b"external SQLite sidecar must remain unchanged";
        fs::write(&outside, sentinel).unwrap();
        let sidecar = format!("index.sqlite{suffix}");
        fs::hard_link(&outside, engagements.join(&sidecar)).unwrap();
        let expected = home
            .canonicalize()
            .unwrap()
            .join("state")
            .join("engagements")
            .join(&sidecar);

        match WorkStore::open(&home).await {
            Err(WorkStoreError::UnsafePath(path)) if path == expected => {}
            Err(error) => panic!("expected unsafe {sidecar} path, got {error}"),
            Ok(_) => panic!("hardlinked {sidecar} was accepted"),
        }
        assert_eq!(fs::read(&outside).unwrap(), sentinel);
    }
}
