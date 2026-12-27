//! Live web search for agents through Exa or Perplexity, and page fetching.

use std::time::Duration;

use quantum_agent_harness::prelude::{Fail, ToolRef, tool_fn};
use serde_json::{Map, Value, json};

use crate::httpx::{Body, Client, Flavor, Header, Options, Response};
use crate::python_object::codec::{self, pretty};
use crate::python_object::{Py, dict, encode_ascii, error_text};
use crate::python_tool::{parameters_schema, text_arg};

const SEARCH_CONTEXT: &str = "You are a security researcher searching for: CVE details, exploit techniques, WAF/IDS bypass methods, vulnerability PoCs, tool documentation, security advisories, and attack methodology. Prioritize technical accuracy and version-specific information.";
const MAX_URLS: usize = 10;
const MAX_PAGE: usize = 5000;

/// The search services, and the environment with their keys and the proxies.
struct Providers {
    exa: String,
    perplexity: String,
    env: Vec<(String, String)>,
}

impl Providers {
    fn from_environment() -> Self {
        Self {
            exa: "https://api.exa.ai".into(),
            perplexity: "https://api.perplexity.ai".into(),
            env: crate::httpx::environment(),
        }
    }

    fn key(&self, name: &str) -> Option<&str> {
        self.env
            .iter()
            .find(|(key, value)| key == name && !value.is_empty())
            .map(|(_, value)| value.as_str())
    }

    fn client(&self, seconds: u64, follow_redirects: bool) -> Result<Client, Fail> {
        let options = Options {
            connect_timeout: Duration::from_secs(seconds),
            timeout: Duration::from_secs(seconds),
            verify: true,
            follow_redirects,
            flavor: Flavor::Async,
        };
        Client::with_env(options, self.env.clone())
    }

    async fn post(&self, url: &str, key: &str, body: &Py) -> Result<Response, Fail> {
        let client = self.client(30, false)?;
        let authorization: Result<Vec<Header>, Fail> = encode_ascii(&format!("Bearer {key}"))
            .map(|value| vec![(b"Authorization".to_vec(), value)]);
        let body = Body::Json(codec::request_body(body)?);
        client.request("POST", url, authorization, body).await
    }
}

fn shorten(text: &str, length: usize) -> String {
    text.chars().take(length).collect()
}

/// Python `min(count, 10)`.
fn at_most_ten(count: Option<&Value>) -> Py {
    let count = count.map_or_else(|| Py::from(5usize), Py::from);
    let is_more = match &count {
        Py::Int(digits) => digits
            .parse::<i64>()
            .map_or(!digits.starts_with('-'), |number| number > 10),
        _ => false,
    };
    if is_more { Py::from(10usize) } else { count }
}

fn exa_result(result: &Py) -> Result<Py, Fail> {
    let title = result.get_or("title", "")?;
    let url = result.get_or("url", "")?;
    let text = match result.get("text")? {
        Some(text) => Some(text),
        None => result.get("highlights")?,
    };
    let snippet = match text {
        Some(excerpts @ Py::List(_)) => excerpts.first()?,
        _ => result.get_or("text", "")?.head(500)?,
    };
    Ok(dict([
        ("title", title),
        ("url", url),
        ("snippet", snippet),
        ("published", result.get_or("publishedDate", "")?),
    ]))
}

async fn search_exa(
    providers: &Providers,
    key: &str,
    query: &str,
    max_results: Option<&Value>,
) -> Result<Py, Fail> {
    let body = dict([
        ("query", query.into()),
        ("numResults", at_most_ten(max_results)),
        ("type", "auto".into()),
        ("useAutoprompt", true.into()),
    ]);
    let url = format!("{}/search", providers.exa);
    let response = providers.post(&url, key, &body).await?;
    if response.status != 200 {
        return Ok(dict([
            (
                "error",
                format!("Exa API returned {}", response.status).into(),
            ),
            ("body", shorten(&response.text(), 200).into()),
        ]));
    }
    let results = codec::loads_bytes(&response.content)?
        .get_or("results", Py::List(Vec::new()))?
        .items()?
        .iter()
        .map(exa_result)
        .collect::<Result<_, _>>()?;
    Ok(dict([
        ("provider", "exa".into()),
        ("query", query.into()),
        ("results", Py::List(results)),
    ]))
}

