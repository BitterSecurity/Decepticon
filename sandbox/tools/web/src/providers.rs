//! Closed OSINT provider registry and DuckDuckGo HTML result parsing.
//!
//! Fetching belongs to the sandbox engine. This module only selects the
//! allowlisted endpoint and parses responses returned by that engine.

use scraper::{ElementRef, Html, Selector};
use serde::{Serialize, Serializer, ser::SerializeStruct};
use url::form_urlencoded;

use crate::url_parts::{UrlParts, normalized_urlsplit_input, split_scheme};

const DDG_ENDPOINT: &str = "https://html.duckduckgo.com/html/";
const MAX_HITS: usize = 25;

/// A provider can only be selected from this closed set.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Provider {
    Duckduckgo,
}

impl Provider {
    pub const ALL: [Self; 1] = [Self::Duckduckgo];

    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|provider| provider.name() == name)
    }

    pub fn allowed_names() -> Vec<&'static str> {
        let mut names: Vec<_> = Self::ALL.iter().map(|provider| provider.name()).collect();
        names.sort_unstable();
        names
    }

    pub const fn name(self) -> &'static str {
        match self {
            Self::Duckduckgo => "duckduckgo",
        }
    }

    pub fn query_url(self, query: &str) -> String {
        match self {
            Self::Duckduckgo => ddg_query_url(query),
        }
    }

    pub fn parse(self, body: &str) -> Vec<SearchHit> {
        match self {
            Self::Duckduckgo => parse_ddg_html(body),
        }
    }
}

pub const DEFAULT_PROVIDER: Provider = Provider::Duckduckgo;

pub fn is_allowed_provider(name: &str) -> bool {
    Provider::from_name(name).is_some()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SearchHit {
    pub title: String,
    pub url: String,
    pub snippet: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchResponse {
    pub provider: Provider,
    pub query: String,
    pub hits: Vec<SearchHit>,
    pub error: Option<String>,
}

impl SearchResponse {
    pub fn new(provider: Provider, query: impl Into<String>) -> Self {
        Self {
            provider,
            query: query.into(),
            hits: Vec::new(),
            error: None,
        }
    }

    pub fn count(&self) -> usize {
        self.hits.len()
    }
}

// Match Python SearchResponse.to_dict(), including its computed count field.
impl Serialize for SearchResponse {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let mut out = serializer.serialize_struct("SearchResponse", 5)?;
        out.serialize_field("provider", &self.provider)?;
        out.serialize_field("query", &self.query)?;
        out.serialize_field("hits", &self.hits)?;
        out.serialize_field("error", &self.error)?;
        out.serialize_field("count", &self.hits.len())?;
        out.end()
    }
}

/// Encode a query like Python's `urllib.parse.quote_plus` (UTF-8, spaces as `+`).
pub fn ddg_query_url(query: &str) -> String {
    let mut url = String::from(DDG_ENDPOINT);
    url.push_str("?q=");
    for byte in query.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'_' | b'.' | b'-' | b'~' => {
                url.push(char::from(byte));
            }
            b' ' => url.push('+'),
            _ => {
                const HEX: &[u8; 16] = b"0123456789ABCDEF";
                url.push('%');
                url.push(char::from(HEX[usize::from(byte >> 4)]));
                url.push(char::from(HEX[usize::from(byte & 0x0f)]));
            }
        }
    }
    url
}

/// Unwrap a DDG result link only when its host is exactly on the DDG allowlist.
pub fn unwrap_ddg_href(href: &str) -> String {
    let normalized = normalized_urlsplit_input(href);
    let (_, after_scheme) = split_scheme(&normalized);
    let path_query = if let Some(authority) = after_scheme.strip_prefix("//") {
        let end = authority
            .find(&['/', '?', '#'][..])
            .unwrap_or(authority.len());
        let Some(parts) = UrlParts::split(&normalized) else {
            return href.to_owned();
        };
        let host = parts.hostname();
        if !host.is_empty() && host != "duckduckgo.com" && host != "html.duckduckgo.com" {
            return href.to_owned();
        }
        &authority[end..]
    } else {
        after_scheme
    };
    let before_fragment = path_query.split('#').next().unwrap_or_default();
    let (path, query) = before_fragment
        .split_once('?')
        .map_or((before_fragment, ""), |(path, query)| (path, query));
    if (path.starts_with("/l/") || query.contains("uddg="))
        && let Some((_, target)) = form_urlencoded::parse(query.as_bytes())
            .find(|(key, value)| key == "uddg" && !value.is_empty())
    {
        return target.into_owned();
    }
    href.to_owned()
}

