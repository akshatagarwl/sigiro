//! Files and directories only the user running sigiro controls.
//!
//! A configuration file decides what sigiro reads and which ports it opens,
//! as its user, so sigiro reads one only through [`OwnerOnlyFile::read`]:
//! the file must belong to that user, must not be writable by group or
//! others, and must not be a symlink; its directory must not let another
//! user replace it. The checks run on the opened file, not on its path, so
//! the file cannot be swapped between the check and the read.

use std::io::Read as _;
use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _, OpenOptionsExt as _};
use std::path::{Path, PathBuf};

use crate::Refusal;

/// Group- or other-writable permission bits.
const WRITABLE_BY_OTHERS: u32 = 0o022;
/// The sticky bit: in a shared directory, only a file's owner may rename or
/// delete it.
const STICKY: u32 = 0o1000;

/// The contents of a file only the user running sigiro controls.
#[derive(Debug)]
pub struct OwnerOnlyFile {
    path: PathBuf,
    contents: String,
}

impl OwnerOnlyFile {
    /// Read `path`, refusing it unless only this user controls it.
    pub fn read(path: impl AsRef<Path>) -> Result<Self, Refusal> {
        let path = path.as_ref().to_path_buf();
        check_directory(&path)?;
        let unreadable = |source| Refusal::Unreadable {
            path: path.clone(),
            source,
        };
        let mut file = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(&path)
            .map_err(|source| match source.raw_os_error() {
                Some(libc::ELOOP) => Refusal::Symlink { path: path.clone() },
                _ => unreadable(source),
            })?;
        let metadata = file.metadata().map_err(unreadable)?;
        if !metadata.is_file() {
            return Err(Refusal::NotAFile { path });
        }
        if metadata.uid() != effective_uid() {
            return Err(Refusal::NotOwner { path });
        }
        if metadata.mode() & WRITABLE_BY_OTHERS != 0 {
            return Err(Refusal::WritableByOthers { path, fix: "600" });
        }
        let mut contents = String::new();
        file.read_to_string(&mut contents).map_err(unreadable)?;
        Ok(Self { path, contents })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn contents(&self) -> &str {
        &self.contents
    }
}

/// Create `dir` and its missing parents, and leave `dir` itself readable,
/// writable and enterable by this user only (mode 700), even if it existed.
#[expect(
    clippy::disallowed_methods,
    reason = "the one place sigiro sets directory permissions"
)]
pub fn create_owner_dir(dir: impl AsRef<Path>) -> std::io::Result<()> {
    let dir = dir.as_ref();
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)?;
    std::fs::set_permissions(dir, std::os::unix::fs::PermissionsExt::from_mode(0o700))
}

/// A directory another user can write to lets them replace a file in it,
/// unless its sticky bit is set (as on `/tmp`).
fn check_directory(path: &Path) -> Result<(), Refusal> {
    let dir = match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };
    let metadata = std::fs::metadata(dir).map_err(|source| Refusal::Unreadable {
        path: dir.to_path_buf(),
        source,
    })?;
    let owner_is_trusted = metadata.uid() == effective_uid() || metadata.uid() == 0;
    if !owner_is_trusted {
        return Err(Refusal::NotOwner {
            path: dir.to_path_buf(),
        });
    }
    if metadata.mode() & WRITABLE_BY_OTHERS != 0 && metadata.mode() & STICKY == 0 {
        return Err(Refusal::WritableByOthers {
            path: dir.to_path_buf(),
            fix: "700",
        });
    }
    Ok(())
}

fn effective_uid() -> u32 {
    // SAFETY: geteuid takes no arguments, touches no memory and cannot fail.
    unsafe { libc::geteuid() }
}
