//! OTLP conformance: payloads that real exporters send, decoded the way the
//! server decodes them. Each case names the issue it guards. A valid item must
//! never be lost because another item in the same request is odd.

use arrow::array::{Array, Int64Array, StringArray, TimestampMicrosecondArray};
use arrow::record_batch::RecordBatch;
use sigiro_segments::{InputFormat, transform_logs, transform_metrics, transform_traces_split};

const TIME_NS: &str = "1700000000000000000";

fn strings(batch: &RecordBatch, name: &str) -> Vec<String> {
    let column = batch
        .column(batch.schema().index_of(name).unwrap())
        .as_any()
        .downcast_ref::<StringArray>()
        .unwrap();
    (0..column.len())
        .map(|row| column.value(row).to_owned())
        .collect()
}

/// A resource with the given `service.name`, or with none.
fn resource(service_name: Option<&str>) -> serde_json::Value {
    match service_name {
        Some(name) => serde_json::json!({"attributes": [
            {"key": "service.name", "value": {"stringValue": name}}
        ]}),
        None => serde_json::json!({}),
    }
}

/// How each service name is stored: placeholders as sent, nothing as
/// `unknown_service`. One resource per case plus a named one, in that order.
const SERVICE_NAME_CASES: [(Option<&str>, &str); 4] = [
    (None, "unknown_service"),
    (Some(""), "unknown_service"),
    (Some("unknown_service:python3"), "unknown_service:python3"),
    (Some("checkout"), "checkout"),
];

/// #87: no span is dropped for its service name, and none is stored with an
/// empty one. A missing name used to fail the whole request.
#[test]
fn spans_without_a_service_name_are_stored_as_unknown_service() {
    let resource_spans: Vec<_> = SERVICE_NAME_CASES
        .iter()
        .enumerate()
        .map(|(i, (name, _))| {
            serde_json::json!({
                "resource": resource(*name),
                "scopeSpans": [{"spans": [{
                    "traceId": "33333333333333333333333333333333",
                    "spanId": format!("444444444444444{i}"),
                    "name": "op", "kind": 1,
                    "startTimeUnixNano": TIME_NS, "endTimeUnixNano": TIME_NS,
                }]}],
            })
        })
        .collect();
    let body = serde_json::to_vec(&serde_json::json!({"resourceSpans": resource_spans})).unwrap();

    let split = transform_traces_split(&body, InputFormat::Json).unwrap();

    let expected: Vec<_> = SERVICE_NAME_CASES.iter().map(|(_, s)| *s).collect();
    assert_eq!(strings(&split.spans, "service_name"), expected);
}

/// #87: logs follow the same rule; none is skipped for its service name.
#[test]
fn logs_without_a_service_name_are_stored_as_unknown_service() {
    let resource_logs: Vec<_> = SERVICE_NAME_CASES
        .iter()
        .map(|(name, _)| {
            serde_json::json!({
                "resource": resource(*name),
                "scopeLogs": [{"logRecords": [
                    {"timeUnixNano": TIME_NS, "body": {"stringValue": "x"}}
                ]}],
            })
        })
        .collect();
    let body = serde_json::to_vec(&serde_json::json!({"resourceLogs": resource_logs})).unwrap();

    let (batch, rejected) = transform_logs(&body, InputFormat::Json).unwrap();

    assert_eq!(rejected, 0);
    let expected: Vec<_> = SERVICE_NAME_CASES.iter().map(|(_, s)| *s).collect();
    assert_eq!(strings(&batch, "service_name"), expected);
}

