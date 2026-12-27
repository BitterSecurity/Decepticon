use std::fmt;
use std::sync::LazyLock;
use std::time::Duration;

use chrono::{DateTime, TimeDelta, Utc};
use regex::Regex;

use super::api_base;
use super::version::{bare, compare_semver};
use crate::internal::platform::go::{self, Context, Error, Result};
use crate::internal::platform::gojson::{GoValue, go_struct};
use crate::internal::platform::gotime::parse_rfc3339;
use crate::internal::platform::http::{HttpClient, Request};

/// Which releases an installation follows, from `DECEPTICON_CHANNEL`. Neither
/// channel offers a prerelease.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Channel {
    /// The newest release that has been out for about a week.
    Stable,
    /// The newest release at once. This is the default.
    Latest,
}

impl fmt::Display for Channel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Stable => "stable",
            Self::Latest => "latest",
        })
    }
}

pub fn resolve_channel(raw: &str) -> Channel {
    match raw.trim().to_lowercase().as_str() {
        "stable" => Channel::Stable,
        _ => Channel::Latest,
    }
}

go_struct! {
    #[derive(Clone)]
    pub struct Release = "updater.Release" {
        pub tag_name: String = "TagName", "tag_name";
        pub assets: Vec<Asset> = "Assets", "assets";
        pub prerelease: bool = "Prerelease", "prerelease";
        pub draft: bool = "Draft", "draft";
        pub published_at: String = "PublishedAt", "published_at";
    }
}

go_struct! {
    #[derive(Clone)]
    pub struct Asset = "updater.Asset" {
        pub name: String = "Name", "name";
        pub browser_download_url: String = "BrowserDownloadURL", "browser_download_url";
    }
}

impl Release {
    pub(super) fn asset_url(&self, name: &str) -> Option<&str> {
        let asset = self.assets.iter().find(|asset| asset.name == name)?;
        Some(asset.browser_download_url.as_str()).filter(|url| !url.is_empty())
    }
}

/// The release that the channel should be on now.
pub fn fetch_release(channel: Channel) -> Result<Release> {
    fetch_release_from(&api_base(), channel, Utc::now(), stable_soak())
}

pub(super) fn fetch_release_from(
    api_base: &str,
    channel: Channel,
    now: DateTime<Utc>,
    soak: TimeDelta,
) -> Result<Release> {
    if channel == Channel::Stable {
        let url = format!("{api_base}/releases?per_page=30");
        let releases: Vec<Release> = fetch(&url, "releases")?;
        if let Some(release) = pick_soaked_stable(&releases, now, soak) {
            return Ok(release.clone());
        }
    }
    // GitHub's "latest" is the newest that is no draft and no prerelease. A
    // young project may have nothing older, and stable has to offer something.
    fetch(&format!("{api_base}/releases/latest"), "release")
}

fn fetch<T: GoValue>(url: &str, what: &str) -> Result<T> {
    let response = HttpClient::new(Duration::from_secs(10))
        .send(&Context::background(), &Request::get(url), usize::MAX)
        .map_err(|failure| Error::from(failure).wrap(format!("fetch {what}")))?;
    if response.status != 200 {
        let status = response.status;
        return Err(Error::new(format!("GitHub API returned {status}")));
    }
    response
        .decode()
        .map_err(|err| err.wrap(format!("decode {what}")))
}

/// The highest version that was published at least `soak` before `now`.
pub(super) fn pick_soaked_stable(
    releases: &[Release],
    now: DateTime<Utc>,
    soak: TimeDelta,
) -> Option<&Release> {
    let cutoff = now.checked_sub_signed(soak)?;
    let soaked = |release: &&Release| {
        let published = parse_rfc3339(&release.published_at);
        !release.draft
            && !release.prerelease
            && !release.tag_name.is_empty()
            && published.is_some_and(|published| published <= cutoff)
    };
    releases.iter().filter(soaked).reduce(|best, release| {
        let order = compare_semver(bare(&best.tag_name), bare(&release.tag_name));
        if order.is_lt() { release } else { best }
    })
}

static LEADING_DAYS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^[+-]?[0-9_]*(?:\.[0-9_]*)?(?:[eE][+-]?[0-9_]*)?")
        .expect("the pattern is a constant")
});

/// How long a release has to be out before the stable channel offers it.
/// `DECEPTICON_STABLE_SOAK_DAYS` replaces the week.
pub(super) fn stable_soak() -> TimeDelta {
    let week = TimeDelta::days(7);
    let raw = go::getenv("DECEPTICON_STABLE_SOAK_DAYS");
    let days = LEADING_DAYS
        .find(raw.trim())
        .and_then(|number| number.as_str().replace('_', "").parse::<f64>().ok())
        .filter(|days| *days >= 0.0);
    let hour = 3_600_000_000_000.0;
    days.map_or(week, |days| {
        TimeDelta::nanoseconds((days * 24.0 * hour) as i64)
    })
}
