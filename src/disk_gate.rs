//! Box-level disk-capacity gate as an explicit state machine.
//!
//! The storage-maintenance task samples `SIGIRO_DATA_DIR` and feeds each
//! sample to [`DiskCapacityState::on_sample`]; the self-heal retention run it
//! spawns reports back through [`HealGuard`]. Every transition is computed by
//! the pure [`step`] and logged once. The ingest hot path only loads one
//! `AtomicU8` ([`DiskCapacityState::is_over_cap`]).

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};

pub use sigiro_core::disk_gate::{
    DiskGateContext, DiskGateEffect, DiskGateEvent, DiskGateState, StuckReason, step,
};

/// Box-level disk-capacity gate, shared (`Arc`) between the ingest router —
/// which calls [`Self::is_over_cap`] at the top of `send` — and the
/// storage-maintenance task. `cap == 0` disables the gate entirely.
#[derive(Debug)]
pub struct DiskCapacityState {
    /// `SIGIRO_MAX_DISK_BYTES`. 0 disables the gate.
    pub(crate) cap: u64,
    /// [`DiskGateState`], encoded.
    state: AtomicU8,
    /// Most recent sampled on-disk byte size of `SIGIRO_DATA_DIR`.
    sampled_bytes: AtomicU64,
    heal_baseline_bytes: AtomicU64,
    /// Serializes load → step → store so a heal finishing during a sample
    /// cannot lose either transition. Never taken on the ingest path.
    transition: Mutex<()>,
}

/// What `/health` reports while the gate rejects ingest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct DiskGateHealth {
    #[serde(flatten)]
    pub state: DiskGateState,
    pub sampled_bytes: u64,
    pub cap_bytes: u64,
}

impl DiskCapacityState {
    pub fn new(cap: u64) -> Arc<Self> {
        let initial = if cap == 0 {
            DiskGateState::Disabled
        } else {
            DiskGateState::Open
        };
        Arc::new(Self {
            cap,
            state: AtomicU8::new(initial.encode()),
            sampled_bytes: AtomicU64::new(0),
            heal_baseline_bytes: AtomicU64::new(0),
            transition: Mutex::new(()),
        })
    }

    /// A disabled (`cap == 0`) gate, for tests that do not exercise it.
    #[cfg(test)]
    pub(crate) fn disabled() -> Arc<Self> {
        Self::new(0)
    }

    pub fn state(&self) -> DiskGateState {
        DiskGateState::decode(self.state.load(Ordering::Acquire))
    }

    /// True when ingest must be rejected. One atomic load: cheap enough for
    /// the ingest hot path.
    pub fn is_over_cap(&self) -> bool {
        self.state().rejects_ingest()
    }

    /// `Some` while the gate rejects ingest, for `/health`.
    pub fn health(&self) -> Option<DiskGateHealth> {
        let state = self.state();
        state.rejects_ingest().then(|| DiskGateHealth {
            state,
            sampled_bytes: self.sampled_bytes.load(Ordering::Relaxed),
            cap_bytes: self.cap,
        })
    }

    /// Fold a fresh sample into the gate. Returns the effect the caller must
    /// run (a self-heal retention pass), if any.
    pub fn on_sample(
        &self,
        bytes: u64,
        reliable: bool,
        retention_on: bool,
    ) -> Option<DiskGateEffect> {
        self.sampled_bytes.store(bytes, Ordering::Relaxed);
        self.apply(DiskGateEvent::Sample { bytes, reliable }, retention_on)
    }

