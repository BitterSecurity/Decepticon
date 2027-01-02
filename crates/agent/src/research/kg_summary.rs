//! Engagement-scoped attack graph summary for Quantum model context.

use neo4rs::{ConfigBuilder, Graph, Row, query};
use serde_json::Value;

const STATS: &str = "MATCH (n) WHERE n.engagement = $engagement \
WITH count(n) AS nodes \
OPTIONAL MATCH (s)-[r]->(d) \
WHERE s.engagement = $engagement AND r.engagement = $engagement \
  AND d.engagement = $engagement \
RETURN nodes, count(r) AS edges";
const REVISION: &str = "MATCH (n) WHERE n.engagement = $engagement \
RETURN coalesce(max(n.lastupdated), 0) AS rev";
const TOP_VULNS: &str = "MATCH (v:Vulnerability) WHERE v.engagement = $engagement \
RETURN v.key AS key, v.label AS label, coalesce(v.severity, 'info') AS severity \
LIMIT $cap";
const OPEN_ENTRYPOINTS: &str = "MATCH (e:Entrypoint) WHERE e.engagement = $engagement \
AND NOT (e)-[:HAS_VULN {engagement: $engagement}]->(:Vulnerability {engagement: $engagement}) \
RETURN e.key AS key, e.label AS label LIMIT $cap";
const CROWN_JEWELS: &str = "MATCH (c:CrownJewel) WHERE c.engagement = $engagement \
OPTIONAL MATCH p=(e:Entrypoint)-[*1..6]->(c) \
WHERE e.engagement = $engagement \
  AND all(n IN nodes(p) WHERE n.engagement = $engagement) \
  AND all(r IN relationships(p) WHERE r.engagement = $engagement) \
WITH c, count(DISTINCT p) AS paths \
RETURN c.key AS key, c.label AS label, paths LIMIT $cap";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GraphItem {
    pub key: String,
    pub label: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Vulnerability {
    pub item: GraphItem,
    pub severity: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CrownJewel {
    pub item: GraphItem,
    pub paths: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KgSnapshot {
    pub engagement: String,
    pub revision: String,
    pub nodes: i64,
    pub edges: i64,
    pub vulnerabilities: Vec<Vulnerability>,
    pub open_entrypoints: Vec<GraphItem>,
    pub crown_jewels: Vec<CrownJewel>,
}

impl KgSnapshot {
    pub fn render(&self) -> String {
        let mut sections = vec![format!(
            "## KG STATE (engagement={})\n**Nodes**: {} · **Edges**: {} · **Revision**: `{}`",
            self.engagement, self.nodes, self.edges, self.revision
        )];
        if !self.vulnerabilities.is_empty() {
            let mut lines = vec!["**Top vulnerabilities**:".to_owned()];
            for vulnerability in &self.vulnerabilities {
                let item = &vulnerability.item;
                let label = item.display_label();
                lines.push(format!(
                    "- `[{}]` {} (`{}`)",
                    vulnerability.severity.to_uppercase(),
                    label,
                    item.display_key()
                ));
            }
            sections.push(lines.join("\n"));
        }
        if !self.open_entrypoints.is_empty() {
            let mut lines = vec!["**Unexplored entrypoints**:".to_owned()];
            for item in &self.open_entrypoints {
                lines.push(format!(
                    "- {} (`{}`)",
                    item.display_label(),
                    item.display_key()
                ));
            }
            sections.push(lines.join("\n"));
        }
        if !self.crown_jewels.is_empty() {
            let mut lines = vec!["**Crown jewels**:".to_owned()];
            for jewel in &self.crown_jewels {
                let plural = if jewel.paths == 1 { "" } else { "s" };
                lines.push(format!(
                    "- {} ({} viable path{})",
                    jewel.item.display_label(),
                    jewel.paths,
                    plural
                ));
            }
            sections.push(lines.join("\n"));
        }
        sections.join("\n\n")
    }
}

impl GraphItem {
    fn display_key(&self) -> &str {
        if self.key.is_empty() { "?" } else { &self.key }
    }

    fn display_label(&self) -> &str {
        if self.label.is_empty() {
            self.display_key()
        } else {
            &self.label
        }
    }
}

pub struct KgSummaryStore {
    graph: Graph,
}

impl KgSummaryStore {
    pub fn from_graph(graph: Graph) -> Self {
        Self { graph }
    }

    pub async fn from_env() -> Result<Self, String> {
        let required = |key: &str| {
            std::env::var(key)
                .ok()
                .filter(|value| !value.trim().is_empty())
                .ok_or_else(|| format!("missing required {key}"))
        };
        let config = ConfigBuilder::default()
            .uri(required("DECEPTICON_NEO4J_URI")?)
            .user(required("DECEPTICON_NEO4J_USER")?)
            .password(required("DECEPTICON_NEO4J_PASSWORD")?)
            .db(std::env::var("DECEPTICON_NEO4J_DATABASE")
                .ok()
                .filter(|value| !value.trim().is_empty())
                .unwrap_or_else(|| "neo4j".into()))
            .build()
            .map_err(|error| error.to_string())?;
        let graph = Graph::connect(config)
            .await
            .map_err(|error| format!("Neo4j connection failed: {error}"))?;
        Ok(Self { graph })
    }

    pub async fn revision(&self, engagement: &str) -> Result<String, String> {
        check_engagement(engagement)?;
        let row = self.one(REVISION, engagement).await?;
        let value: Value = row.get("rev").map_err(|error| error.to_string())?;
        let revision = number(&value)?;
        Ok(format!("rev-{engagement}-{revision}"))
    }

    pub async fn snapshot(&self, engagement: &str) -> Result<KgSnapshot, String> {
        check_engagement(engagement)?;
        let revision = self.revision(engagement).await?;
        let stats = self.one(STATS, engagement).await?;
        let nodes = count(&stats, "nodes")?;
        let edges = count(&stats, "edges")?;

        // Python first limits Neo4j to 20 arbitrary rows, then ranks those rows.
        let mut vulnerabilities = Vec::new();
        for row in self.rows(TOP_VULNS, engagement, 20).await? {
            vulnerabilities.push(Vulnerability {
                item: item(&row)?,
                severity: string(&row, "severity")?,
            });
        }
        vulnerabilities.sort_by_key(|vulnerability| severity_rank(&vulnerability.severity));
        vulnerabilities.truncate(5);

        let mut open_entrypoints = Vec::new();
        for row in self.rows(OPEN_ENTRYPOINTS, engagement, 3).await? {
            open_entrypoints.push(item(&row)?);
        }
        let mut crown_jewels = Vec::new();
        for row in self.rows(CROWN_JEWELS, engagement, 10).await? {
            crown_jewels.push(CrownJewel {
                item: item(&row)?,
                paths: count(&row, "paths")?,
            });
        }
        Ok(KgSnapshot {
            engagement: engagement.to_owned(),
            revision,
            nodes,
            edges,
            vulnerabilities,
            open_entrypoints,
            crown_jewels,
        })
    }

    async fn one(&self, statement: &str, engagement: &str) -> Result<Row, String> {
        let mut stream = self
            .graph
            .execute(query(statement).param("engagement", engagement))
            .await
            .map_err(|error| error.to_string())?;
        stream
            .next()
            .await
            .map_err(|error| error.to_string())?
            .ok_or_else(|| "KG summary query returned no row".into())
    }

    async fn rows(&self, statement: &str, engagement: &str, cap: i64) -> Result<Vec<Row>, String> {
        let mut stream = self
            .graph
            .execute(
                query(statement)
                    .param("engagement", engagement)
                    .param("cap", cap),
            )
            .await
            .map_err(|error| error.to_string())?;
        let mut rows = Vec::new();
        while let Some(row) = stream.next().await.map_err(|error| error.to_string())? {
            rows.push(row);
        }
        Ok(rows)
    }
}

fn check_engagement(engagement: &str) -> Result<(), String> {
    let bytes = engagement.as_bytes();
    if bytes.is_empty()
        || bytes.len() > 128
        || !bytes[0].is_ascii_alphanumeric()
        || !bytes[1..]
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
    {
        return Err("invalid KG engagement label".into());
    }
    Ok(())
}

fn value(row: &Row, key: &str) -> Result<Value, String> {
    row.get(key).map_err(|error| error.to_string())
}

fn string(row: &Row, key: &str) -> Result<String, String> {
    let value = value(row, key)?;
    Ok(match value {
        Value::Null => String::new(),
        Value::String(text) => text,
        other => other.to_string(),
    })
}

fn number(value: &Value) -> Result<i64, String> {
    value
        .as_i64()
        .or_else(|| value.as_f64().map(|value| value as i64))
        .ok_or_else(|| "KG summary count was not numeric".into())
}

fn count(row: &Row, key: &str) -> Result<i64, String> {
    number(&value(row, key)?)
}

fn item(row: &Row) -> Result<GraphItem, String> {
    Ok(GraphItem {
        key: string(row, "key")?,
        label: string(row, "label")?,
    })
}

fn severity_rank(severity: &str) -> usize {
    match severity.to_ascii_lowercase().as_str() {
        "critical" => 0,
        "high" => 1,
        "medium" => 2,
        "low" => 3,
        "info" => 4,
        _ => 99,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn renders_selected_sections_and_python_severity_order() {
        let snapshot = KgSnapshot {
            engagement: "alpha".into(),
            revision: "rev-alpha-42".into(),
            nodes: 2,
            edges: 1,
            vulnerabilities: vec![Vulnerability {
                item: GraphItem {
                    key: "v-1".into(),
                    label: "RCE".into(),
                },
                severity: "critical".into(),
            }],
            open_entrypoints: vec![],
            crown_jewels: vec![CrownJewel {
                item: GraphItem {
                    key: "c-1".into(),
                    label: "Vault".into(),
                },
                paths: 1,
            }],
        };
        let output = snapshot.render();
        assert!(output.contains("## KG STATE (engagement=alpha)"));
        assert!(output.contains("**Nodes**: 2 · **Edges**: 1 · **Revision**: `rev-alpha-42`"));
        assert!(output.contains("- `[CRITICAL]` RCE (`v-1`)"));
        assert!(!output.contains("**Unexplored entrypoints**"));
        assert!(output.contains("- Vault (1 viable path)"));
        assert_eq!(severity_rank("HIGH"), 1);
        assert_eq!(severity_rank("unknown"), 99);
    }

    #[test]
    fn engagement_is_validated_before_database_reads() {
        for invalid in ["", "a/b", " space", "x\nMATCH (n)", "é"] {
            assert!(check_engagement(invalid).is_err());
        }
        assert!(check_engagement("project.alpha-2_1").is_ok());
    }

    #[tokio::test]
    #[ignore = "requires DECEPTICON_KG_SUMMARY_LIVE_TEST=1 and disposable loopback Neo4j"]
    async fn live_summary_is_scoped_and_matches_python_sections() {
        if std::env::var("DECEPTICON_KG_SUMMARY_LIVE_TEST").as_deref() != Ok("1") {
            return;
        }
        let uri = std::env::var("DECEPTICON_KG_SUMMARY_TEST_BOLT").expect("loopback Bolt URI");
        let valid_loopback = ["bolt://127.0.0.1:", "bolt://localhost:"]
            .iter()
            .filter_map(|prefix| uri.strip_prefix(prefix))
            .any(|port| port.parse::<u16>().is_ok());
        assert!(
            valid_loopback,
            "live test requires an exact loopback Bolt URI"
        );
        let password = std::env::var("DECEPTICON_KG_SUMMARY_TEST_PASSWORD").expect("password");
        let config = ConfigBuilder::default()
            .uri(uri)
            .user("neo4j")
            .password(password)
            .db("neo4j")
            .build()
            .unwrap();
        let graph = Graph::connect(config).await.unwrap();
        let store = KgSummaryStore::from_graph(graph.clone());
        let suffix = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let alpha = format!("kg-summary-a-{suffix}");
        let beta = format!("kg-summary-b-{suffix}");
        let empty_engagement = format!("kg-summary-empty-{suffix}");
        let empty = store.snapshot(&empty_engagement).await.unwrap();
        assert_eq!((empty.nodes, empty.edges), (0, 0));
        assert_eq!(empty.revision, format!("rev-{empty_engagement}-0"));
        assert_eq!(
            empty.render(),
            format!(
                "## KG STATE (engagement={empty_engagement})\n\
                 **Nodes**: 0 · **Edges**: 0 · **Revision**: `rev-{empty_engagement}-0`"
            )
        );
        graph
            .run(
                query(
                    "\
                CREATE (v:Vulnerability {key:'v1', label:'RCE', severity:'HIGH', \
                    engagement:$alpha, lastupdated:42}) \
                CREATE (:Vulnerability {key:'v2', label:null, severity:'low', \
                    engagement:$alpha, lastupdated:11}) \
                CREATE (e1:Entrypoint {key:'e1', label:'Web', engagement:$alpha, lastupdated:12}) \
                CREATE (e2:Entrypoint {key:'e2', label:'API', engagement:$alpha, lastupdated:12}) \
                CREATE (c:CrownJewel {key:'c1', label:'Vault', engagement:$alpha, lastupdated:12}) \
                CREATE (fv:Vulnerability {key:'foreign-v', label:'Foreign', severity:'critical', \
                    engagement:$beta, lastupdated:999}) \
                CREATE (fe:Entrypoint {key:'foreign-e', engagement:$beta, lastupdated:999}) \
                CREATE (e1)-[:HAS_VULN {engagement:$alpha}]->(v) \
                CREATE (e2)-[:REACHES {engagement:$alpha}]->(c) \
                CREATE (e2)-[:HAS_VULN {engagement:$beta}]->(fv) \
                CREATE (fe)-[:REACHES {engagement:$beta}]->(c)",
                )
                .param("alpha", alpha.as_str())
                .param("beta", beta.as_str()),
            )
            .await
            .unwrap();
        let snapshot = store.snapshot(&alpha).await.unwrap();
        assert_eq!(snapshot.revision, format!("rev-{alpha}-42"));
        assert_eq!((snapshot.nodes, snapshot.edges), (5, 2));
        assert_eq!(snapshot.vulnerabilities.len(), 2);
        assert_eq!(snapshot.vulnerabilities[0].item.label, "RCE");
        assert_eq!(snapshot.vulnerabilities[1].item.label, "");
        assert_eq!(snapshot.vulnerabilities[1].item.key, "v2");
        assert_eq!(snapshot.open_entrypoints.len(), 1);
        assert_eq!(snapshot.open_entrypoints[0].key, "e2");
        assert_eq!(snapshot.crown_jewels.len(), 1);
        assert_eq!(snapshot.crown_jewels[0].paths, 1);
        let rendered = snapshot.render();
        assert!(rendered.contains("**Nodes**: 5 · **Edges**: 2"));
        assert!(rendered.contains("- `[HIGH]` RCE (`v1`)"));
        assert!(rendered.contains("- `[LOW]` v2 (`v2`)"));
        assert!(rendered.contains("- API (`e2`)"));
        assert!(rendered.contains("- Vault (1 viable path)"));
        assert!(!rendered.contains("Foreign"));
        graph
            .run(
                query("MATCH (n) WHERE n.engagement IN [$alpha, $beta] DETACH DELETE n")
                    .param("alpha", alpha.as_str())
                    .param("beta", beta.as_str()),
            )
            .await
            .unwrap();
    }
}
