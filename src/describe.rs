//! `GET /v1/services/{name}`: what one service's telemetry looks like, read
//! from the data itself. It knows no producer by name, so it works for any
//! agent or SDK: attribute keys come from a bounded sample with their
//! presence and JSON types, and metrics come with the OTLP metadata that says
//! how to total them. Keys that are frequent and keep one scalar type are
//! marked as promotion candidates (#93).

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

/// Rows sampled per signal, newest first.
pub(crate) const SAMPLE_ROWS: u32 = 10_000;
/// Attribute keys returned per scope, most frequent first.
pub(crate) const MAX_KEYS_PER_SCOPE: u32 = 200;
/// Share of sampled rows a key must appear in to be a promotion candidate.
const CANDIDATE_PRESENCE: f64 = 0.2;
/// Longest key that may become a column.
const MAX_CANDIDATE_KEY_LEN: usize = 128;
/// Key segments (split on `.`, `_` and `-`) that mark a credential: such a key
/// never becomes a column or appears in a column name. `input_tokens` is
/// allowed; `api.token` and `access_token` are not.
const DENIED_SEGMENTS: [&str; 8] = [
    "authorization",
    "cookie",
    "password",
    "passwd",
    "secret",
    "token",
    "apikey",
    "credential",
];
/// Resource keys that already have their own column.
const CANONICAL_KEYS: [&str; 3] = ["service.name", "service.namespace", "service.instance.id"];

fn is_credential_like(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    let segments: Vec<&str> = lower.split(['.', '_', '-']).collect();
    segments.iter().any(|s| DENIED_SEGMENTS.contains(s))
        || segments.windows(2).any(|w| w == ["api", "key"])
}

/// One attribute key seen in the sample.
#[derive(Debug, Serialize, Deserialize, ToSchema, PartialEq)]
pub struct AttributeKey {
    /// `span`, `log` or `resource`.
    pub scope: String,
    pub key: String,
    /// Share of sampled rows of this scope that carry the key, 0 to 1.
    pub presence: f64,
    /// DuckDB JSON types the values had, such as `VARCHAR`, `UBIGINT`, `DOUBLE`.
    pub types: Vec<String>,
    /// Frequent, one scalar type, and not a credential-like key.
    pub promotion_candidate: bool,
    /// What the OpenTelemetry semantic conventions say about this key; absent
    /// for a key they do not define (custom to the producer).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub otel_semconv: Option<OtelSemconv>,
}

/// A semantic convention entry, from `otel_semconv`.
#[derive(Debug, Serialize, Deserialize, ToSchema, PartialEq)]
pub struct OtelSemconv {
    /// `stable`, `development` and so on.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stability: Option<String>,
    /// Why it is deprecated, such as `renamed`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deprecated: Option<String>,
    /// Its current name, when it was renamed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub renamed_to: Option<String>,
    /// Why the old and new values are not interchangeable, when they are not.
    /// Without a caveat, `otel_semconv_attr(attrs, '<renamed_to>')` reads both.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub caveat: Option<String>,
    /// The defined type (attributes) or unit (metrics).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub defined_as: Option<String>,
}

impl OtelSemconv {
    pub(crate) fn lookup(kind: &str, name: &str) -> Option<Self> {
        let entry = crate::otel_semconv::REGISTRY.find(kind, name)?;
        Some(Self {
            stability: entry.stability.clone(),
            deprecated: entry.deprecated.clone(),
            renamed_to: entry.renamed_to.clone(),
            caveat: entry.caveat.clone(),
            defined_as: match kind {
                "metric" => entry.unit.clone(),
                _ => entry.value_type.clone(),
            },
        })
    }
}

/// One metric seen in the window.
#[derive(Debug, Serialize, Deserialize, ToSchema, PartialEq)]
pub struct MetricShape {
    pub name: String,
    /// `gauge`, `sum`, `histogram` or `exponential_histogram`.
    pub kind: String,
    pub unit: Option<String>,
    /// OTLP aggregation temporality: `delta` or `cumulative`.
    pub temporality: Option<String>,
    pub monotonic: Option<bool>,
    pub points: i64,
    /// Data point attribute keys, which split one metric into series.
    pub attribute_keys: Vec<String>,
    /// How to read a total from the stored points, from the metadata above.
    pub how_to_total: String,
    /// What the semantic conventions say about this metric name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub otel_semconv: Option<OtelSemconv>,
}

