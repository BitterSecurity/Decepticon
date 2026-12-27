use std::collections::BTreeMap;
use std::path::PathBuf;

use chrono::{DateTime, TimeDelta, Utc};
use serde::Deserialize;
use sha2::{Digest, Sha256};

use super::checksums::{parse_checksum_manifest, sha256_file, verify_against_manifest};
use super::prompt::{apply_and_reexec, resolve_update_ref};
use super::recover::path_escape;
use super::release::{Asset, fetch_release_from, pick_soaked_stable, stable_soak};
use super::version::{compare_semver, display_version};
use super::*;
use crate::internal::platform::go::Error;
use crate::internal::platform::gojson;
use crate::internal::platform::testenv::TestEnv;
use crate::internal::platform::testserver::{Request, reply, serve};

mod install;
mod recovery;

#[derive(Deserialize)]
struct Golden {
    compared: BTreeMap<String, i8>,
    escaped: BTreeMap<String, String>,
    manifests: BTreeMap<String, Manifest>,
    releases: BTreeMap<String, String>,
    soak: BTreeMap<String, i64>,
}

#[derive(Deserialize, Debug, PartialEq)]
#[serde(untagged)]
enum Manifest {
    Failure(String),
    Entries(BTreeMap<String, String>),
}

fn golden() -> Golden {
    let text = include_str!("../../../tests/golden/updater/updater.json");
    serde_json::from_str(text).unwrap()
}

fn asset(name: &str, url: &str) -> Asset {
    Asset {
        name: name.to_string(),
        browser_download_url: url.to_string(),
    }
}

fn release(tag: &str, assets: Vec<Asset>) -> Release {
    Release {
        tag_name: tag.to_string(),
        assets,
        ..Release::default()
    }
}

fn path(request: &Request) -> String {
    request.line.split(' ').nth(1).unwrap().to_string()
}

/// `sha256sum` lines for files with the given content.
fn checksums(files: &[(&str, &str)]) -> String {
    let line =
        |(name, content): &(&str, &str)| format!("{}  {name}\n", go::hex(&Sha256::digest(content)));
    files.iter().map(line).collect()
}

/// A URL where nothing listens any more.
fn closed_url() -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    format!("http://{}", listener.local_addr().unwrap())
}

#[test]
fn versions_compare_as_in_go() {
    for (pair, want) in golden().compared {
        let (a, b) = pair.split_once('|').unwrap();
        assert_eq!(compare_semver(a, b) as i8, want, "{pair}");
    }
}

#[test]
fn an_update_is_a_newer_version() {
    for (current, latest, want) in [
        ("1.0.0", "1.1.0", true),
        ("1.1.0", "1.0.0", false),
        ("1.0.0", "1.0.0", false),
        ("v1.0.0", "v1.1.0", true),
        ("dev", "1.0.0", false),
        ("", "1.0.0", false),
        ("1.9.0", "1.10.0", true),
        ("1.10.0", "1.9.0", false),
        ("2.0.0", "1.99.99", false),
        ("0.9.9", "1.0.0", true),
        ("1.2.0-rc.1", "1.2.0", true),
        ("1.2.0", "1.2.0-rc.1", false),
        ("1.2.0-rc.1", "1.2.0-rc.2", true),
        ("1.2.0-rc.2", "1.2.0-rc.1", false),
        ("1.2.0-rc.2", "1.2.0-rc.10", true),
        ("1.2.0-rc.1", "1.2.0-rc.1", false),
        ("1.1.0", "1.2.0-rc.1", true),
        ("1.2.0-rc.1", "1.1.0", false),
        ("v1.2.0-rc.1", "v1.2.0", true),
        ("1.2.0-alpha", "1.2.0-beta", true),
        ("1.2.0-rc.1", "1.2.0-rc.1.1", true),
    ] {
        assert_eq!(
            compare_versions(current, latest),
            want,
            "{current} {latest}"
        );
    }
}

