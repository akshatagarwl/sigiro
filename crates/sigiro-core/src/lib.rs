//! Logic shared by the native `sigiro` binary and wasm builds: DRAIN log
//! classification, SQL string escaping, and the pure state machines behind
//! the disk gate and alert delivery.

pub mod delivery;
pub mod disk_gate;
pub mod drain;
pub mod sql;