/// GET /v1/services/{name}
#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct ServiceDescription {
    pub name: String,
    /// Hours of telemetry the description covers, ending now.
    pub window_hours: u32,
    /// Rows sampled per scope (newest first, at most 10,000 each).
    pub sampled: SampledRows,
    pub attributes: Vec<AttributeKey>,
    pub metrics: Vec<MetricShape>,
    /// The semantic conventions release `otel_semconv` fields come from; the full
    /// table is queryable as `otel_semconv`.
    pub otel_semconv_version: String,
}

#[derive(Debug, Default, Serialize, Deserialize, ToSchema)]
pub struct SampledRows {
    pub spans: i64,
    pub logs: i64,
}

/// SQL that profiles the attribute keys of one service in a window.
/// `service` must already be escaped for a SQL string literal.
pub(crate) fn attributes_sql(prefix: &str, service: &str, hours: u32) -> String {
    let scope = |scope: &str| {
        format!(
            "SELECT '{scope}' AS scope, key, count(*) AS rows, \
                    (SELECT count(*) FROM {scope}_sample) AS sampled, \
                    list(DISTINCT json_type(attrs, '$.\"' || replace(key, '\"', '\\\"') || '\"')) AS types \
             FROM (SELECT unnest(json_keys(attrs)) AS key, attrs FROM {scope}_sample WHERE attrs IS NOT NULL) \
             GROUP BY key \
             ORDER BY rows DESC, key \
             LIMIT {MAX_KEYS_PER_SCOPE}"
        )
    };
    let sample = |name: &str, table: &str, column: &str| {
        format!(
            "{name}_sample AS (SELECT {column} AS attrs FROM {prefix}{table} \
             WHERE service_name = '{service}' AND timestamp > now() - INTERVAL '{hours} hours' \
             ORDER BY timestamp DESC LIMIT {SAMPLE_ROWS})"
        )
    };
    format!(
        "WITH {}, {}, {} \
         SELECT * FROM ({}) UNION ALL SELECT * FROM ({}) UNION ALL SELECT * FROM ({})",
        sample("span", "sigiro_spans", "span_attributes"),
        sample("log", "sigiro_logs", "log_attributes"),
        sample("resource", "sigiro_spans", "resource_attributes"),
        scope("span"),
        scope("log"),
        scope("resource"),
    )
}

/// SQL that lists one service's metrics in a window with their OTLP metadata.
/// `service` must already be escaped for a SQL string literal.
pub(crate) fn metrics_sql(prefix: &str, service: &str, hours: u32) -> String {
    let filter =
        format!("service_name = '{service}' AND timestamp > now() - INTERVAL '{hours} hours'");
    let keys = "list_distinct(flatten(list(json_keys(metric_attributes))))";
    format!(
        "SELECT metric_name AS name, 'gauge' AS kind, any_value(metric_unit) AS unit, \
                NULL::INTEGER AS temporality, NULL::BOOLEAN AS monotonic, count(*) AS points, {keys} AS attribute_keys \
         FROM {prefix}sigiro_metrics_gauge WHERE {filter} GROUP BY 1 \
         UNION ALL \
         SELECT metric_name, 'sum', any_value(metric_unit), any_value(aggregation_temporality), \
                bool_and(is_monotonic), count(*), {keys} \
         FROM {prefix}sigiro_metrics_sum WHERE {filter} GROUP BY 1 \
         UNION ALL \
         SELECT metric_name, 'histogram', any_value(metric_unit), any_value(aggregation_temporality), \
                NULL, count(*), {keys} \
         FROM {prefix}sigiro_metrics_histogram WHERE {filter} GROUP BY 1 \
         UNION ALL \
         SELECT metric_name, 'exponential_histogram', any_value(metric_unit), any_value(aggregation_temporality), \
                NULL, count(*), {keys} \
         FROM {prefix}sigiro_metrics_exp_histogram WHERE {filter} GROUP BY 1 \
         ORDER BY points DESC, name \
         LIMIT 500"
    )
}

/// Whether a key may become a typed column: frequent enough, one scalar
/// type (integers may widen to double), and not credential-like.
pub(crate) fn is_promotion_candidate(key: &str, presence: f64, types: &[String]) -> bool {
    if presence < CANDIDATE_PRESENCE
        || key.len() > MAX_CANDIDATE_KEY_LEN
        || CANONICAL_KEYS.contains(&key)
        || is_credential_like(key)
    {
        return false;
    }
    let scalar: Vec<&str> = types
        .iter()
        .map(String::as_str)
        .filter(|t| *t != "NULL")
        .collect();
    let numeric = |t: &str| matches!(t, "BIGINT" | "UBIGINT" | "DOUBLE");
    match scalar.as_slice() {
        [one] => matches!(*one, "VARCHAR" | "BOOLEAN") || numeric(one),
        many => !many.is_empty() && many.iter().all(|t| numeric(t)),
    }
}