#[test]
fn only_stable_selects_the_stable_channel() {
    for raw in ["stable", "STABLE", "  stable "] {
        assert_eq!(resolve_channel(raw), Channel::Stable, "{raw}");
    }
    for raw in ["", "  ", "latest", "LATEST", " latest", "garbage"] {
        assert_eq!(resolve_channel(raw), Channel::Latest, "{raw}");
    }
    assert_eq!(Channel::Stable.to_string(), "stable");
    assert_eq!(Channel::Latest.to_string(), "latest");
}

#[test]
fn shown_versions_start_with_v() {
    for (version, want) in [
        ("1.0.22", "v1.0.22"),
        ("v1.0.22", "v1.0.22"),
        (" 1.0.22 ", "v1.0.22"),
        ("dev", "dev"),
        ("", ""),
    ] {
        assert_eq!(display_version(version), want);
    }
}

#[test]
fn the_soak_setting_reads_as_in_go() {
    let mut env = TestEnv::lock();
    for (raw, want) in golden().soak {
        env.set("DECEPTICON_STABLE_SOAK_DAYS", &raw);
        assert_eq!(stable_soak().num_nanoseconds(), Some(want), "{raw}");
    }
}

#[test]
fn releases_decode_as_in_go() {
    for (text, want) in golden().releases {
        let result = gojson::decode_first::<Release>(text.as_bytes());
        let got = result.map_or_else(|err| err.to_string(), |_| String::new());
        assert_eq!(got, want, "{text}");
    }
}

#[test]
fn manifests_parse_as_in_go() {
    for (text, want) in golden().manifests {
        let got = match parse_checksum_manifest(text.as_bytes(), None) {
            Ok(entries) => Manifest::Entries(entries),
            Err(err) => Manifest::Failure(err.to_string()),
        };
        assert_eq!(got, want, "{text:.40}");
    }
    let cut = Error::new("unexpected EOF");
    let err = parse_checksum_manifest(b"abc  x\n", Some(&cut)).unwrap_err();
    assert_eq!(err.to_string(), "read manifest: unexpected EOF");
}

#[test]
fn tags_are_escaped_as_in_go() {
    for (tag, want) in golden().escaped {
        assert_eq!(path_escape(&tag), want);
    }
}

#[test]
fn a_file_is_checked_against_its_entry() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("payload");
    std::fs::write(&file, "hello\n").unwrap();
    let digest = "5891b5b522d5df086d0ff0b110fbd9d21bb4fc7163af34d08286a2e846f6be03";
    assert_eq!(sha256_file(&file).unwrap(), digest);

    let verify = |digest: &str, name| {
        let manifest = BTreeMap::from([("payload".to_string(), digest.to_string())]);
        verify_against_manifest(&file, name, &manifest).map_err(|err| err.to_string())
    };
    assert_eq!(verify(digest, "payload"), Ok(()));
    let zeros = "0".repeat(64);
    let want = format!("checksum mismatch for payload\n  expected: {zeros}\n  got:      {digest}");
    assert_eq!(verify(&zeros, "payload"), Err(want));
    // The digest has to be written as sha256sum writes it.
    assert!(verify(&digest.to_uppercase(), "payload").is_err());
    let want = "no checksum entry for \"other\" in manifest".to_string();
    assert_eq!(verify(digest, "other"), Err(want));
}

fn date(text: &str) -> DateTime<Utc> {
    text.parse().unwrap()
}

fn published(tag: &str, day: &str) -> Release {
    Release {
        tag_name: tag.to_string(),
        published_at: format!("{day}T00:00:00Z"),
        ..Release::default()
    }
}

