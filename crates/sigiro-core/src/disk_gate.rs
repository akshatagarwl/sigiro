//! The box-level disk-capacity gate's rules, as a pure state machine. The
//! `sigiro` binary's `disk_gate` module runs it against real samples.

use serde::{Deserialize, Serialize};

/// Why a tripped gate cannot reopen on its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum StuckReason {
    /// `SIGIRO_RETENTION_DAYS=0`: nothing will ever delete data. Free disk,
    /// raise `SIGIRO_MAX_DISK_BYTES`, or enable retention.
    RetentionOff,
    /// A retention run finished and the next sample was no smaller: everything
    /// left is inside the retention window.
    HealFreedNothing,
    /// The retention run errored or panicked; see the log line before this one.
    HealFailed,
}

/// Where the gate is. Ingest is rejected in `Tripped`, `Healing`, and `Stuck`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(tag = "state", content = "reason", rename_all = "snake_case")]
pub enum DiskGateState {
    /// `SIGIRO_MAX_DISK_BYTES=0`.
    Disabled,
    /// Under the cap; ingest accepted.
    Open,
    /// Over the cap after a retention run that freed space; the next sample
    /// decides between another run and reopening.
    Tripped,
    /// Over the cap with a self-heal retention run in flight.
    Healing,
    /// Over the cap and no run can help; only falling usage reopens it.
    Stuck(StuckReason),
}

impl DiskGateState {
    pub fn rejects_ingest(self) -> bool {
        matches!(self, Self::Tripped | Self::Healing | Self::Stuck(_))
    }

    pub const fn encode(self) -> u8 {
        match self {
            Self::Disabled => 0,
            Self::Open => 1,
            Self::Tripped => 2,
            Self::Healing => 3,
            Self::Stuck(StuckReason::RetentionOff) => 4,
            Self::Stuck(StuckReason::HealFreedNothing) => 5,
            Self::Stuck(StuckReason::HealFailed) => 6,
        }
    }

