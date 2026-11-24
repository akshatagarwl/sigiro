//! Operation names: a low-cardinality grouping key derived from a span.
//!
//! The raw `span_name` is never changed. [`operation_name`] derives a separate
//! value that groups spans of the same operation, so `GET /users/12` and
//! `GET /users/97` both become `GET /users/{num}`. It is a pure function of
//! its inputs, so ingest, SQL and a rebuild from raw rows always agree.
//!
//! Two steps, in order:
//!
//! 1. Attributes. When the span carries an OpenTelemetry template attribute
//!    (`http.route`, `url.template`, `db.query.summary`, `rpc.method`,
//!    `messaging.destination.template`), the name is built from it the way the
//!    semantic conventions build span names.
//! 2. Masking. Whatever step 1 produced, or the raw span name when it produced
//!    nothing, has its variable parts replaced by placeholders.
//!
//! Masking is idempotent: masking an already-masked name returns it unchanged.
//!
//! Bump [`OPERATION_NAME_VERSION`] whenever the output for any input changes,
//! so stored names can be told apart from freshly derived ones.

use std::borrow::Cow;
use std::sync::LazyLock;

use regex::Regex;

/// Version of the derivation rules. Bump on any change to the output.
pub const OPERATION_NAME_VERSION: u32 = 1;

/// OTLP `SpanKind` values that change which attributes apply.
const SPAN_KIND_SERVER: i32 = 2;
const SPAN_KIND_CLIENT: i32 = 3;

/// Derive the operation name of a span.
///
/// `attr` looks up a string-valued span attribute by its OpenTelemetry key.
pub fn operation_name<'a>(
    span_name: &str,
    span_kind: i32,
    attr: impl Fn(&str) -> Option<&'a str>,
) -> String {
    let chosen = from_attributes(span_kind, &attr);
    mask(chosen.as_deref().unwrap_or(span_name)).into_owned()
}

/// Build a name from semantic-convention template attributes, if present.
fn from_attributes<'a>(span_kind: i32, attr: &impl Fn(&str) -> Option<&'a str>) -> Option<String> {
    let get = |key: &str| attr(key).filter(|v| !v.is_empty());
    let method = || {
        get("http.request.method")
            .or_else(|| get("http.method"))
            .map(|m| if m == "_OTHER" { "HTTP" } else { m })
    };
    let http_template = match span_kind {
        SPAN_KIND_SERVER => get("http.route"),
        SPAN_KIND_CLIENT => get("url.template"),
        _ => None,
    };
    if let (Some(method), Some(template)) = (method(), http_template) {
        return Some(format!("{method} {template}"));
    }
    if let Some(summary) = get("db.query.summary") {
        return Some(summary.to_owned());
    }
    if let Some(rpc) = get("rpc.method") {
        return Some(match get("rpc.service") {
            Some(service) if !rpc.contains('/') => format!("{service}/{rpc}"),
            _ => rpc.to_owned(),
        });
    }
    let destination = get("messaging.destination.template");
    if let (Some(op), Some(destination)) = (get("messaging.operation.name"), destination) {
        return Some(format!("{op} {destination}"));
    }
    None
}

/// Values that span delimiters, so they are masked before the token pass.
/// Order matters: a UUID or a date would otherwise be cut into numbers.
static WHOLE_VALUES: LazyLock<[(Regex, &str); 4]> = LazyLock::new(|| {
    let re = |pattern: &str| Regex::new(pattern).expect("operation-name pattern is valid");
    [
        (
            re(r"[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}"),
            "{uuid}",
        ),
        (
            re(
                r"\d{4}-\d{2}-\d{2}(?:[T ]\d{2}:\d{2}(?::\d{2}(?:\.\d+)?)?(?:Z|[+-]\d{2}:?\d{2})?)?",
            ),
            "{date}",
        ),
        (re(r"[\w.+-]+@[\w-]+(?:\.[\w-]+)+"), "{email}"),
        (re(r"\b\d{1,3}(?:\.\d{1,3}){3}(?::\d{1,5})?\b"), "{ip}"),
    ]
});

/// A single-quoted literal, or an apostrophe after a word (`can't`). The
/// first alternative is matched only so it is skipped, which keeps prose
/// apostrophes from pairing up into a literal. `}` counts as a word end so a
/// quote after a placeholder is treated the same once its value is masked.
static QUOTED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"[\w}]'|'(?:[^'\\]|\\.)*'").expect("quoted-literal pattern is valid")
});

/// A URL query string: `?` glued to the path before it. A `?` after a space
/// is a SQL bind parameter and stays.
static QUERY_STRING: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(\S)\?\S*").expect("query-string pattern is valid"));

/// Replace the variable parts of a name with placeholders.
pub fn mask(name: &str) -> Cow<'_, str> {
    let mut out = QUERY_STRING.replace_all(name, "$1");
    let quoted = QUOTED.replace_all(&out, |caps: &regex::Captures<'_>| {
        let found = &caps[0];
        if found.starts_with('\'') {
            "{str}".to_owned()
        } else {
            found.to_owned()
        }
    });
    if let Cow::Owned(masked) = quoted {
        out = Cow::Owned(masked);
    }
    for (pattern, placeholder) in WHOLE_VALUES.iter() {
        if let Cow::Owned(masked) = pattern.replace_all(&out, *placeholder) {
            out = Cow::Owned(masked);
        }
    }
    match mask_tokens(&out) {
        Some(masked) => Cow::Owned(masked),
        None => out,
    }
}

/// Mask each maximal ASCII-alphanumeric run on its own. Returns `None` when
/// nothing changed.
fn mask_tokens(name: &str) -> Option<String> {
    let bytes = name.as_bytes();
    let mut out = String::with_capacity(name.len());
    let mut changed = false;
    let mut start = 0;
    while start < bytes.len() {
        let alnum = bytes[start].is_ascii_alphanumeric();
        let end = bytes[start..]
            .iter()
            .position(|b| b.is_ascii_alphanumeric() != alnum)
            .map_or(bytes.len(), |n| start + n);
        let run = &name[start..end];
        let placeholder = alnum
            .then(|| token_placeholder(run, segment_alone(bytes, start, end)))
            .flatten();
        changed |= placeholder.is_some();
        out.push_str(placeholder.unwrap_or(run));
        start = end;
    }
    changed.then_some(out)
}

/// True when the run is a whole path or word segment (`/users/7`, `port 7`),
/// not a piece of a compound such as `gpt-5` or `v2`.
fn segment_alone(bytes: &[u8], start: usize, end: usize) -> bool {
    let boundary = |b: Option<&u8>| b.is_none_or(|b| matches!(b, b'/' | b' ' | b'=' | b',' | b':'));
    boundary(start.checked_sub(1).and_then(|i| bytes.get(i))) && boundary(bytes.get(end))
}

/// Placeholder for one alphanumeric run, or `None` to keep it.
fn token_placeholder(run: &str, alone: bool) -> Option<&'static str> {
    let digits = run.bytes().filter(u8::is_ascii_digit).count();
    let letters = run.len() - digits;
    if letters == 0 {
        // Short numbers inside a compound are versions and model sizes
        // (`gpt-5`, `http-2`); standalone or long ones are values.
        return (alone || digits >= 4).then_some("{num}");
    }
    if digits == 0 {
        return None;
    }
    if run.len() >= 7 && run.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Some("{hex}");
    }
    (run.len() >= 16).then_some("{id}")
}
