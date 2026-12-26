use super::super::allowlist::{ALLOWLIST_EXTRA_ENV, DEFAULT_ALLOWLIST};
use super::super::{Allowlist, load_allowlist};
use crate::internal::platform::go::Error;
use crate::internal::platform::testenv::TestEnv;

fn load(extra: &str) -> Result<Allowlist, Error> {
    let mut env = TestEnv::lock();
    env.set(ALLOWLIST_EXTRA_ENV, extra);
    load_allowlist()
}

#[test]
fn defaults_match_the_catalog() {
    let allowlist = load("").unwrap();
    for name in DEFAULT_ALLOWLIST {
        assert!(allowlist.permits(name), "{name}");
    }
    assert_eq!(allowlist.members().len(), DEFAULT_ALLOWLIST.len());
}

#[test]
fn extra_names_are_added_to_the_catalog() {
    let allowlist = load("fake-test, another-one").unwrap();
    for name in ["fake-test", "another-one", "ad"] {
        assert!(allowlist.permits(name), "{name}");
    }
}

#[test]
fn an_invalid_extra_name_is_an_error() {
    let error = load("BadName_with_underscore").unwrap_err();
    assert_eq!(
        error.to_string(),
        r#"DECEPTICON_OPS_ALLOWLIST_EXTRA: invalid workload name "BadName_with_underscore""#
    );
}

#[test]
fn illegal_names_are_refused() {
    let allowlist = load("").unwrap();
    let too_long = format!("a{}", "\0".repeat(64));
    for name in [
        "",
        "-leading-dash",
        "UPPER",
        "has space",
        "path/traversal",
        "with.dot",
        "with_under",
        "ad\n",
        &too_long,
    ] {
        assert!(!allowlist.permits(name), "{name:?}");
    }
}

#[test]
fn a_valid_name_outside_the_catalog_is_refused() {
    assert!(!load("").unwrap().permits("fake-but-valid-name"));
}
