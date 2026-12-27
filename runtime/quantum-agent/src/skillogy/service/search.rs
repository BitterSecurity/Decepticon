//! `find_skill`: hard filters over graph edges, and a ranking by free text.
//!
//! The lexical leg uses Neo4j's full-text index, whose BM25 takes every term's
//! weight from this corpus. The semantic leg uses the vector index and is
//! optional. Reciprocal-rank fusion joins the two.

use std::collections::HashMap;
use std::sync::atomic::Ordering;

use quantum_agent_harness::prelude::Fail;
use serde_json::{Map, Value, json};

use super::backend::Backend;
use super::database::{Record, Statement, is_server_error};
use super::indexes::{FULLTEXT_INDEX, vector_names};
use super::log;
use crate::python_tool::{python_error, strip};

const LUCENE_RESERVED: &str = r#"+-&|!(){}[]^"~*?:\/"#;
const RRF_K: usize = 60;
const ENRICH: &str =
    "OPTIONAL MATCH (s)-[:IMPLEMENTS]->(t:Technique) OPTIONAL MATCH (s)-[:TAGGED]->(tg:Tag) ";
const COLLECT: &str =
    "collect(DISTINCT t.id) AS matched_mitre,      collect(DISTINCT tg.name) AS matched_tags ";
const FIELDS: &str = "s.name AS name, s.path AS path, s.subdomain AS subdomain, s.description AS description, matched_mitre, matched_tags";
const COLUMNS: &[&str] = &[
    "name",
    "path",
    "subdomain",
    "description",
    "matched_mitre",
    "matched_tags",
];

/// The arguments of one search. Empty text counts as absent.
#[derive(Default)]
pub(super) struct Find {
    pub query: Option<String>,
    pub subdomain: Option<String>,
    pub mitre_id: Option<String>,
    pub tag: Option<String>,
    pub tactic_id: Option<String>,
    pub limit: i64,
    pub allowed_path_prefixes: Vec<String>,
}

/// The filters as `WHERE` conditions, with their parameters.
struct Filters {
    conditions: Vec<&'static str>,
    acl: Option<&'static str>,
    params: Map<String, Value>,
    /// Rows to fetch from each leg, so that the fusion has enough to rank.
    candidates: i64,
}

impl Filters {
    fn new(find: &Find, limit: i64) -> Self {
        let mut filters = Self {
            conditions: Vec::new(),
            acl: None,
            params: Map::new(),
            candidates: (limit * 3).clamp(30, 100),
        };
        let edges = [
            (
                "subdomain",
                &find.subdomain,
                "(s)-[:IN_PHASE]->(:Phase {name: $subdomain})",
            ),
            ("tag", &find.tag, "(s)-[:TAGGED]->(:Tag {name: $tag})"),
            (
                "mitre_id",
                &find.mitre_id,
                "(s)-[:IMPLEMENTS]->(:Technique {id: $mitre_id})",
            ),
            (
                "tactic_id",
                &find.tactic_id,
                "(s)-[:IMPLEMENTS]->(:Technique)<-[:HAS_TECHNIQUE]-(:Tactic {id: $tactic_id})",
            ),
        ];
        for (name, value, condition) in edges {
            if let Some(value) = value.as_ref().filter(|value| !value.is_empty()) {
                filters.conditions.push(condition);
                filters.params.insert(name.into(), json!(value));
            }
        }
        if !find.allowed_path_prefixes.is_empty() {
            filters.acl = Some("ANY(p IN $allowed_path_prefixes WHERE s.path STARTS WITH p)");
            let prefixes = json!(find.allowed_path_prefixes);
            filters
                .params
                .insert("allowed_path_prefixes".into(), prefixes);
        }
        filters
    }

    /// `WHERE` for `extra`, the edge conditions and the scope; nothing if there
    /// are none.
    fn clause(&self, extra: Option<&'static str>) -> String {
        let all: Vec<_> = self
            .conditions
            .iter()
            .copied()
            .chain(extra)
            .chain(self.acl)
            .collect();
        if all.is_empty() {
            return String::new();
        }
        format!("WHERE {} ", all.join(" AND "))
    }