    pub const fn decode(value: u8) -> Self {
        match value {
            0 => Self::Disabled,
            1 => Self::Open,
            2 => Self::Tripped,
            3 => Self::Healing,
            4 => Self::Stuck(StuckReason::RetentionOff),
            5 => Self::Stuck(StuckReason::HealFreedNothing),
            _ => Self::Stuck(StuckReason::HealFailed),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiskGateEvent {
    /// `reliable` is false when the walk hit an unreadable entry, so `bytes`
    /// is an under-count: it may trip the gate but never clear it.
    Sample {
        bytes: u64,
        reliable: bool,
    },
    HealFinished {
        ok: bool,
    },
}

/// Facts [`step`] needs besides the state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DiskGateContext {
    pub cap: u64,
    pub retention_on: bool,
    /// Bytes sampled when the last self-heal run started.
    pub heal_baseline_bytes: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiskGateEffect {
    /// Start one retention run now; record `bytes` as its baseline.
    SpawnHeal { baseline_bytes: u64 },
}

/// The whole gate. Trips at `bytes >= cap`, clears at `bytes <= 90% of cap`
/// on a reliable sample (hysteresis), and heals while runs make progress.
pub fn step(
    state: DiskGateState,
    event: DiskGateEvent,
    context: DiskGateContext,
) -> (DiskGateState, Option<DiskGateEffect>) {
    use DiskGateEvent::{HealFinished, Sample};
    use DiskGateState::{Disabled, Healing, Open, Stuck, Tripped};
    if context.cap == 0 {
        return (Disabled, None);
    }
    // u128 keeps 90% exact (no `cap/10*9` truncation that breaks small caps,
    // e.g. cap=9 would clear only at 0 bytes) while never overflowing u64.
    let clear_threshold = ((u128::from(context.cap) * 9) / 10) as u64;
    let heal = |bytes| {
        if context.retention_on {
            (
                Healing,
                Some(DiskGateEffect::SpawnHeal {
                    baseline_bytes: bytes,
                }),
            )
        } else {
            (Stuck(StuckReason::RetentionOff), None)
        }
    };
    match (state, event) {
        (Disabled, Sample { bytes, .. }) | (Open, Sample { bytes, .. }) if bytes >= context.cap => {
            heal(bytes)
        }
        (Disabled, Sample { .. }) => (Open, None),
        (
            Tripped | Healing | Stuck(_),
            Sample {
                bytes,
                reliable: true,
            },
        ) if bytes <= clear_threshold => (Open, None),
        (Tripped, Sample { bytes, .. }) if bytes < context.heal_baseline_bytes => heal(bytes),
        (Tripped, Sample { .. }) => (Stuck(StuckReason::HealFreedNothing), None),
        (Healing, HealFinished { ok: true }) => (Tripped, None),
        (Healing, HealFinished { ok: false }) => (Stuck(StuckReason::HealFailed), None),
        (state, Sample { .. } | HealFinished { .. }) => (state, None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use DiskGateEvent::{HealFinished, Sample};
    use DiskGateState::{Disabled, Healing, Open, Stuck, Tripped};
    use StuckReason::{HealFailed, HealFreedNothing, RetentionOff};

    const CAP: u64 = 100;

    fn ctx(retention_on: bool, heal_baseline_bytes: u64) -> DiskGateContext {
        DiskGateContext {
            cap: CAP,
            retention_on,
            heal_baseline_bytes,
        }
    }
    const fn sample(bytes: u64) -> DiskGateEvent {
        Sample {
            bytes,
            reliable: true,
        }
    }
    const fn under_count(bytes: u64) -> DiskGateEvent {
        Sample {
            bytes,
            reliable: false,
        }
    }
    const fn spawn(baseline_bytes: u64) -> Option<DiskGateEffect> {
        Some(DiskGateEffect::SpawnHeal { baseline_bytes })
    }

    #[test]
    fn every_disk_gate_transition_follows_the_table() {
        let cases: &[(
            DiskGateState,
            DiskGateEvent,
            DiskGateContext,
            DiskGateState,
            Option<DiskGateEffect>,
        )] = &[
            (Open, sample(50), ctx(true, 0), Open, None),
            (Open, sample(99), ctx(true, 0), Open, None),
            (Open, sample(100), ctx(true, 0), Healing, spawn(100)),
            (Open, under_count(120), ctx(true, 0), Healing, spawn(120)),
            (Open, sample(100), ctx(false, 0), Stuck(RetentionOff), None),
            (Open, HealFinished { ok: true }, ctx(true, 0), Open, None),
            (Healing, sample(120), ctx(true, 120), Healing, None),
            (Healing, sample(90), ctx(true, 120), Open, None),
            (Healing, under_count(10), ctx(true, 120), Healing, None),
            (
                Healing,
                HealFinished { ok: true },
                ctx(true, 120),
                Tripped,
                None,
            ),
            (
                Healing,
                HealFinished { ok: false },
                ctx(true, 120),
                Stuck(HealFailed),
                None,
            ),
            (Tripped, sample(90), ctx(true, 120), Open, None),
            (Tripped, sample(91), ctx(true, 120), Healing, spawn(91)),
            (Tripped, sample(110), ctx(true, 120), Healing, spawn(110)),
            (
                Tripped,
                sample(120),
                ctx(true, 120),
                Stuck(HealFreedNothing),
                None,
            ),
            (
                Tripped,
                sample(130),
                ctx(true, 120),
                Stuck(HealFreedNothing),
                None,
            ),
            (Tripped, under_count(50), ctx(true, 120), Healing, spawn(50)),
            (
                Tripped,
                HealFinished { ok: true },
                ctx(true, 120),
                Tripped,
                None,
            ),
            (
                Stuck(RetentionOff),
                sample(150),
                ctx(false, 0),
                Stuck(RetentionOff),
                None,
            ),
            (
                Stuck(RetentionOff),
                under_count(10),
                ctx(false, 0),
                Stuck(RetentionOff),
                None,
            ),
            (Stuck(RetentionOff), sample(90), ctx(false, 0), Open, None),
            (
                Stuck(HealFreedNothing),
                sample(95),
                ctx(true, 120),
                Stuck(HealFreedNothing),
                None,
            ),
            (
                Stuck(HealFreedNothing),
                sample(80),
                ctx(true, 120),
                Open,
                None,
            ),
            (Stuck(HealFailed), sample(80), ctx(true, 120), Open, None),
            (
                Stuck(HealFailed),
                HealFinished { ok: true },
                ctx(true, 120),
                Stuck(HealFailed),
                None,
            ),
            (Disabled, sample(10), ctx(true, 0), Open, None),
        ];
        for (from, event, context, to, effect) in cases {
            assert_eq!(
                step(*from, *event, *context),
                (*to, *effect),
                "{from:?} + {event:?} ({context:?})"
            );
        }
        let off = DiskGateContext {
            cap: 0,
            ..ctx(true, 0)
        };
        for state in [Open, Healing, Tripped, Stuck(RetentionOff)] {
            assert_eq!(step(state, sample(u64::MAX), off), (Disabled, None));
        }
    }

    #[test]
    fn small_caps_clear_at_exactly_ninety_percent() {
        let context = DiskGateContext {
            cap: 9,
            retention_on: false,
            heal_baseline_bytes: 0,
        };
        assert_eq!(step(Stuck(RetentionOff), sample(8), context).0, Open);
        assert_eq!(
            step(Stuck(RetentionOff), sample(9), context).0,
            Stuck(RetentionOff)
        );
    }

    #[test]
    fn every_state_round_trips_through_the_atomic() {
        for state in [
            Disabled,
            Open,
            Tripped,
            Healing,
            Stuck(RetentionOff),
            Stuck(HealFreedNothing),
            Stuck(HealFailed),
        ] {
            assert_eq!(DiskGateState::decode(state.encode()), state);
        }
    }
}

// Kani proof harnesses (`cargo kani`, CONTRIBUTING.md): the gate's rules for
// every state, event, cap and byte count.
#[cfg(kani)]
mod proofs {
    use super::*;

    fn any_state() -> DiskGateState {
        DiskGateState::decode(kani::any_where(|v: &u8| *v <= 6))
    }

    fn any_event() -> DiskGateEvent {
        if kani::any() {
            DiskGateEvent::Sample {
                bytes: kani::any(),
                reliable: kani::any(),
            }
        } else {
            DiskGateEvent::HealFinished { ok: kani::any() }
        }
    }

    fn any_context() -> DiskGateContext {
        DiskGateContext {
            cap: kani::any(),
            retention_on: kani::any(),
            heal_baseline_bytes: kani::any(),
        }
    }

    /// The atomic encoding loses nothing.
    #[kani::proof]
    fn state_round_trips_through_its_encoding() {
        let state = any_state();
        assert_eq!(DiskGateState::decode(state.encode()), state);
    }

    /// A sample at or over a non-zero cap never leaves ingest open.
    #[kani::proof]
    fn never_accepts_ingest_over_the_cap() {
        let context = any_context();
        let bytes: u64 = kani::any();
        kani::assume(context.cap > 0 && bytes >= context.cap);
        let event = DiskGateEvent::Sample {
            bytes,
            reliable: kani::any(),
        };
        let (next, _) = step(any_state(), event, context);
        assert!(next.rejects_ingest());
    }

    /// An under-count (unreliable sample) may trip an enabled gate but never
    /// reopens it.
    #[kani::proof]
    fn unreliable_sample_never_reopens() {
        let state = any_state();
        let context = any_context();
        kani::assume(state.rejects_ingest() && context.cap > 0);
        let event = DiskGateEvent::Sample {
            bytes: kani::any(),
            reliable: false,
        };
        let (next, _) = step(state, event, context);
        assert!(next.rejects_ingest());
    }

    /// A retention run is spawned exactly when the gate enters `Healing`,
    /// only with retention on, with the sampled bytes as its baseline.
    #[kani::proof]
    fn spawns_heal_exactly_on_entering_healing() {
        let state = any_state();
        let event = any_event();
        let context = any_context();
        let (next, effect) = step(state, event, context);
        match effect {
            Some(DiskGateEffect::SpawnHeal { baseline_bytes }) => {
                assert!(context.retention_on);
                assert_eq!(next, DiskGateState::Healing);
                assert!(
                    matches!(event, DiskGateEvent::Sample { bytes, .. } if bytes == baseline_bytes)
                );
            }
            None => assert!(next != DiskGateState::Healing || state == DiskGateState::Healing),
        }
    }
}