    fn apply(&self, event: DiskGateEvent, retention_on: bool) -> Option<DiskGateEffect> {
        let _serialized = self.transition.lock();
        let from = self.state();
        let context = DiskGateContext {
            cap: self.cap,
            retention_on,
            heal_baseline_bytes: self.heal_baseline_bytes.load(Ordering::Relaxed),
        };
        let (to, effect) = step(from, event, context);
        if let Some(DiskGateEffect::SpawnHeal { baseline_bytes }) = effect {
            self.heal_baseline_bytes
                .store(baseline_bytes, Ordering::Relaxed);
        }
        if to != from {
            self.state.store(to.encode(), Ordering::Release);
            let sampled_bytes = self.sampled_bytes.load(Ordering::Relaxed);
            if to.rejects_ingest() {
                tracing::warn!(
                    ?from,
                    ?to,
                    sampled_bytes,
                    cap = self.cap,
                    "disk gate: REJECTING ingest"
                );
            } else {
                tracing::info!(
                    ?from,
                    ?to,
                    sampled_bytes,
                    cap = self.cap,
                    "disk gate: accepting ingest"
                );
            }
        }
        effect
    }

    /// Track one self-heal run. Dropping the guard without [`HealGuard::finish`]
    /// (error or panic) reports a failed run.
    pub fn start_heal(self: &Arc<Self>) -> HealGuard {
        HealGuard {
            disk: Arc::clone(self),
            reported: false,
        }
    }
}

/// Reports a self-heal run's end to the gate exactly once, on every exit
/// path — normal completion, error, or panic-unwind — so `Healing` can never
/// outlive its run.
pub struct HealGuard {
    disk: Arc<DiskCapacityState>,
    reported: bool,
}

impl HealGuard {
    pub fn finish(mut self, ok: bool) {
        self.report(ok);
    }

    fn report(&mut self, ok: bool) {
        if !self.reported {
            self.reported = true;
            // Retention is on whenever a heal ran; a finish never trips.
            self.disk.apply(DiskGateEvent::HealFinished { ok }, true);
        }
    }
}

impl Drop for HealGuard {
    fn drop(&mut self) {
        self.report(false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use DiskGateState::{Healing, Open, Stuck, Tripped};
    use StuckReason::{HealFailed, HealFreedNothing};

    const CAP: u64 = 100;

    const fn spawn(baseline_bytes: u64) -> Option<DiskGateEffect> {
        Some(DiskGateEffect::SpawnHeal { baseline_bytes })
    }

    #[test]
    fn a_heal_that_freed_nothing_ends_stuck_and_health_says_why() {
        let disk = DiskCapacityState::new(CAP);
        assert!(!disk.is_over_cap());
        assert_eq!(disk.health(), None);
        let Some(DiskGateEffect::SpawnHeal { .. }) = disk.on_sample(120, true, true) else {
            panic!("an over-cap sample must start a heal");
        };
        assert!(disk.is_over_cap());
        disk.start_heal().finish(true);
        assert_eq!(disk.state(), Tripped);
        assert_eq!(disk.on_sample(120, true, true), None);
        assert_eq!(disk.state(), Stuck(HealFreedNothing));
        let health = disk.health().unwrap();
        assert_eq!(
            serde_json::to_value(&health).unwrap(),
            serde_json::json!({"state": "stuck", "reason": "heal_freed_nothing", "sampled_bytes": 120, "cap_bytes": 100})
        );
        assert_eq!(disk.on_sample(85, true, true), None);
        assert_eq!(disk.state(), Open);
        assert_eq!(disk.health(), None);
    }

    #[test]
    fn a_panicking_heal_cannot_leave_the_gate_healing() {
        let disk = DiskCapacityState::new(CAP);
        disk.on_sample(150, true, true);
        assert_eq!(disk.state(), Healing);
        let guard = disk.start_heal();
        let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
            let _guard = guard;
            panic!("retention run panicked");
        }));
        assert!(unwound.is_err());
        assert_eq!(disk.state(), Stuck(HealFailed));
    }

    #[test]
    fn a_heal_that_frees_space_retries_until_usage_reopens_ingest() {
        let disk = DiskCapacityState::new(CAP);
        assert!(disk.on_sample(150, true, true).is_some());
        disk.start_heal().finish(true);
        assert_eq!(
            disk.on_sample(130, true, true),
            spawn(130),
            "progress earns another run"
        );
        disk.start_heal().finish(true);
        assert_eq!(disk.on_sample(70, true, true), None);
        assert_eq!(disk.state(), Open);
    }
}
