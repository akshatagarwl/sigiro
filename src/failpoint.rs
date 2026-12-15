//! Named points where a test makes sigiro fail on purpose.
//!
//! The points act only in a build with the `failpoints` feature; without it
//! every function here does nothing. A point is set from the `FAILPOINTS`
//! environment variable in the `fail` crate's syntax, for example
//! `ingest.after_commit=3*off->return(kill)`: pass three times, then act on
//! every later hit. The actions are:
//!
//! * `return(kill)` ends the process with SIGKILL at that point, as a crash or
//!   a power cut would, with no unwinding and no flush.
//! * `return` fails the operation with an error, so the code's own failure
//!   handling runs. Only a [`hit`] point can fail; a [`reach`] point ignores it.
//! * `sleep(ms)` holds the thread there, to widen a race.
//! * `panic` panics the thread.
//! * `return(n)` gives a [`value`] point the number `n`.
//!
//! `scripts/replay-diff.sh` uses these to crash a server inside a commit, a
//! checkpoint or a writer's exit and check that a replayed request stream
//! still stores the same rows.

/// Read `FAILPOINTS`. The returned guard keeps the points set; hold it for the
/// life of the process.
#[cfg(feature = "failpoints")]
pub fn setup() -> fail::FailScenario<'static> {
    fail::FailScenario::setup()
}

/// The argument of the `return` the point `name` is set to, if it is.
#[cfg(feature = "failpoints")]
fn returned(name: &str) -> Option<Option<String>> {
    fail::fail_point!(name, Some);
    None
}

/// End the process with SIGKILL.
#[cfg(feature = "failpoints")]
fn kill(name: &str) -> ! {
    eprintln!("[failpoint] {name}: killing the process");
    // SAFETY: `kill` and `getpid` take no pointers; sending SIGKILL to this
    // process ends it here.
    unsafe { libc::kill(libc::getpid(), libc::SIGKILL) };
    loop {
        std::thread::park();
    }
}

/// A point in an operation that can fail: an error when set to `return`.
#[cfg(feature = "failpoints")]
pub(crate) fn hit(name: &str) -> anyhow::Result<()> {
    match returned(name).as_ref().map(Option::as_deref) {
        None => Ok(()),
        Some(Some("kill")) => kill(name),
        Some(_) => Err(anyhow::anyhow!("failpoint {name}")),
    }
}

/// A point in code that cannot fail: `return(kill)`, `sleep` and `panic` act.
#[cfg(feature = "failpoints")]
pub(crate) fn reach(name: &str) {
    if returned(name).flatten().as_deref() == Some("kill") {
        kill(name);
    }
}

/// A number a test replaces, set with `return(n)`.
#[cfg(feature = "failpoints")]
pub(crate) fn value(name: &str) -> Option<u64> {
    returned(name).flatten()?.parse().ok()
}

/// A point in an operation that can fail. Does nothing in this build.
#[cfg(not(feature = "failpoints"))]
#[inline]
pub(crate) fn hit(_name: &str) -> anyhow::Result<()> {
    Ok(())
}

/// A point in code that cannot fail. Does nothing in this build.
#[cfg(not(feature = "failpoints"))]
#[inline]
pub(crate) fn reach(_name: &str) {}

/// A number a test replaces. Never replaced in this build.
#[cfg(not(feature = "failpoints"))]
#[inline]
pub(crate) fn value(_name: &str) -> Option<u64> {
    None
}