async fn search_perplexity(providers: &Providers, key: &str, query: &str) -> Result<Py, Fail> {
    let message =
        |role: &str, content: &str| dict([("role", role.into()), ("content", content.into())]);
    let messages = vec![message("system", SEARCH_CONTEXT), message("user", query)];
    let body = dict([("model", "sonar".into()), ("messages", Py::List(messages))]);
    let url = format!("{}/chat/completions", providers.perplexity);
    let response = providers.post(&url, key, &body).await?;
    if response.status != 200 {
        let reason = format!("Perplexity API returned {}", response.status);
        return Ok(dict([("error", reason.into())]));
    }
    let data = codec::loads_bytes(&response.content)?;
    let answer = data
        .get_or("choices", Py::List(vec![dict([])]))?
        .first()?
        .get_or("message", dict([]))?
        .get_or("content", "")?;
    Ok(dict([
        ("provider", "perplexity".into()),
        ("query", query.into()),
        ("answer", answer),
        ("citations", data.get_or("citations", Py::List(Vec::new()))?),
    ]))
}

async fn web_research(providers: &Providers, args: &Map<String, Value>) -> String {
    let query = text_arg(args, "query", "");
    let (name, found) = if let Some(key) = providers.key("EXA_API_KEY") {
        let results = search_exa(providers, key, query, args.get("max_results")).await;
        ("Exa", results)
    } else if let Some(key) = providers.key("PERPLEXITY_API_KEY") {
        ("Perplexity", search_perplexity(providers, key, query).await)
    } else {
        ("", Ok(manual_search(query)))
    };
    pretty(&found.unwrap_or_else(|error| {
        let reason = format!("{name} search failed: {}", error_text(&error));
        dict([("error", reason.into())])
    }))
}

fn manual_search(query: &str) -> Py {
    let query = query.replace(' ', "+");
    dict([
        ("provider", "none".into()),
        (
            "note",
            "No search API key configured (EXA_API_KEY or PERPLEXITY_API_KEY)".into(),
        ),
        (
            "manual_urls",
            vec![
                format!("https://www.google.com/search?q={query}"),
                format!("https://duckduckgo.com/?q={query}"),
                format!("https://cve.mitre.org/cgi-bin/cvekey.cgi?keyword={query}"),
            ]
            .into(),
        ),
    ])
}

/// `None` when Exa answers with anything but 200.
async fn exa_contents(providers: &Providers, key: &str, urls: &[Py]) -> Result<Option<Py>, Fail> {
    let body = dict([("ids", Py::List(urls.to_vec())), ("text", true.into())]);
    let url = format!("{}/contents", providers.exa);
    let response = providers.post(&url, key, &body).await?;
    if response.status != 200 {
        return Ok(None);
    }
    let pages = codec::loads_bytes(&response.content)?
        .get_or("results", Py::List(Vec::new()))?
        .items()?
        .iter()
        .map(|page| {
            Ok(dict([
                ("url", page.get_or("url", "")?),
                ("title", page.get_or("title", "")?),
                ("text", page.get_or("text", "")?.head(MAX_PAGE)?),
            ]))
        })
        .collect::<Result<Vec<_>, Fail>>()?;
    let fetched = pages.len().into();
    Ok(Some(dict([
        ("pages", Py::List(pages)),
        ("fetched", fetched),
    ])))
}

async fn fetch_page(client: &Client, url: &Py) -> Result<Py, Fail> {
    let Py::Str(address) = url else {
        return Err(crate::python_object::type_error(&format!(
            "Invalid type for url.  Expected str or httpx.URL, got <class '{}'>: {}",
            url.type_name(),
            url.repr()
        )));
    };
    let agent = vec![(b"User-Agent".to_vec(), b"Mozilla/5.0".to_vec())];
    let response = client
        .request("GET", address, Ok(agent), Body::Raw(Vec::new()))
        .await?;
    Ok(dict([
        ("url", url.clone()),
        ("status", response.status.into()),
        ("text", shorten(&response.text(), MAX_PAGE).into()),
    ]))
}