/// #87: metrics stored an empty service name; every metric family now
/// follows the span and log rule.
#[test]
fn metrics_without_a_service_name_are_stored_as_unknown_service() {
    let resource_metrics: Vec<_> = SERVICE_NAME_CASES
        .iter()
        .map(|(name, _)| {
            serde_json::json!({
                "resource": resource(*name),
                "scopeMetrics": [{"metrics": [
                    {"name": "g", "gauge": {"dataPoints": [
                        {"timeUnixNano": TIME_NS, "asDouble": 1.0}
                    ]}},
                    {"name": "s", "sum": {
                        "aggregationTemporality": 2, "isMonotonic": true,
                        "dataPoints": [{"timeUnixNano": TIME_NS, "asInt": "7"}]
                    }},
                    {"name": "h", "histogram": {
                        "aggregationTemporality": 2,
                        "dataPoints": [{"timeUnixNano": TIME_NS, "count": "1",
                            "sum": 1.0, "bucketCounts": ["1"], "explicitBounds": []}]
                    }},
                    {"name": "e", "exponentialHistogram": {
                        "aggregationTemporality": 2,
                        "dataPoints": [{"timeUnixNano": TIME_NS, "count": "1",
                            "sum": 1.0, "scale": 0, "zeroCount": "1"}]
                    }}
                ]}],
            })
        })
        .collect();
    let body =
        serde_json::to_vec(&serde_json::json!({"resourceMetrics": resource_metrics})).unwrap();

    let batches = transform_metrics(&body, InputFormat::Json).unwrap();

    assert_eq!(batches.skipped.total(), 0);
    let expected: Vec<_> = SERVICE_NAME_CASES.iter().map(|(_, s)| *s).collect();
    for batch in [
        &batches.gauge,
        &batches.sum,
        &batches.histogram,
        &batches.exp_histogram,
    ] {
        assert_eq!(strings(batch.as_ref().unwrap(), "service_name"), expected);
    }
}

const START_NS: u64 = 1_700_000_000_000_000_000;

fn span(span_id: &str, name: &str, start_ns: u64, end_ns: u64) -> serde_json::Value {
    serde_json::json!({
        "traceId": "33333333333333333333333333333333",
        "spanId": span_id,
        "name": name,
        "kind": 1,
        "startTimeUnixNano": start_ns.to_string(),
        "endTimeUnixNano": end_ns.to_string(),
    })
}

fn traces(spans: Vec<serde_json::Value>) -> Vec<u8> {
    serde_json::to_vec(&serde_json::json!({
        "resourceSpans": [{
            "resource": {"attributes": [
                {"key": "service.name", "value": {"stringValue": "conformance"}}
            ]},
            "scopeSpans": [{"spans": spans}],
        }]
    }))
    .unwrap()
}

fn column<'a, T: 'static>(batch: &'a RecordBatch, name: &str) -> &'a T {
    batch
        .column(batch.schema().index_of(name).unwrap())
        .as_any()
        .downcast_ref::<T>()
        .unwrap()
}

/// #224: clock skew can put a span's end before its start. Rejecting it used
/// to fail the whole request, so every other span in it was lost.
#[test]
fn a_span_that_ends_before_it_starts_keeps_the_request() {
    let body = traces(vec![
        span("4444444444444444", "ok", START_NS, START_NS + 5_000),
        span(
            "5555555555555555",
            "skewed",
            START_NS + 9_000,
            START_NS + 2_000,
        ),
    ]);

    let split = transform_traces_split(&body, InputFormat::Json).unwrap();

    assert_eq!(split.spans.num_rows(), 2);
    assert_eq!(split.clamped_spans, 1);
    let names = column::<StringArray>(&split.spans, "span_name");
    let starts = column::<TimestampMicrosecondArray>(&split.spans, "timestamp");
    let ends = column::<TimestampMicrosecondArray>(&split.spans, "end_timestamp");
    let durations = column::<Int64Array>(&split.spans, "duration");
    assert_eq!(names.value(0), "ok");
    assert_eq!(durations.value(0), 5);
    assert_eq!(names.value(1), "skewed");
    assert_eq!(durations.value(1), 0);
    assert_eq!(ends.value(1), starts.value(1));
}

/// Well-ordered spans are not reported as clamped.
#[test]
fn ordered_spans_are_not_clamped() {
    let body = traces(vec![span("4444444444444444", "ok", START_NS, START_NS)]);

    let split = transform_traces_split(&body, InputFormat::Json).unwrap();

    assert_eq!(split.spans.num_rows(), 1);
    assert_eq!(split.clamped_spans, 0);
}
