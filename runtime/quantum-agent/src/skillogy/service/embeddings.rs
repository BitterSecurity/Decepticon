//! Embeddings through the LiteLLM proxy that the agents already use.
//!
//! Nothing here fails to its caller. Without a proxy, or when a request fails,
//! an input gives `None` and search stays lexical.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use quantum_agent_harness::agents::Fut;
use quantum_agent_harness::quantum_agent::pycompat::py_json_dumps;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::log;

const DEFAULT_MODEL: &str = "openai/text-embedding-3-small";
const DEFAULT_DIM: i64 = 1536;
const KNOWN_DIMS: [(&str, i64); 8] = [
    ("openai/text-embedding-3-large", 3072),
    ("text-embedding-3-large", 3072),
    ("voyage/voyage-3", 1024),
    ("voyage/voyage-3-lite", 512),
    ("voyage-3", 1024),
    ("voyage-3-lite", 512),
    ("gemini/gemini-embedding-001", 3072),
    ("gemini-embedding-001", 3072),
];
const OPENAI_MODELS: [&str; 4] = [
    "openai/text-embedding-3-small",
    "openai/text-embedding-3-large",
    "text-embedding-3-small",
    "text-embedding-3-large",
];
const BACKOFF_CAP: f64 = 30.0;

/// How long one caller may wait.
struct Patience {
    attempts: u32,
    timeout: Duration,
}

/// The backfill runs outside of any request, so it can wait for a rate limit.
const INGEST: Patience = Patience {
    attempts: 6,
    timeout: Duration::from_secs(30),
};
/// A search must not make the agent wait; the proxy already tries again.
const QUERY: Patience = Patience {
    attempts: 1,
    timeout: Duration::from_secs(5),
};

struct Proxy {
    url: String,
    key: String,
}

type Pause = Arc<dyn Fn(Duration) -> Fut<'static, ()> + Send + Sync>;
pub(super) type Vector = Vec<f64>;

pub(super) struct Embedder {
    model: String,
    dimension: i64,
    proxy: Option<Proxy>,
    cache: PathBuf,
    pub(super) pause: Pause,
}

pub(super) fn sha256(text: &str) -> String {
    format!("{:x}", Sha256::digest(text))
}

fn dimension(configured: &str, model: &str) -> i64 {
    if let Some(dim) = configured.parse().ok().filter(|dim| *dim > 0) {
        return dim;
    }
    let known = KNOWN_DIMS.iter().find(|(name, _)| *name == model);
    known.map_or(DEFAULT_DIM, |(_, dim)| *dim)
}

/// The proxy, if the selected model can be used through it. Compose passes the
/// OpenAI key as a sign that the default route works; unset means no sign.
fn proxy(model: &str, lookup: &dyn Fn(&str) -> Option<String>) -> Option<Proxy> {
    let set = |name: &str| {
        let value = lookup(name)?.trim().to_owned();
        (!value.is_empty()).then_some(value)
    };
    let url = set("DECEPTICON_LLM__PROXY_URL")?;
    let key = set("DECEPTICON_LLM__PROXY_API_KEY")?;
    if let Some(openai) = lookup("DECEPTICON_SKILLOGY_OPENAI_API_KEY")
        && OPENAI_MODELS.contains(&model)
    {
        let openai = openai.trim().to_lowercase();
        if openai.is_empty() || openai.starts_with("your-") || openai.contains("placeholder") {
            return None;
        }
    }
    let url = url.trim_end_matches('/').to_owned();
    Some(Proxy { url, key })
}

/// The value as a vector, if it is finite, not zero and has the dimension.
fn valid_vector(value: &Value, dimension: i64) -> Option<Vector> {
    let items = value.as_array()?;
    if i64::try_from(items.len()) != Ok(dimension) {
        return None;
    }
    let vector: Vector = items.iter().map(Value::as_f64).collect::<Option<_>>()?;
    let usable = vector.iter().all(|item| item.is_finite()) && vector.iter().any(|x| *x != 0.0);
    usable.then_some(vector)
}

/// The wait before the next attempt: the server's, or an exponential one.
fn delay(attempt: u32, retry_after: Option<&str>) -> Duration {
    let asked = retry_after
        .and_then(|text| text.trim().parse::<f64>().ok())
        .filter(|seconds| *seconds > 0.0)
        .map(|seconds| seconds.min(BACKOFF_CAP));
    let backoff = f64::from(1_u32 << attempt.min(16)).min(BACKOFF_CAP);
    Duration::from_secs_f64(asked.unwrap_or(backoff))
}

/// The vectors of an OpenAI-shaped reply, in the order of the inputs.
fn reply_vectors(reply: &Value) -> Result<Vec<Value>, String> {
    let rows = reply["data"].as_array().ok_or("KeyError")?;
    let mut rows: Vec<_> = rows.iter().collect();
    rows.sort_by_key(|row| row["index"].as_i64().unwrap_or(0));
    rows.into_iter()
        .map(|row| match &row["embedding"] {
            Value::Null | Value::Bool(_) | Value::Number(_) => Err("TypeError".to_owned()),
            embedding => Ok(embedding.clone()),
        })
        .collect()
}