async fn web_get_contents(providers: &Providers, urls_json: &str) -> Result<String, Fail> {
    let urls = match codec::loads(urls_json) {
        Ok(Py::List(urls)) => urls,
        Ok(url) => vec![url],
        Err(error) if codec::is_decode_error(&error) => {
            return Ok(pretty(&dict([("error", "invalid urls_json".into())])));
        }
        Err(error) => return Err(error),
    };
    let urls = &urls[..urls.len().min(MAX_URLS)];
    // Whatever goes wrong at Exa, the pages are then fetched directly.
    if let Some(key) = providers.key("EXA_API_KEY")
        && let Ok(Some(pages)) = exa_contents(providers, key, urls).await
    {
        return Ok(pretty(&pages));
    }
    let client = providers.client(15, true)?;
    let (mut pages, mut failed) = (Vec::new(), Vec::new());
    for url in urls {
        match fetch_page(&client, url).await {
            Ok(page) => pages.push(page),
            Err(error) => failed.push(dict([
                ("url", url.clone()),
                ("error", error_text(&error).into()),
            ])),
        }
    }
    let fetched = pages.len().into();
    Ok(pretty(&dict([
        ("pages", Py::List(pages)),
        ("fetched", fetched),
        ("failed", Py::List(failed)),
    ])))
}

pub fn tools() -> Vec<ToolRef> {
    vec![
        tool_fn(
            "web_research",
            "Search the web for security-relevant information.\n\nWHEN TO USE: When you need external knowledge during an engagement:\nCVE details, exploit techniques, WAF bypass methods, tool usage,\nor security documentation not in your training data.\n\nThis uses available search providers (Exa, Perplexity, or DuckDuckGo).\n\nArgs:\n    query: Search query (be specific: include CVE IDs, tool names, versions)\n    max_results: Maximum results to return (default 5)",
            parameters_schema(&[("query", None), ("max_results", Some(json!(5)))]),
            |args, _runtime| async move {
                let reply = web_research(&Providers::from_environment(), &args).await;
                Ok::<_, Fail>(Value::String(reply))
            },
        )
        .into_ref(),
        tool_fn(
            "web_get_contents",
            "Fetch and extract text content from up to 10 URLs.\n\nWHEN TO USE: After web_research returns URLs, fetch the full page\ncontent for detailed analysis.\n\nArgs:\n    urls_json: JSON array of URLs to fetch (max 10)",
            parameters_schema(&[("urls_json", None)]),
            |args, _runtime| async move {
                let urls = text_arg(&args, "urls_json", "");
                web_get_contents(&Providers::from_environment(), urls)
                    .await
                    .map(Value::String)
            },
        )
        .into_ref(),
    ]
}

#[cfg(test)]
mod tests {
    use serde_json::Value;

    use super::*;
    use crate::python_tool::parity;

    const RECORDED: &str = include_str!("../../fixtures/parity-units/web_research.json");

    #[tokio::test]
    async fn research_tools_match_the_recorded_exchanges() {
        let recorded: Value = serde_json::from_str(RECORDED).unwrap();
        parity::assert_specs_match(&recorded, &tools());
        crate::httpx::tests::replay(RECORDED, |case| async move {
            let base = format!("http://127.0.0.1:{}", case.port);
            let providers = Providers {
                exa: base.clone(),
                perplexity: base,
                env: case.env(),
            };
            let mut replies = Vec::new();
            for (tool, args) in case.steps() {
                replies.push(case.reply(match tool.as_str() {
                    "web_research" => Ok(web_research(&providers, &args).await),
                    _ => web_get_contents(&providers, text_arg(&args, "urls_json", "")).await,
                }));
            }
            replies
        })
        .await;
    }

    #[tokio::test]
    async fn graph_call_reports_bad_input() {
        let args = json!({"urls_json": "nope"});
        let reply = parity::invoke_in_graph(tools(), "web_get_contents", args, None).await;
        assert!(
            reply.contains("\"error\": \"invalid urls_json\""),
            "{reply}"
        );
    }
}
