//! sigiro's security rules, in one place.
//!
//! - [`file`]: configuration that only the user running sigiro controls, and
//!   directories only that user can enter.
//! - [`net`]: which addresses a listener may use without authentication
//!   (loopback and the tailnet), and URLs that must use HTTPS.
//!
//! Each rule hands out a value only it can build ([`file::OwnerOnlyFile`]),
//! so code that skips the check does not compile.
//! Every refusal is a [`Refusal`], whose message starts with a stable
//! `refused (<reason>)` tag.

pub mod file;
pub mod net;

use std::path::PathBuf;

/// Why sigiro refused a file, an address or a URL.
#[derive(Debug, thiserror::Error)]
pub enum Refusal {
    #[error("refused (not-owner): {path} must belong to the user running sigiro")]
    NotOwner { path: PathBuf },
    #[error(
        "refused (writable-by-others): {path} must not be writable by group or others (chmod {fix})"
    )]
    WritableByOthers { path: PathBuf, fix: &'static str },
    #[error("refused (symlink): {path} is a symlink; name the file itself")]
    Symlink { path: PathBuf },
    #[error("refused (not-a-file): {path} is not a regular file")]
    NotAFile { path: PathBuf },
    #[error("refused (unreadable): cannot read {path}: {source}")]
    Unreadable {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error(
        "refused (not-local): {what} {address} is reachable beyond this machine and the tailnet, without authentication; use a loopback or tailnet address"
    )]
    NotLocal { what: String, address: String },
    #[error("refused (insecure-url): {name} must use HTTPS unless it targets loopback")]
    InsecureUrl { name: String },
    #[error("refused (invalid-url): invalid {name}: {reason}")]
    InvalidUrl { name: String, reason: String },
}
