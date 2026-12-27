//! Suggests in-scope entries for a hostname from certificate-transparency logs
//! (crt.sh) and passive DNS (HackerTarget). Only hosts of the target's own zone
//! are suggested, and each passes the same normalization as manual input. A
//! source that fails only adds a note.

use std::sync::mpsc::{Receiver, channel};
use std::time::Duration;

use super::scope_targets::dedupe_scope_targets;
use crate::internal::platform::go::{Context, Error, ErrorKind};
use crate::internal::platform::goaddr::{is_ip, parse_prefix};
use crate::internal::platform::gojson::{self, go_struct};
use crate::internal::platform::http::{HttpClient, Request};

const CT_LIMIT: usize = 8 << 20;
const DNS_LIMIT: usize = 1 << 20;
const POLL: Duration = Duration::from_millis(10);

/// Both sources run at once within this time.
pub(super) const SCOPE_DISCOVERY_BUDGET: Duration = Duration::from_secs(12);

#[derive(Debug, Clone)]
pub(super) struct DiscoveryConfig {
    pub ct_base_url: String,
    pub dns_base_url: String,
    pub client: HttpClient,
}

impl Default for DiscoveryConfig {
    /// The public endpoints, which need no key.
    fn default() -> Self {
        Self {
            ct_base_url: "https://crt.sh/".to_owned(),
            dns_base_url: "https://api.hackertarget.com/hostsearch/".to_owned(),
            client: HttpClient::new(Duration::from_secs(8)),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct ScopeDiscovery {
    pub recommended: Vec<String>,
    /// One for each source that failed.
    pub notes: Vec<String>,
}

go_struct! {
    struct Certificate {
        name_value: String = "NameValue", "name_value";
    }
}

/// The first normalized target that is a plain hostname, or nothing: labels, IPs,
/// CIDRs and globs have no meaningful query.
pub(super) fn discovery_zone(targets: &[String]) -> &str {
    let zone = targets.iter().find(|target| is_plain_hostname(target));
    zone.map_or("", String::as_str)
}

pub(super) fn is_plain_hostname(pattern: &str) -> bool {
    !pattern.contains(['*', '?'])
        && !is_ip(pattern)
        && parse_prefix(pattern).is_none()
        && pattern.contains('.')
}

type Hosts = Result<Vec<String>, Error>;

/// `zone` must already be normalized.
pub(super) fn discover_scope(
    ctx: &Context,
    zone: &str,
    timeout: Duration,
    config: &DiscoveryConfig,
) -> ScopeDiscovery {
    if zone.is_empty() {
        return ScopeDiscovery::default();
    }
    let ctx = ctx.with_timeout(timeout);
    let ct = start(&ctx, zone, config, fetch_ct_subdomains);
    let dns = start(&ctx, zone, config, fetch_passive_dns);
    let mut discovery = ScopeDiscovery::default();
    let mut hosts = Vec::new();
    for (source, reply) in [("CT logs", ct), ("passive DNS", dns)] {
        match wait(&ctx, &reply) {
            Ok(found) => hosts.extend(found),
            Err(error) => discovery.notes.push(discovery_note(source, &error)),
        }
    }
    discovery.recommended = recommend_from_hosts(zone, &hosts);
    discovery
}

type Fetch = fn(&Context, &DiscoveryConfig, &str) -> Hosts;

/// Each source has its own thread, so a slow one takes no time from the other.
fn start(ctx: &Context, zone: &str, config: &DiscoveryConfig, fetch: Fetch) -> Receiver<Hosts> {
    let (sender, receiver) = channel();
    let (ctx, zone, config) = (ctx.clone(), zone.to_owned(), config.clone());
    std::thread::spawn(move || {
        // Nobody listens any more once the time is up.
        let _ = sender.send(fetch(&ctx, &config, &zone));
    });
    receiver
}

/// A reply that arrived by the deadline counts, even if it is only read later.
fn wait(ctx: &Context, reply: &Receiver<Hosts>) -> Hosts {
    loop {
        let ended = ctx.err();
        if let Ok(hosts) = reply.try_recv() {
            return hosts;
        }
        if let Some(error) = ended {
            return Err(error);
        }
        std::thread::sleep(POLL);
    }
}

/// Matches on a label boundary, so `notexample.com` is not in `example.com`.
pub(super) fn in_zone(host: &str, zone: &str) -> bool {
    let host = host.to_lowercase();
    let host = host.strip_suffix('.').unwrap_or(&host);
    let parent = host.strip_suffix(zone);
    parent.is_some_and(|parent| parent.is_empty() || parent.ends_with('.'))
}

/// The hosts of the zone and the glob that also covers its unnamed siblings. The
/// zone itself is always in scope already.
fn recommend_from_hosts(zone: &str, hosts: &[String]) -> Vec<String> {
    let entries = hosts
        .iter()
        .map(|entry| entry.strip_suffix('.').unwrap_or(entry).to_lowercase());
    let members: Vec<String> = entries
        .filter(|entry| in_zone(entry.strip_prefix("*.").unwrap_or(entry), zone))
        .collect();
    // An entry that cannot be normalized means that a source is not to be trusted.
    let Ok((mut recommended, _)) = dedupe_scope_targets(&members) else {
        return Vec::new();
    };
    let glob = format!("*.{zone}");
    if dedupe_scope_targets(&[&glob]).is_ok() && !recommended.contains(&glob) {
        recommended.push(glob);
    }
    recommended
}

/// `url.QueryEscape`.
fn query_escape(text: &str) -> String {
    url::form_urlencoded::byte_serialize(text.as_bytes())
        .collect::<String>()
        .replace('*', "%2A")
        .replace("%7E", "~")
}

pub(super) fn fetch_ct_subdomains(ctx: &Context, config: &DiscoveryConfig, zone: &str) -> Hosts {
    let query = query_escape(&format!("%.{zone}"));
    let url = format!("{}?output=json&q={query}", config.ct_base_url);
    let response = config.client.send(ctx, &Request::get(url), CT_LIMIT)?;
    response.require_ok("crt.sh")?;
    let certificates: Vec<Certificate> = gojson::unmarshal(response.read_all()?)
        .map_err(|error| error.wrap("crt.sh reply is not JSON"))?;
    // One certificate lists several names, one on each line.
    let names = certificates
        .iter()
        .flat_map(|certificate| certificate.name_value.split('\n'));
    let names = names.map(str::trim).filter(|name| !name.is_empty());
    Ok(names.map(str::to_owned).collect())
}

/// Reads `host,ip` lines. The free tier reports errors as plain text with status
/// 200, so a line without a comma is one.
pub(super) fn fetch_passive_dns(ctx: &Context, config: &DiscoveryConfig, zone: &str) -> Hosts {
    let url = format!("{}?q={}", config.dns_base_url, query_escape(zone));
    let response = config.client.send(ctx, &Request::get(url), DNS_LIMIT)?;
    response.require_ok("hackertarget")?;
    let text = String::from_utf8_lossy(response.read_all()?);
    let mut hosts = Vec::new();
    for line in text.split('\n').map(str::trim) {
        if line.is_empty() {
            continue;
        }
        let Some((host, _)) = line.split_once(',') else {
            let shown = truncate_note(line, 80);
            return Err(Error::new(format!("hackertarget replied: {shown}")));
        };
        if !host.trim().is_empty() {
            hosts.push(host.trim().to_owned());
        }
    }
    Ok(hosts)
}

fn truncate_note(text: &str, limit: usize) -> String {
    if text.len() <= limit {
        return text.to_owned();
    }
    String::from_utf8_lossy(&text.as_bytes()[..limit - 1]).into_owned() + "…"
}

/// Names the source but neither the URL nor internals.
pub(super) fn discovery_note(source: &str, error: &Error) -> String {
    if error.kind() == ErrorKind::DeadlineExceeded {
        return format!("{source} unavailable (timed out)");
    }
    format!("{source} unavailable")
}