#[test]
fn stable_is_the_highest_version_that_soaked() {
    let now = date("2026-06-12T00:00:00Z");
    let soak = TimeDelta::days(7);
    let mut candidate = published("v1.4.0-rc.1", "2026-04-01");
    candidate.prerelease = true;
    let mut draft = published("v2.0.0", "2026-04-01");
    draft.draft = true;
    let mut undated = published("v3.0.0", "2026-04-01");
    undated.published_at = "yesterday".to_string();
    let releases = [
        published("v1.3.0", "2026-06-10"),
        published("v1.1.0", "2026-05-01"),
        published("v1.2.0", "2026-06-01"),
        candidate,
        draft,
        undated,
        published("", "2026-04-01"),
    ];
    let tag = |releases: &[Release]| {
        pick_soaked_stable(releases, now, soak).map(|release| release.tag_name.clone())
    };
    assert_eq!(tag(&releases).as_deref(), Some("v1.2.0"));
    assert_eq!(tag(&[published("v1", "2026-06-05")]).as_deref(), Some("v1"));
    assert_eq!(tag(&[published("v1.3.0", "2026-06-11")]), None);
    assert_eq!(tag(&[]), None);
}

/// The tag that a channel gets from an API with these answers.
fn fetched(channel: Channel, list: &'static str, latest: &'static str) -> Result<String> {
    let server = serve(move |request| match path(request).as_str() {
        "/releases?per_page=30" => reply(200, list),
        "/releases/latest" if latest.is_empty() => reply(500, ""),
        "/releases/latest" => reply(200, latest),
        other => panic!("unexpected request for {other}"),
    });
    let now = date("2026-06-12T00:00:00Z");
    fetch_release_from(&server, channel, now, TimeDelta::days(7)).map(|release| release.tag_name)
}

#[test]
fn each_channel_asks_for_its_release() {
    let latest = r#"{"tag_name":"v1.3.0"}"#;
    assert_eq!(fetched(Channel::Latest, "", latest).unwrap(), "v1.3.0");
    let list = r#"[{"tag_name":"v1.3.0","published_at":"2026-06-10T00:00:00Z"},
        {"tag_name":"v1.2.0","published_at":"2026-06-01T00:00:00Z"}]"#;
    assert_eq!(fetched(Channel::Stable, list, "").unwrap(), "v1.2.0");
    let fresh = r#"[{"tag_name":"v1.3.0","published_at":"2026-06-11T00:00:00Z"}]"#;
    assert_eq!(fetched(Channel::Stable, fresh, latest).unwrap(), "v1.3.0");

    let failure = |channel, list| fetched(channel, list, "").unwrap_err().to_string();
    assert_eq!(failure(Channel::Latest, ""), "GitHub API returned 500");
    assert_eq!(failure(Channel::Stable, ""), "decode releases: EOF");
    let url = closed_url();
    let err = fetch_release_from(&url, Channel::Latest, Utc::now(), TimeDelta::zero());
    let err = err.unwrap_err().to_string();
    let want = format!("fetch release: Get \"{url}/releases/latest\": dial tcp ");
    assert!(err.starts_with(&want), "{err}");
}

#[test]
fn a_development_build_is_not_updated() {
    for version in ["dev", ""] {
        assert!(!prompt_if_update_available(version, Channel::Stable).unwrap());
    }
}

#[test]
fn the_branch_setting_replaces_the_tag() {
    let mut env = TestEnv::lock();
    let home = tempfile::tempdir().unwrap();
    env.set("DECEPTICON_HOME", home.path());
    let release = release("v2.0.0", vec![]);
    assert_eq!(resolve_update_ref(&release), "v2.0.0");
    for (settings, want) in [
        ("DECEPTICON_BRANCH= \n", "v2.0.0"),
        ("DECEPTICON_BRANCH= next \n", "next"),
    ] {
        std::fs::write(home.path().join(".env"), settings).unwrap();
        assert_eq!(resolve_update_ref(&release), want);
    }
}

#[test]
fn the_version_file_has_no_v() {
    let mut env = TestEnv::lock();
    let home = tempfile::tempdir().unwrap();
    env.set("DECEPTICON_HOME", home.path());
    for (version, want) in [("v2.3.4", "2.3.4"), ("1.0.0", "1.0.0")] {
        write_version(version).unwrap();
        let written = std::fs::read_to_string(home.path().join(".version")).unwrap();
        assert_eq!(written, want);
    }
}
