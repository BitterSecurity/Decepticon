//! Pure CVE exploitability scoring and external response parsing.

#[path = "github_dork.rs"]
pub mod github_dork;

use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct NvdIntel {
    pub cvss: Option<f64>,
    pub cvss_vector: Option<String>,
    pub cwe: Vec<String>,
    pub published: Option<String>,
    pub summary: String,
    pub references: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct EpssIntel {
    pub epss: Option<f64>,
    pub epss_percentile: Option<f64>,
}

fn source_default() -> String {
    "nvd+epss".to_owned()
}

fn now_seconds() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |elapsed| elapsed.as_secs_f64())
}

/// One CVE's ranked intelligence record, with the Python tool's JSON fields.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Exploitability {
    pub cve_id: String,
    #[serde(default)]
    pub cvss: Option<f64>,
    #[serde(default)]
    pub cvss_vector: Option<String>,
    #[serde(default)]
    pub cwe: Vec<String>,
    #[serde(default)]
    pub epss: Option<f64>,
    #[serde(default)]
    pub epss_percentile: Option<f64>,
    #[serde(default)]
    pub kev: bool,
    #[serde(default)]
    pub published: Option<String>,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub references: Vec<String>,
    #[serde(default)]
    pub poc_links: Vec<String>,
    #[serde(default = "source_default")]
    pub source: String,
    #[serde(default = "now_seconds")]
    pub fetched_at: f64,
}

impl Exploitability {
    pub fn new(cve_id: impl Into<String>) -> Self {
        Self {
            cve_id: cve_id.into(),
            cvss: None,
            cvss_vector: None,
            cwe: Vec::new(),
            epss: None,
            epss_percentile: None,
            kev: false,
            published: None,
            summary: String::new(),
            references: Vec::new(),
            poc_links: Vec::new(),
            source: source_default(),
            fetched_at: now_seconds(),
        }
    }

    /// Combine external observations without retaining their JSON envelopes.
    pub fn enrich(mut self, nvd: NvdIntel, epss: EpssIntel) -> Self {
        self.cvss = nvd.cvss;
        self.cvss_vector = nvd.cvss_vector;
        self.cwe = nvd.cwe;
        self.published = nvd.published;
        self.summary = nvd.summary;
        self.references = nvd.references;
        self.epss = epss.epss;
        self.epss_percentile = epss.epss_percentile;
        self
    }

    pub fn score(&self) -> f64 {
        let base = self.cvss.unwrap_or(5.0);
        let adjustment = self.epss.map_or(0.0, |epss| {
            (3.0 * (epss + 0.001).log10() + 3.0).clamp(-1.0, 2.0)
        });
        let mut composite = (base + adjustment).clamp(0.0, 10.0);
        if self.kev {
            composite = composite.max(9.0);
        }
        (composite * 100.0).round_ties_even() / 100.0
    }

    pub fn to_dict(&self) -> Value {
        let mut value = serde_json::to_value(self).expect("serializable CVE record");
        value["score"] = serde_json::json!(self.score());
        value
    }
}

fn finite_number(value: &Value) -> Option<f64> {
    value.as_f64().filter(|number| number.is_finite())
}

