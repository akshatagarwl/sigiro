//! The alert outbox's retry schedule: what one failed delivery attempt leads
//! to. The `sigiro` binary's `alerts` module records it.

/// Attempts after which a still-failing notification is `Dead`. With the
/// 5s·2ⁿ backoff capped at an hour this is about eleven hours of retrying.
pub const MAX_DELIVERY_ATTEMPTS: i32 = 20;

/// What one delivery attempt produced.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeliveryOutcome {
    /// Non-2xx HTTP status.
    Http(u16),
    Timeout,
    Connect,
    Request,
}

impl DeliveryOutcome {
    pub fn error_class(self) -> String {
        match self {
            Self::Http(status) => format!("http_{status}"),
            Self::Timeout => "timeout".into(),
            Self::Connect => "connect".into(),
            Self::Request => "request".into(),
        }
    }

    /// A 4xx other than 408/429 will not change on retry: bad URL, token, or
    /// payload. Everything else (5xx, 429, 408, timeouts, connect errors) may.
    fn is_permanent(self) -> bool {
        matches!(self, Self::Http(status) if (400..500).contains(&status) && status != 408 && status != 429)
    }
}

/// Where a failed attempt sends the row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeliveryStep {
    Retry { next_attempt_at_us: i64 },
    Dead,
}

/// The failure edge of the outbox machine. `attempts` counts earlier failures.
pub fn delivery_step(attempts: i32, outcome: DeliveryOutcome, now_us: i64) -> DeliveryStep {
    if outcome.is_permanent() || attempts.saturating_add(1) >= MAX_DELIVERY_ATTEMPTS {
        return DeliveryStep::Dead;
    }
    let exponent = attempts.clamp(0, 10) as u32;
    let delay_secs = 5_i64.saturating_mul(1_i64 << exponent).min(3_600);
    DeliveryStep::Retry {
        next_attempt_at_us: now_us + delay_secs * 1_000_000,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_delivery_failure_follows_the_table() {
        use DeliveryOutcome::{Connect, Http, Request, Timeout};
        let retry = |secs: i64| DeliveryStep::Retry {
            next_attempt_at_us: 1_000_000 + secs * 1_000_000,
        };
        let cases: &[(i32, DeliveryOutcome, DeliveryStep)] = &[
            (0, Http(500), retry(5)),
            (1, Http(503), retry(10)),
            (0, Http(429), retry(5)),
            (0, Http(408), retry(5)),
            (0, Http(302), retry(5)),
            (3, Timeout, retry(40)),
            (0, Connect, retry(5)),
            (0, Request, retry(5)),
            (10, Http(502), retry(3_600)),
            (18, Http(502), retry(3_600)),
            (19, Http(502), DeliveryStep::Dead),
            (40, Timeout, DeliveryStep::Dead),
            (0, Http(400), DeliveryStep::Dead),
            (0, Http(401), DeliveryStep::Dead),
            (0, Http(403), DeliveryStep::Dead),
            (0, Http(404), DeliveryStep::Dead),
            (0, Http(410), DeliveryStep::Dead),
        ];
        for (attempts, outcome, expected) in cases {
            assert_eq!(
                delivery_step(*attempts, *outcome, 1_000_000),
                *expected,
                "{attempts} earlier failures, then {outcome:?}"
            );
        }
    }
}
