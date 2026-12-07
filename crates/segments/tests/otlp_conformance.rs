//! OTLP conformance: payloads that real exporters send, decoded the way the
//! server decodes them. Each case names the issue it guards. A valid item must
//! never be lost because another item in the same request is odd.

use arrow::array::{Int64Array, StringArray, TimestampMicrosecondArray};
use arrow::record_batch::RecordBatch;
use sigiro_segments::{InputFormat, transform_traces_split};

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