/// Read the first NVD CVE result, preferring current CVSS v4 when available.
pub fn parse_nvd(data: &Value) -> NvdIntel {
    let Some(cve) = data["vulnerabilities"]
        .as_array()
        .and_then(|items| items.first())
        .and_then(|item| item.get("cve"))
    else {
        return NvdIntel::default();
    };
    let published = cve["published"].as_str().map(str::to_owned);
    let summary = cve["descriptions"]
        .as_array()
        .and_then(|items| {
            items
                .iter()
                .find(|item| item["lang"] == "en")
                .and_then(|item| item["value"].as_str())
        })
        .unwrap_or("")
        .to_owned();
    let metrics = &cve["metrics"];
    let metric = [
        "cvssMetricV40",
        "cvssMetricV31",
        "cvssMetricV30",
        "cvssMetricV2",
    ]
    .into_iter()
    .find_map(|key| {
        metrics[key]
            .as_array()
            .and_then(|items| items.first())
            .map(|item| &item["cvssData"])
    });
    let cvss = metric.and_then(|data| finite_number(&data["baseScore"]));
    let cvss_vector = metric.and_then(|data| data["vectorString"].as_str().map(str::to_owned));
    let cwe = cve["weaknesses"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|weakness| weakness["description"].as_array().into_iter().flatten())
        .filter_map(|description| description["value"].as_str())
        .filter(|value| value.starts_with("CWE-"))
        .map(str::to_owned)
        .collect();
    let references = cve["references"]
        .as_array()
        .into_iter()
        .flatten()
        .take(10)
        .filter_map(|reference| reference["url"].as_str())
        .filter(|url| !url.is_empty())
        .map(str::to_owned)
        .collect();
    NvdIntel {
        cvss,
        cvss_vector,
        cwe,
        published,
        summary,
        references,
    }
}

fn epss_number(value: Option<&Value>) -> Option<f64> {
    match value {
        None => Some(0.0),
        Some(Value::String(text)) => text
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|value| value.is_finite()),
        Some(value) => finite_number(value),
    }
}

/// Read FIRST's first EPSS row; an empty result means no available score.
pub fn parse_epss(data: &Value) -> EpssIntel {
    let Some(item) = data["data"].as_array().and_then(|items| items.first()) else {
        return EpssIntel::default();
    };
    EpssIntel {
        epss: epss_number(item.get("epss")),
        epss_percentile: epss_number(item.get("percentile")),
    }
}