/// Plain-language advice for totalling a metric, from its OTLP metadata.
pub(crate) fn how_to_total(
    kind: &str,
    temporality: Option<i64>,
    monotonic: Option<bool>,
) -> String {
    match (kind, temporality, monotonic) {
        ("gauge", _, _) => "a gauge is a level: read the latest or average value per series; never sum it".into(),
        ("sum", Some(1), Some(true)) => "delta counter: sum(value) over the window is the total".into(),
        ("sum", Some(2), Some(true)) => "cumulative counter: per series, max(value) - min(value) over the window is the increase; do not sum points".into(),
        ("sum", _, Some(false)) => "up-down counter: the latest value per series is the current level".into(),
        ("histogram" | "exponential_histogram", Some(1), _) => "delta histogram: sum count and sum over the window".into(),
        ("histogram" | "exponential_histogram", Some(2), _) => "cumulative histogram: per series, take the latest point minus the first".into(),
        _ => "temporality unknown: inspect the points before totalling".into(),
    }
}

pub(crate) fn temporality_name(temporality: Option<i64>) -> Option<String> {
    match temporality {
        Some(1) => Some("delta".into()),
        Some(2) => Some("cumulative".into()),
        _ => None,
    }
}

/// Known service names closest to `wanted`, for "did you mean".
pub(crate) fn closest_names<'a>(wanted: &str, known: &'a [String]) -> Vec<&'a str> {
    let norm = |s: &str| s.to_ascii_lowercase().replace(['_', '.', ' '], "-");
    let wanted_norm = norm(wanted);
    let mut scored: Vec<(usize, &str)> = known
        .iter()
        .map(|name| {
            (
                strsim::levenshtein(&wanted_norm, &norm(name)),
                name.as_str(),
            )
        })
        .filter(|(distance, name)| *distance <= (wanted.len().max(name.len()) / 3).max(2))
        .collect();
    scored.sort();
    scored.into_iter().take(3).map(|(_, name)| name).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn types(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_owned()).collect()
    }

    fn candidate(key: &str, presence: f64, list: &[&str]) -> bool {
        is_promotion_candidate(key, presence, &types(list))
    }

    #[test]
    fn frequent_scalar_keys_are_candidates() {
        assert!(candidate("gen_ai.tool.name", 0.97, &["VARCHAR"]));
        assert!(candidate(
            "pi.tool.input.bytes",
            0.9,
            &["UBIGINT", "DOUBLE"]
        ));
        assert!(candidate("flag", 0.5, &["BOOLEAN", "NULL"]));
        assert!(candidate("input_tokens", 1.0, &["UBIGINT"]));
        assert!(candidate("gen_ai.usage.output_tokens", 1.0, &["UBIGINT"]));
    }

    #[test]
    fn rare_mixed_nested_or_secret_keys_are_not() {
        assert!(!candidate("gen_ai.usage.input_tokens", 0.006, &["UBIGINT"]));
        assert!(!candidate("http.status", 0.9, &["VARCHAR", "UBIGINT"]));
        assert!(!candidate("payload", 0.9, &["OBJECT"]));
        assert!(!candidate(
            "http.request.header.authorization",
            0.9,
            &["VARCHAR"]
        ));
        assert!(!candidate("auth.token", 0.9, &["VARCHAR"]));
        assert!(!candidate("access_token", 0.9, &["VARCHAR"]));
        assert!(!candidate("x-api-key", 0.9, &["VARCHAR"]));
        assert!(!candidate("service.name", 1.0, &["VARCHAR"]));
        assert!(!candidate("empty", 0.9, &["NULL"]));
    }

    #[test]
    fn totals_follow_otlp_metadata_not_metric_names() {
        assert!(how_to_total("sum", Some(1), Some(true)).starts_with("delta counter"));
        assert!(how_to_total("sum", Some(2), Some(true)).starts_with("cumulative counter"));
        assert!(how_to_total("gauge", None, None).contains("never sum"));
        assert!(how_to_total("sum", Some(2), Some(false)).starts_with("up-down"));
    }

    #[test]
    fn a_misspelled_service_gets_the_closest_names() {
        let known = vec![
            "claude-code".to_owned(),
            "checkout".to_owned(),
            "pi".to_owned(),
        ];
        assert_eq!(closest_names("claude_code", &known), ["claude-code"]);
        assert_eq!(closest_names("Checkout", &known), ["checkout"]);
        assert!(closest_names("inventory-service", &known).is_empty());
    }
}
