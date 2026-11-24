//! Checks for `sigiro_core::operation`.
//!
//! - paired boundaries: each case that must be masked sits next to a near
//!   twin that must be kept, so the rules fail loudly in both directions;
//! - invariance: swapping a variable for another of the same kind never
//!   changes the result, and changing a constant part always does;
//! - enumeration: every length and format of each value shape is checked
//!   against a plain reference instead of a sample;
//! - idempotence: masking a masked name changes nothing.

use std::collections::HashMap;

use proptest::prelude::*;
use sigiro_core::operation::{mask, operation_name};

const INTERNAL: i32 = 1;
const SERVER: i32 = 2;
const CLIENT: i32 = 3;

/// Owned so assertions can compare results of temporaries.
fn m(name: &str) -> String {
    mask(name).into_owned()
}

fn derive(name: &str, kind: i32, attrs: &[(&str, &str)]) -> String {
    let attrs: HashMap<&str, &str> = attrs.iter().copied().collect();
    operation_name(name, kind, |k| attrs.get(k).copied())
}

#[test]
fn paired_boundaries() {
    // (must mask, expected) next to (must keep).
    let pairs = [
        ("GET /users/12345", "GET /users/{num}", "GET /v2/users"),
        ("GET /users/7", "GET /users/{num}", "api.gpt-5.6-luna"),
        ("worker-48213", "worker-{num}", "llm.claude-opus-5-5"),
        (
            "/orders/3f2a9c1e-8b7d-4e6f-a5b4-c3d2e1f0a9b8",
            "/orders/{uuid}",
            "/orders/export",
        ),
        ("/report/2026-11-24", "/report/{date}", "/report/daily"),
        ("sync 2026-11-24T10:15:00Z", "sync {date}", "sync nightly"),
        ("/commit/9f1c2ab", "/commit/{hex}", "/cafe/menu"),
        ("/blob/deadbeef42", "/blob/{hex}", "/blob/deadbeef"),
        (
            "tool_call call_DhTW1dNpxkJR7WiLMLWovUTt",
            "tool_call call_{id}",
            "tool.read_file",
        ),
        ("connect 10.0.0.1:5432", "connect {ip}", "connect primary"),
        (
            "notify ada@example.com",
            "notify {email}",
            "notify @channel",
        ),
        (
            "GET /search?q=shoes&page=2",
            "GET /search",
            "SELECT * FROM t WHERE id = ?",
        ),
        (
            "SELECT * FROM users WHERE name = 'ada'",
            "SELECT * FROM users WHERE name = {str}",
            "can't connect, won't retry",
        ),
        (
            "cron_dee1feb0b2e2_20260912_145614",
            "cron_{hex}_{num}_{num}",
            "approval.git reset --hard (destroys uncommitted changes)",
        ),
        (
            "GET /api/apps/{appId}/metrics",
            "GET /api/apps/{appId}/metrics",
            "http2",
        ),
    ];
    for (masked_in, expected, kept) in pairs {
        assert_eq!(m(masked_in), expected, "should mask: {masked_in}");
        assert_eq!(m(kept), kept, "should keep: {kept}");
    }
}

#[test]
fn attributes_take_precedence_over_the_span_name() {
    let route = [
        ("http.request.method", "GET"),
        ("http.route", "/users/{id}"),
    ];
    assert_eq!(derive("GET /users/12", SERVER, &route), "GET /users/{id}");
    // A route on a client span is not a client template.
    assert_eq!(derive("GET /users/12", CLIENT, &route), "GET /users/{num}");
    let legacy = [("http.method", "PUT"), ("http.route", "/cart")];
    assert_eq!(derive("/cart", SERVER, &legacy), "PUT /cart");
    let other = [("http.request.method", "_OTHER"), ("http.route", "/x")];
    assert_eq!(derive("x", SERVER, &other), "HTTP /x");
    let client = [
        ("http.request.method", "GET"),
        ("url.template", "/users/{id}"),
    ];
    assert_eq!(derive("GET", CLIENT, &client), "GET /users/{id}");

    let summary = [("db.query.summary", "SELECT orders")];
    assert_eq!(derive("SELECT", CLIENT, &summary), "SELECT orders");

    let rpc = [("rpc.service", "shop.Cart"), ("rpc.method", "Add")];
    assert_eq!(derive("Add", CLIENT, &rpc), "shop.Cart/Add");
    let qualified = [("rpc.service", "ignored"), ("rpc.method", "shop.Cart/Add")];
    assert_eq!(derive("x", CLIENT, &qualified), "shop.Cart/Add");

    let messaging = [
        ("messaging.operation.name", "publish"),
        ("messaging.destination.template", "orders.{region}"),
        ("messaging.destination.name", "orders.eu-1"),
    ];
    assert_eq!(
        derive("publish orders.eu-1", CLIENT, &messaging),
        "publish orders.{region}"
    );
}