/// Return the highest score first, retaining input order for tied scores.
pub fn rank_exploitability(mut records: Vec<Exploitability>) -> Vec<Exploitability> {
    records.sort_by(|left, right| right.score().total_cmp(&left.score()));
    records
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn python_score_cases_and_output_shape() {
        let cases = [
            (None, None, false, 5.0),
            (Some(9.8), Some(0.95), false, 10.0),
            (Some(7.5), Some(0.001), false, 6.5),
            (Some(5.0), None, true, 9.0),
            (Some(0.0), Some(0.0), false, 0.0),
        ];
        for (cvss, epss, kev, expected) in cases {
            let mut record = Exploitability::new("CVE-2024-1234");
            record.cvss = cvss;
            record.epss = epss;
            record.kev = kev;
            record.fetched_at = 100.0;
            assert_eq!(record.score(), expected);
            assert_eq!(record.to_dict()["score"], json!(expected));
            assert_eq!(record.to_dict()["source"], "nvd+epss");
            assert_eq!(record.to_dict()["fetched_at"], 100.0);
        }
    }

    #[test]
    fn nvd_v31_and_epss_strings_assemble_a_record() {
        let nvd = json!({"vulnerabilities":[{"cve":{
            "published":"2024-01-01T00:00:00",
            "descriptions":[{"lang":"ko","value":"ignored"},{"lang":"en","value":"Test bug"}],
            "metrics":{"cvssMetricV31":[{"cvssData":{"baseScore":9.8,"vectorString":"CVSS:3.1/example"}}]},
            "weaknesses":[{"description":[{"value":"CWE-89"}]}],
            "references":[{"url":"https://example.test/advisory"}]
        }}]});
        let epss = json!({"data":[{"epss":"0.85","percentile":"0.97"}]});
        let mut record =
            Exploitability::new("CVE-2024-1234").enrich(parse_nvd(&nvd), parse_epss(&epss));
        record.fetched_at = 100.0;
        let result = record.to_dict();
        assert_eq!(result["cvss"], 9.8);
        assert_eq!(result["cvss_vector"], "CVSS:3.1/example");
        assert_eq!(result["cwe"], json!(["CWE-89"]));
        assert_eq!(result["summary"], "Test bug");
        assert_eq!(result["published"], "2024-01-01T00:00:00");
        assert_eq!(
            result["references"],
            json!(["https://example.test/advisory"])
        );
        assert_eq!(result["epss"], 0.85);
        assert_eq!(result["epss_percentile"], 0.97);
    }

    #[test]
    fn nvd_chooses_v4_then_v31_then_v30_then_v2() {
        let nvd = json!({"vulnerabilities":[{"cve":{"metrics":{
            "cvssMetricV40":[{"cvssData":{"baseScore":8.7,"vectorString":"CVSS:4.0/example"}}],
            "cvssMetricV31":[{"cvssData":{"baseScore":9.8,"vectorString":"CVSS:3.1/example"}}],
            "cvssMetricV30":[{"cvssData":{"baseScore":7.5}}],
            "cvssMetricV2":[{"cvssData":{"baseScore":5.0}}]
        }}}]});
        assert_eq!(parse_nvd(&nvd).cvss, Some(8.7));
        assert_eq!(
            parse_nvd(&nvd).cvss_vector.as_deref(),
            Some("CVSS:4.0/example")
        );
        let mut fallback = nvd;
        fallback["vulnerabilities"][0]["cve"]["metrics"]["cvssMetricV40"] = json!([]);
        assert_eq!(parse_nvd(&fallback).cvss, Some(9.8));
        fallback["vulnerabilities"][0]["cve"]["metrics"]["cvssMetricV31"] = json!([]);
        assert_eq!(parse_nvd(&fallback).cvss, Some(7.5));
        fallback["vulnerabilities"][0]["cve"]["metrics"]["cvssMetricV30"] = json!([]);
        assert_eq!(parse_nvd(&fallback).cvss, Some(5.0));
    }

    #[test]
    fn sparse_responses_and_bad_epss_are_tolerated() {
        assert_eq!(
            parse_nvd(&json!({"vulnerabilities":[]})),
            NvdIntel::default()
        );
        assert_eq!(parse_epss(&json!({"data":[]})), EpssIntel::default());
        assert_eq!(parse_epss(&json!({"data":[{"epss":"invalid"}]})).epss, None);
        assert_eq!(parse_epss(&json!({"data":[{}]})).epss, Some(0.0));
        assert_eq!(
            parse_epss(&json!({"data":[{"epss":" 0.5 "}]})).epss,
            Some(0.5)
        );
    }

    #[test]
    fn nvd_returns_only_the_first_ten_reference_links() {
        let references: Vec<_> = (0..12)
            .map(|index| json!({"url": format!("https://example.test/{index}")}))
            .collect();
        let response = json!({"vulnerabilities":[{"cve":{"references":references}}]});
        let links = parse_nvd(&response).references;
        assert_eq!(links.len(), 10);
        assert_eq!(
            links.first().map(String::as_str),
            Some("https://example.test/0")
        );
        assert_eq!(
            links.last().map(String::as_str),
            Some("https://example.test/9")
        );
    }

    #[test]
    fn python_cache_record_ignores_old_score_and_fills_missing_fields() {
        let record: Exploitability = serde_json::from_value(json!({
            "cve_id":"CVE-2024-1234",
            "cvss":7.0,
            "score":10.0,
            "unknown_future_key":"ignored"
        }))
        .unwrap();
        assert_eq!(record.to_dict()["score"], 7.0);
        assert_eq!(record.to_dict()["cwe"], json!([]));
        assert_eq!(record.to_dict()["source"], "nvd+epss");
    }

    #[test]
    fn ranking_is_descending_and_stable_on_ties() {
        let mut middle = Exploitability::new("middle");
        middle.cvss = Some(7.5);
        middle.kev = true;
        let mut high = Exploitability::new("high");
        high.cvss = Some(9.8);
        high.epss = Some(0.9);
        let mut low = Exploitability::new("low");
        low.cvss = Some(5.0);
        let tied = Exploitability::new("tied");
        let names: Vec<_> = rank_exploitability(vec![low, middle, high, tied])
            .into_iter()
            .map(|record| record.cve_id)
            .collect();
        assert_eq!(names, ["high", "middle", "low", "tied"]);
    }
}
