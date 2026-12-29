use std::collections::HashMap;
use std::env;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::safety::{DnsResolver, SafetyPolicy, allow_private_default};
use crate::transport::{
    BrowserCookie, FetchError, FetchOutcome, HttpGet, WreqHttpGet, canonical_url, check_url,
    fetch_following,
};

type SessionKey = (String, String);

struct Session {
    client: WreqHttpGet,
    warmed: AtomicBool,
    injected_ua: Mutex<Option<String>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PoolStats {
    pub sessions: usize,
    pub warmed: usize,
    pub requests: usize,
}

pub struct RequestSpec<'a> {
    pub url: &'a str,
    pub profile: &'a str,
    pub referer: Option<&'a str>,
    pub headers: &'a [(String, String)],
    pub timeout: Duration,
    pub max_redirects: usize,
}

pub struct SessionPool {
    entries: Mutex<HashMap<SessionKey, Arc<Session>>>,
    allow_private: bool,
}

impl SessionPool {
    pub fn new(allow_private: bool) -> Self {
        Self {
            entries: Mutex::new(HashMap::new()),
            allow_private,
        }
    }

    pub fn from_environment() -> Self {
        Self::new(allow_private_default())
    }

    fn entry(&self, url: &str, profile: &str) -> Result<Arc<Session>, String> {
        let parsed = url::Url::parse(url).map_err(|error| error.to_string())?;
        let host = parsed
            .host_str()
            .ok_or_else(|| "URL has no host".to_owned())?
            .to_ascii_lowercase();
        let key = (host, profile.to_owned());
        let mut entries = self.entries.lock().expect("session pool lock");
        if let Some(entry) = entries.get(&key) {
            return Ok(Arc::clone(entry));
        }
        let entry = Arc::new(Session {
            client: WreqHttpGet::with_private_addresses(profile, self.allow_private)?,
            warmed: AtomicBool::new(false),
            injected_ua: Mutex::new(None),
        });
        entries.insert(key, Arc::clone(&entry));
        Ok(entry)
    }

    pub async fn request<R: DnsResolver>(
        &self,
        policy: &SafetyPolicy<R>,
        scope_check: Option<&(dyn Fn(&str) -> bool + Sync)>,
        spec: RequestSpec<'_>,
    ) -> Result<FetchOutcome, FetchError> {
        if policy.is_public_web() {
            check_url(policy, None, spec.url, false)?;
        }
        let canonical = canonical_url(spec.url)?;
        check_url(policy, scope_check, &canonical, false)?;
        let entry = self
            .entry(&canonical, spec.profile)
            .map_err(FetchError::Network)?;
        let mut headers: Vec<(String, String)> = vec![
            (
                "Accept".into(),
                "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8".into(),
            ),
            (
                "Accept-Language".into(),
                "ko-KR,ko;q=0.9,en-US;q=0.8,en;q=0.7".into(),
            ),
        ];
        if let Some(referer) = spec.referer.filter(|value| !value.is_empty()) {
            headers.push(("Referer".into(), referer.into()));
        }
        for (name, value) in spec.headers {
            if let Some((_, existing)) = headers
                .iter_mut()
                .find(|(existing, _)| existing.eq_ignore_ascii_case(name))
            {
                *existing = value.clone();
            } else {
                headers.push((name.clone(), value.clone()));
            }
        }
        if !headers
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case("user-agent"))
            && let Some(user_agent) = entry.injected_ua.lock().expect("injected UA lock").as_ref()
        {
            headers.push(("User-Agent".into(), user_agent.clone()));
        }
        fetch_following(
            &entry.client,
            policy,
            scope_check,
            &canonical,
            &headers,
            spec.timeout,
            spec.max_redirects,
        )
        .await
    }

    pub async fn warmup<R: DnsResolver>(
        &self,
        policy: &SafetyPolicy<R>,
        scope_check: Option<&(dyn Fn(&str) -> bool + Sync)>,
        url: &str,
        profile: &str,
        timeout: Duration,
        max_redirects: usize,
    ) -> bool {
        if policy.is_public_web() && check_url(policy, None, url, false).is_err() {
            return false;
        }
        let Ok(mut root) = url::Url::parse(url) else {
            return false;
        };
        root.set_path("/");
        root.set_query(None);
        root.set_fragment(None);
        let root = root.to_string();
        if root == url {
            return false;
        }
        let Ok(entry) = self.entry(url, profile) else {
            return false;
        };
        if policy.is_public_web() && !entry.client.public_web_dns_guarded() {
            return false;
        }
        if entry.warmed.swap(true, Ordering::AcqRel) {
            return false;
        }
        fetch_following(
            &entry.client,
            policy,
            scope_check,
            &root,
            &[],
            timeout,
            max_redirects,
        )
        .await
        .is_ok()
    }

    /// `visited_url` is the browser's validated final URL; `pool_url` selects
    /// the session reused when the original request is retried.
    pub fn inject_cookies(
        &self,
        pool_url: &str,
        visited_url: &str,
        profile: &str,
        cookies: &[BrowserCookie],
        user_agent: Option<&str>,
    ) -> Result<bool, String> {
        let entry = self.entry(pool_url, profile)?;
        let added = entry.client.inject_cookies(visited_url, cookies);
        if let Some(user_agent) = user_agent.filter(|value| !value.is_empty()) {
            *entry.injected_ua.lock().expect("injected UA lock") = Some(user_agent.to_owned());
        }
        Ok(added > 0)
    }

    pub fn stats(&self) -> PoolStats {
        let entries = self.entries.lock().expect("session pool lock");
        PoolStats {
            sessions: entries.len(),
            warmed: entries
                .values()
                .filter(|entry| entry.warmed.load(Ordering::Relaxed))
                .count(),
            requests: entries
                .values()
                .map(|entry| entry.client.requests_made())
                .sum(),
        }
    }

    pub fn reset(&self) {
        self.entries.lock().expect("session pool lock").clear();
    }
}

pub fn pool_enabled() -> bool {
    !matches!(
        env::var("INSANE_NO_SESSION_POOL").as_deref(),
        Ok("1" | "true" | "yes")
    )
}
