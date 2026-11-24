//! Logic shared by the native `sigiro` binary and wasm builds: DRAIN log
//! classification, span operation names and SQL string escaping.

pub mod drain;
pub mod operation;
pub mod sql;