impl Embedder {
    pub fn from_lookup(lookup: &dyn Fn(&str) -> Option<String>) -> Self {
        let text = |name: &str| lookup(name).unwrap_or_default().trim().to_owned();
        let model = lookup("DECEPTICON_SKILLOGY_EMBED_MODEL")
            .map_or(DEFAULT_MODEL.to_owned(), |model| model.trim().to_owned());
        let cache = match text("DECEPTICON_SKILLOGY_EMBED_CACHE") {
            path if path.is_empty() => std::env::temp_dir().join("decepticon-skillogy-embed"),
            path => path.into(),
        };
        Self {
            dimension: dimension(&text("DECEPTICON_SKILLOGY_EMBED_DIM"), &model),
            proxy: proxy(&model, lookup),
            model,
            cache,
            pause: Arc::new(|delay| Box::pin(tokio::time::sleep(delay))),
        }
    }

    pub fn model(&self) -> &str {
        &self.model
    }

    pub fn dimension(&self) -> i64 {
        self.dimension
    }

    /// Whether a proxy and the credential of the selected model are configured.
    pub fn available(&self) -> bool {
        self.proxy.is_some()
    }

    fn cache_file(&self, text: &str) -> PathBuf {
        let key = sha256(&format!("{}\n{text}", self.model));
        self.cache.join(format!("{key}.json"))
    }

    fn cached(&self, text: &str) -> Option<Vector> {
        let stored = std::fs::read_to_string(self.cache_file(text)).ok()?;
        valid_vector(&serde_json::from_str(&stored).ok()?, self.dimension)
    }

    fn store(&self, text: &str, vector: &Vector) {
        let written = std::fs::create_dir_all(&self.cache)
            .and_then(|()| std::fs::write(self.cache_file(text), py_json_dumps(&json!(vector))));
        if let Err(error) = written {
            log(
                "DEBUG",
                format!("skillogy embedding cache not written: {error}"),
            );
        }
    }

    async fn request(
        &self,
        proxy: &Proxy,
        inputs: &[&str],
        patience: &Patience,
    ) -> Result<Vec<Value>, String> {
        let client = reqwest::Client::builder()
            .connect_timeout(patience.timeout)
            .read_timeout(patience.timeout)
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|error| error.to_string())?;
        let mut attempt = 0;
        loop {
            let response = client
                .post(format!("{}/v1/embeddings", proxy.url))
                .bearer_auth(&proxy.key)
                .json(&json!({"model": self.model, "input": inputs}))
                .send()
                .await
                .map_err(|error| error.without_url().to_string())?;
            let status = response.status();
            if status.is_success() {
                let reply = response.json().await;
                return reply_vectors(&reply.map_err(|error| error.without_url().to_string())?);
            }
            let transient = matches!(status.as_u16(), 429 | 500 | 502 | 503 | 504);
            attempt += 1;
            if !transient || attempt == patience.attempts {
                return Err(format!("HTTP {status}"));
            }
            let retry_after = response.headers().get("Retry-After");
            let wait = delay(
                attempt - 1,
                retry_after.and_then(|value| value.to_str().ok()),
            );
            log(
                "INFO",
                format!(
                    "skillogy embedding {}; retry {attempt}/{} in {:.1}s",
                    status.as_u16(),
                    patience.attempts - 1,
                    wait.as_secs_f64()
                ),
            );
            (self.pause)(wait).await;
        }
    }

    async fn embed(&self, texts: &[&str], patience: &Patience) -> Vec<Option<Vector>> {
        let mut results: Vec<_> = texts.iter().map(|text| self.cached(text)).collect();
        let misses: Vec<_> = (0..texts.len())
            .filter(|at| results[*at].is_none())
            .collect();
        let Some(proxy) = self.proxy.as_ref().filter(|_| !misses.is_empty()) else {
            return results;
        };
        let inputs: Vec<_> = misses.iter().map(|at| texts[*at]).collect();
        let vectors = match self.request(proxy, &inputs, patience).await {
            Ok(vectors) if vectors.len() == misses.len() => vectors,
            Ok(vectors) => {
                let (got, expected) = (vectors.len(), misses.len());
                log(
                    "WARNING",
                    format!("skillogy embedding count mismatch ({got} != {expected})"),
                );
                return results;
            }
            Err(error) => {
                log(
                    "WARNING",
                    format!("skillogy embedding request failed ({error}); falling back"),
                );
                return results;
            }
        };
        for (at, vector) in misses.into_iter().zip(&vectors) {
            results[at] = valid_vector(vector, self.dimension);
            match &results[at] {
                Some(vector) => self.store(texts[at], vector),
                None => log(
                    "WARNING",
                    format!("skillogy embedding invalid for input {at}; falling back"),
                ),
            }
        }
        results
    }

    /// One vector per text for the backfill, or `None` where there is none.
    pub async fn embed_batch(&self, texts: &[&str]) -> Vec<Option<Vector>> {
        self.embed(texts, &INGEST).await
    }

    /// The vector of a search text. Gives up after one short attempt.
    pub async fn embed_query(&self, text: &str) -> Option<Vector> {
        self.embed(&[text], &QUERY).await.pop().flatten()
    }
}