#[test]
fn spans_without_template_attributes_keep_their_shape() {
    assert_eq!(
        derive("POST", SERVER, &[("http.request.method", "POST")]),
        "POST"
    );
    assert_eq!(derive("skill.sigiro", INTERNAL, &[]), "skill.sigiro");
    assert_eq!(derive("GET /x", SERVER, &[("http.route", "")]), "GET /x");
}

// --- Enumeration: every shape, not a sample. ---

#[test]
fn every_number_length() {
    for len in 1..=20 {
        let n = "9".repeat(len);
        assert_eq!(
            m(&format!("/items/{n}")),
            "/items/{num}",
            "standalone {len}"
        );
        let compound = if len >= 4 {
            "build-{num}".to_owned()
        } else {
            format!("build-{n}")
        };
        assert_eq!(m(&format!("build-{n}")), compound, "compound {len}");
    }
}

#[test]
fn every_hex_length() {
    for len in 1..=64 {
        // Starts with a letter and holds a digit, so only the hex rule applies.
        let hex: String = "a1b2c3d4e5f6".chars().cycle().take(len).collect();
        let expected = if len >= 7 {
            "/sha/{hex}".to_owned()
        } else {
            format!("/sha/{hex}")
        };
        assert_eq!(m(&format!("/sha/{hex}")), expected, "hex length {len}");
    }
}

#[test]
fn every_uuid_version_and_case() {
    for version in '1'..='8' {
        for upper in [false, true] {
            let uuid = format!("3f2a9c1e-8b7d-{version}e6f-a5b4-c3d2e1f0a9b8");
            let uuid = if upper { uuid.to_uppercase() } else { uuid };
            assert_eq!(m(&format!("/o/{uuid}/items")), "/o/{uuid}/items", "{uuid}");
        }
    }
}

#[test]
fn every_date_format() {
    let dates = [
        "2026-11-24",
        "2026-11-24T10:15",
        "2026-11-24T10:15:00",
        "2026-11-24T10:15:00.123",
        "2026-11-24T10:15:00Z",
        "2026-11-24T10:15:00+05:30",
        "2026-11-24T10:15:00-0800",
        "2026-11-24 10:15:00",
    ];
    for date in dates {
        assert_eq!(
            m(&format!("export {date} done")),
            "export {date} done",
            "{date}"
        );
    }
}

#[test]
fn every_ip_form() {
    for ip in [
        "10.0.0.1",
        "255.255.255.255",
        "10.0.0.1:80",
        "192.168.1.10:65535",
    ] {
        assert_eq!(m(&format!("dial {ip}")), "dial {ip}", "{ip}");
    }
}

// --- Invariance and idempotence over generated values. ---

fn variable() -> impl Strategy<Value = String> {
    prop_oneof![
        "[1-9][0-9]{0,15}",
        "[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}",
        "20[0-9]{2}-[01][0-9]-[0-3][0-9]",
        "[a-f][0-9][0-9a-f]{5,30}",
        "[A-Za-z][0-9][A-Za-z0-9]{14,30}",
    ]
}

fn constant() -> impl Strategy<Value = String> {
    "[a-z]{1,12}"
}

/// Names glued from the pieces the rules look at, so values sit right next
/// to separators, quotes, query strings and each other.
fn fragments() -> impl Strategy<Value = String> {
    let piece = prop_oneof![
        variable(),
        constant(),
        "[-/ _.:=,?@'{}]",
        Just("10.0.0.1".to_owned()),
        Just("a@b.io".to_owned()),
        Just("{num}".to_owned()),
    ];
    prop::collection::vec(piece, 0..12).prop_map(|pieces| pieces.concat())
}

proptest! {
    #[test]
    fn same_kind_of_variable_gives_the_same_name(a in variable(), seed in any::<u64>()) {
        // Another value of exactly the same shape: same length, digits
        // swapped for digits and letters for letters, keeping hex hex.
        let b: String = a.chars().enumerate().map(|(i, c)| {
            let step = ((seed >> (i % 64)) & 1) as u8;
            match c {
                '0'..='8' => (c as u8 + step) as char,
                'a'..='e' | 'A'..='E' => (c as u8 + step) as char,
                _ => c,
            }
        }).collect();
        prop_assert_eq!(m(&format!("GET /users/{a}/x")), m(&format!("GET /users/{b}/x")));
    }

    #[test]
    fn different_constants_give_different_names(
        a in constant(), b in constant(), v in variable(),
    ) {
        prop_assume!(a != b);
        prop_assert_ne!(m(&format!("GET /{a}/{v}")), m(&format!("GET /{b}/{v}")));
    }

    #[test]
    fn masking_is_idempotent(name in prop_oneof!["([ -~]|\\PC){0,80}", fragments()]) {
        let once = m(&name);
        prop_assert_eq!(m(&once), once);
    }
}
