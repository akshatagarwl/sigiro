//! Logic shared by the native `sigiro` binary and wasm builds: DRAIN log
//! classification, SQL string escaping, and the state machines proved with
//! Kani (`#[cfg(kani)] mod proofs`).

pub mod delivery;
pub mod disk_gate;
pub mod drain;
pub mod sql;