    /// An index call filters only after it fetched, so it fetches more when a
    /// filter will drop rows.
    fn index_limit(&self) -> i64 {
        if self.conditions.is_empty() && self.acl.is_none() {
            self.candidates
        } else {
            (self.candidates * 5).min(500)
        }
    }

    fn params(&self, extra: Value) -> Value {
        let mut params = self.params.clone();
        params.insert("cand_n".into(), json!(self.candidates));
        if let Value::Object(extra) = extra {
            params.extend(extra);
        }
        params.into()
    }
}

/// Free text as a Lucene query with every reserved character escaped. Gives
/// nothing for text without a Latin letter: the corpus is English.
pub(super) fn lucene_query(query: &str) -> String {
    if !query.bytes().any(|byte| byte.is_ascii_alphabetic()) {
        return String::new();
    }
    let mut out = String::with_capacity(query.len());
    for ch in strip(query).chars() {
        if LUCENE_RESERVED.contains(ch) {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

fn no_filter(query: &str) -> Fail {
    let message = if strip(query).is_empty() {
        "find_skill requires at least one of: query, subdomain, mitre_id, tag, tactic_id"
    } else {
        "query has no searchable English terms. The skill corpus — names, descriptions and when_to_use trigger lists — is English, so a non-English query matches nothing. Re-issue with English domain vocabulary, e.g. 'lsass dump credential memory minidump'."
    };
    python_error("ValueError", message)
}

fn labelled(mut record: Record, legs: &[&str]) -> Value {
    record.insert("matched_by".into(), json!(legs));
    record.into()
}

impl Backend {
    /// Skills that pass every filter, best match first. `matched_by` names the
    /// legs that found a skill: only `lexical` hits for a text query mean that
    /// the semantic leg did not run.
    pub async fn find_skill(&self, find: &Find) -> Result<Vec<Value>, Fail> {
        let limit = find.limit.clamp(1, 100);
        let filters = Filters::new(find, limit);
        let query = find.query.as_deref().unwrap_or("");
        let lucene = lucene_query(query);
        if lucene.is_empty() && filters.conditions.is_empty() {
            return Err(no_filter(query));
        }
        let limit = usize::try_from(limit).unwrap_or(1);
        if lucene.is_empty() {
            let rows = self.structured(&filters).await?.into_iter().take(limit);
            return Ok(rows.map(|row| labelled(row, &["structured"])).collect());
        }
        let lexical = self.lexical(query, &lucene, &filters).await?;
        let vector = self.embedder.embed_query(query).await;
        let dim = self.embedder.dimension();
        match vector.filter(|_| self.vector_ready_dim.load(Ordering::SeqCst) == dim) {
            Some(vector) => {
                let semantic = self.semantic(&vector, dim, &filters).await?;
                Ok(fuse(lexical, semantic, limit))
            }
            None => {
                let rows = lexical.into_iter().take(limit);
                Ok(rows.map(|row| labelled(row, &["lexical"])).collect())
            }
        }
    }

    /// The filters alone, by name.
    async fn structured(&self, filters: &Filters) -> Result<Vec<Record>, Fail> {
        self.by_name(&filters.clause(None), filters.params(json!({})))
            .await
    }

    async fn by_name(&self, clause: &str, params: Value) -> Result<Vec<Record>, Fail> {
        let cypher = format!(
            "MATCH (s:Skill) {clause}{ENRICH}WITH s, {COLLECT}RETURN {FIELDS} ORDER BY name LIMIT $cand_n"
        );
        self.runtime(Statement::new(cypher, params, COLUMNS)).await
    }

    async fn lexical(
        &self,
        query: &str,
        lucene: &str,
        filters: &Filters,
    ) -> Result<Vec<Record>, Fail> {
        if !self.fulltext_ready.load(Ordering::SeqCst) {
            return self.substring(query, filters).await;
        }
        let clause = filters.clause(None);
        let cypher = format!(
            "CALL db.index.fulltext.queryNodes($index_name, $lucene, {{limit: $k}}) YIELD node AS s, score {clause}{ENRICH}WITH s, score, {COLLECT}RETURN {FIELDS} ORDER BY score DESC, name LIMIT $cand_n"
        );
        let params = filters.params(json!({
            "index_name": FULLTEXT_INDEX, "lucene": lucene, "k": filters.index_limit(),
        }));
        match self.runtime(Statement::new(cypher, params, COLUMNS)).await {
            Err(error) if index_is_missing(&error) => {
                log(
                    "WARNING",
                    format!(
                        "full-text index '{FULLTEXT_INDEX}' is missing; falling back to substring matching. Multi-word queries will under-retrieve until it exists — restart skillogy to create it."
                    ),
                );
                self.substring(query, filters).await
            }
            result => result,
        }
    }

    /// The whole query as one substring. Only for a graph without the full-text
    /// index: a query of several words rarely matches.
    async fn substring(&self, query: &str, filters: &Filters) -> Result<Vec<Record>, Fail> {
        let clause = filters.clause(Some(
            "(toLower(s.name) CONTAINS toLower($query) OR toLower(coalesce(s.description, '')) CONTAINS toLower($query) OR toLower(coalesce(s.when_to_use, '')) CONTAINS toLower($query))",
        ));
        self.by_name(&clause, filters.params(json!({"query": query})))
            .await
    }

    async fn semantic(
        &self,
        vector: &[f64],
        dim: i64,
        filters: &Filters,
    ) -> Result<Vec<Record>, Fail> {
        let clause = filters.clause(None);
        let cypher = format!(
            "CALL db.index.vector.queryNodes($index_name, $k, $qvec) YIELD node AS s, score {clause}{ENRICH}WITH s, score, {COLLECT}RETURN {FIELDS}, score ORDER BY score DESC LIMIT $cand_n"
        );
        let (index, _) = vector_names(dim)?;
        let params = filters.params(json!({
            "index_name": index, "k": filters.index_limit(), "qvec": vector,
        }));
        self.runtime(Statement::new(cypher, params, COLUMNS)).await
    }
}

fn index_is_missing(error: &Fail) -> bool {
    is_server_error(error)
        && error
            .to_string()
            .to_lowercase()
            .contains("no such fulltext schema index")
}

/// Reciprocal-rank fusion by skill path. Each leg adds `1 / (60 + rank)`, so a
/// skill that both legs found ranks above one that only one leg found.
fn fuse(lexical: Vec<Record>, semantic: Vec<Record>, limit: usize) -> Vec<Value> {
    struct Hit {
        record: Record,
        legs: Vec<&'static str>,
        score: f64,
    }
    let mut hits: Vec<Hit> = Vec::new();
    let mut by_path: HashMap<String, usize> = HashMap::new();
    for (leg, records) in [("lexical", lexical), ("semantic", semantic)] {
        for (rank, record) in records.into_iter().enumerate() {
            let path = record["path"].as_str().unwrap_or("").to_owned();
            let at = *by_path.entry(path).or_insert_with(|| {
                hits.push(Hit {
                    record,
                    legs: Vec::new(),
                    score: 0.0,
                });
                hits.len() - 1
            });
            hits[at].legs.push(leg);
            hits[at].score += 1.0 / (RRF_K + rank + 1) as f64;
        }
    }
    let name = |hit: &Hit| hit.record["name"].as_str().unwrap_or("").to_owned();
    hits.sort_by(|left, right| {
        let score = right.score.total_cmp(&left.score);
        score.then_with(|| name(left).cmp(&name(right)))
    });
    let hits = hits.into_iter().take(limit);
    hits.map(|hit| labelled(hit.record, &hit.legs)).collect()
}