/// Parse a DDG HTML response into at most 25 HTTP(S) search hits.
pub fn parse_ddg_html(body: &str) -> Vec<SearchHit> {
    let document = Html::parse_document(body);
    let title_selector = Selector::parse("a.result__a").expect("static selector is valid");
    let snippet_selector =
        Selector::parse("a.result__snippet, .result__snippet").expect("static selector is valid");
    let mut hits = Vec::new();

    for link in document.select(&title_selector) {
        let href = link.value().attr("href").unwrap_or_default();
        let url = unwrap_ddg_href(href);
        if !url.starts_with("http://") && !url.starts_with("https://") {
            continue;
        }
        let title = joined_text(&link);
        let container = link
            .ancestors()
            .skip(1)
            .filter_map(ElementRef::wrap)
            .find(|element| element.value().classes().any(|class| class == "result"))
            .or_else(|| link.parent().and_then(ElementRef::wrap));
        let snippet = container
            .and_then(|element| element.select(&snippet_selector).next())
            .map(|snippet| joined_text(&snippet))
            .unwrap_or_default();
        hits.push(SearchHit {
            title,
            url,
            snippet,
        });
        if hits.len() == MAX_HITS {
            break;
        }
    }
    hits
}

fn joined_text(element: &ElementRef<'_>) -> String {
    element
        .text()
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_is_closed_and_query_matches_quote_plus() {
        assert_eq!(DEFAULT_PROVIDER.name(), "duckduckgo");
        assert!(is_allowed_provider("duckduckgo"));
        assert!(!is_allowed_provider("google"));
        assert!(!is_allowed_provider("DuckDuckGo"));
        assert_eq!(
            ddg_query_url("a+b/?&~"),
            format!("{DDG_ENDPOINT}?q=a%2Bb%2F%3F%26~")
        );
        assert_eq!(
            ddg_query_url("한글 test"),
            format!("{DDG_ENDPOINT}?q=%ED%95%9C%EA%B8%80+test")
        );
        assert_eq!(ddg_query_url("x\ny"), format!("{DDG_ENDPOINT}?q=x%0Ay"));
    }

    #[test]
    fn redirect_hosts_and_query_semantics() {
        let encoded = "https%3A%2F%2Fexample.com%2Fa";
        assert_eq!(
            unwrap_ddg_href(&format!("/l/?uddg={encoded}")),
            "https://example.com/a"
        );
        assert_eq!(
            unwrap_ddg_href(&format!("?uddg={encoded}")),
            "https://example.com/a"
        );
        assert_eq!(
            unwrap_ddg_href(&format!("/l/?uddg=&uddg={encoded}")),
            "https://example.com/a"
        );
        assert_eq!(
            unwrap_ddg_href(&format!("//duckduckgo.com/l/?uddg={encoded}")),
            "https://example.com/a"
        );
        assert_eq!(
            unwrap_ddg_href(&format!("https://duckduckgo.com:8443/x?uddg={encoded}")),
            "https://example.com/a"
        );
        for host in ["duckduckgo.com.evil", "evil.example.net"] {
            let href = format!("//{host}/l/?uddg={encoded}");
            assert_eq!(unwrap_ddg_href(&href), href);
        }
        let direct = "https://example.com/direct";
        assert_eq!(unwrap_ddg_href(direct), direct);
    }

    #[test]
    fn parses_nested_text_filters_schemes_and_caps_hits() {
        let body = r#"<div class="result"><a class="result__a" href="/l/?uddg=https%3A%2F%2Fexample.com%2Fa"> First <b>&amp; Title</b> </a><span class="result__snippet"> A <em>nested</em> snippet </span></div><a class="result__a" href="javascript:void(0)">bad</a>"#;
        let hits = parse_ddg_html(body);
        assert_eq!(
            hits,
            vec![SearchHit {
                title: "First & Title".into(),
                url: "https://example.com/a".into(),
                snippet: "A nested snippet".into()
            }]
        );

        let repeated = "<a class='result__a' href='https://example.org/'>x</a>".repeat(27);
        assert_eq!(parse_ddg_html(&repeated).len(), 25);
    }
}
