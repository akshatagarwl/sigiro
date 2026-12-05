//! The CLI's hosted login, kept in a [sops](https://github.com/getsops/sops)
//! file encrypted to the user's age keys.
//!
//! The macOS keychain answered each read in 1.5 to 15 seconds, so every client
//! command (`status`, `mcp`) stalled before its first request, even against a
//! local server. A missing file costs nothing here, and decrypting an existing
//! one takes about 20 ms.

use crate::oauth::{CredentialStore, StoredCredentials};
use anyhow::{Context, Result, bail};
use camino::{Utf8Path, Utf8PathBuf};
use std::io::Write;
use std::process::{Command, Stdio};

pub(crate) struct SopsStore {
    path: Utf8PathBuf,
    /// Recipients and identity file a test pins instead of reading the
    /// process environment.
    #[cfg(test)]
    age: Option<(String, std::path::PathBuf)>,
}

impl SopsStore {
    pub(crate) fn new(path: Utf8PathBuf) -> Self {
        Self {
            path,
            #[cfg(test)]
            age: None,
        }
    }

    /// `sops` with an empty config, so a `.sops.yaml` in the working directory
    /// or its parents cannot change the recipients or break the call.
    fn sops(&self) -> Command {
        let mut command = Command::new("sops");
        command.args(["--config", "/dev/null"]);
        #[cfg(test)]
        if let Some((_, key_file)) = &self.age {
            command.env("SOPS_AGE_KEY_FILE", key_file);
        }
        command
    }

    fn recipients(&self) -> Result<String> {
        #[cfg(test)]
        if let Some((recipients, _)) = &self.age {
            return Ok(recipients.clone());
        }
        age_recipients()
    }

    /// `SIGIRO_CREDENTIALS_FILE`, or `sigiro/credentials.sops.json` under
    /// `$XDG_CONFIG_HOME` (`~/.config` when unset) on every platform.
    ///
    /// Not the platform config directory: on macOS that is
    /// `~/Library/Application Support`, the same `sigiro/` directory `serve`
    /// keeps its data in, so clearing the data for a schema upgrade also
    /// deleted the login. A login left there by an earlier release is moved
    /// once.
    pub(crate) fn from_config() -> Result<Self> {
        let configured = crate::config::CREDENTIALS_FILE.value()?;
        if !configured.is_empty() {
            return Ok(Self::new(configured.into()));
        }
        let xdg = crate::config::XDG_CONFIG_HOME.value()?;
        let config_home = if xdg.is_empty() {
            dirs::home_dir()
                .context("cannot determine the home directory")?
                .join(".config")
        } else {
            xdg.into()
        };
        let path = utf8(config_home.join("sigiro").join(CREDENTIALS_FILE_NAME))?;
        if let Some(platform) = dirs::config_dir() {
            let legacy = utf8(platform.join("sigiro").join(CREDENTIALS_FILE_NAME))?;
            move_legacy_login(&legacy, &path)?;
        }
        Ok(Self::new(path))
    }

    fn encrypt(&self, plaintext: &[u8]) -> Result<Vec<u8>> {
        let mut command = self.sops();
        command.args(["encrypt", "--input-type", "json", "--output-type", "json"]);
        command.args(["--age", &self.recipients()?, "/dev/stdin"]);
        run(command, plaintext).context("sops could not encrypt the Sigiro login")
    }
}

impl CredentialStore for SopsStore {
    fn read(&self) -> Result<Option<StoredCredentials>> {
        if !self.path.exists() {
            return Ok(None);
        }
        let mut command = self.sops();
        command.args(["decrypt", "--input-type", "json", "--output-type", "json"]);
        command.arg(self.path.as_str());
        let plaintext = run(command, &[])
            .with_context(|| format!("sops could not decrypt the Sigiro login in {}", self.path))?;
        serde_json::from_slice(&plaintext)
            .context("stored Sigiro credentials are malformed")
            .map(Some)
    }

    fn write(&self, credentials: &StoredCredentials) -> Result<()> {
        let plaintext =
            serde_json::to_vec(credentials).context("failed to encode Sigiro credentials")?;
        let encrypted = self.encrypt(&plaintext)?;
        let dir = self.path.parent().unwrap_or(Utf8Path::new("."));
        create_private_dir(dir)?;
        // Write beside the target and rename, so a process reading at the same
        // moment sees the old login or the new one, never half a file.
        let mut file = tempfile::NamedTempFile::new_in(dir)
            .with_context(|| format!("failed to create a temporary file in {dir}"))?;
        file.write_all(&encrypted)
            .context("failed to write the Sigiro login")?;
        file.persist(&self.path)
            .with_context(|| format!("failed to save the Sigiro login to {}", self.path))?;
        Ok(())
    }

    fn delete(&self) -> Result<bool> {
        match std::fs::remove_file(&self.path) {
            Ok(()) => Ok(true),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error).with_context(|| format!("failed to delete {}", self.path)),
        }
    }
}

fn run(mut command: Command, stdin: &[u8]) -> Result<Vec<u8>> {
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| match error.kind() {
            std::io::ErrorKind::NotFound => anyhow::anyhow!(
                "sigiro keeps its login in a sops-encrypted file, and `sops` is not on PATH; \
                 install it from https://github.com/getsops/sops"
            ),
            _ => anyhow::Error::new(error).context("failed to start sops"),
        })?;
    let mut input = child.stdin.take().context("sops has no stdin")?;
    input
        .write_all(stdin)
        .context("failed to send data to sops")?;
    drop(input);
    let output = child
        .wait_with_output()
        .context("failed to wait for sops")?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        bail!("sops exited with {}: {}", output.status, stderr.trim());
    }
    Ok(output.stdout)
}

/// The age recipients the login is encrypted to: `SIGIRO_SOPS_AGE_RECIPIENTS`,
/// then sops' own `SOPS_AGE_RECIPIENTS`, then the public keys of the identities
/// sops decrypts with, so the user who logs in can always read the login back.
fn age_recipients() -> Result<String> {
    for setting in [
        &crate::config::SOPS_AGE_RECIPIENTS,
        &crate::config::SOPS_OWN_AGE_RECIPIENTS,
    ] {
        let value = setting.value()?;
        if !value.trim().is_empty() {
            return Ok(value.trim().to_string());
        }
    }
    let files = age_key_files()?;
    for file in &files {
        let Ok(contents) = std::fs::read_to_string(file) else {
            continue;
        };
        let keys = public_keys(&contents);
        if !keys.is_empty() {
            return Ok(keys.join(","));
        }
    }
    let searched = files
        .iter()
        .map(|file| file.display().to_string())
        .collect::<Vec<_>>()
        .join(", ");
    bail!(
        "no age key to encrypt the Sigiro login to (looked in {searched}); create one with \
         `age-keygen -o ~/.config/sops/age/keys.txt` or set SIGIRO_SOPS_AGE_RECIPIENTS"
    )
}

/// Where sops looks for age identities: `SOPS_AGE_KEY_FILE`, then
/// `$XDG_CONFIG_HOME/sops/age/keys.txt` (`~/.config` when unset), then the
/// platform config directory.
fn age_key_files() -> Result<Vec<std::path::PathBuf>> {
    let non_empty = |value: String| (!value.is_empty()).then(|| std::path::PathBuf::from(value));
    let mut files = Vec::new();
    if let Some(file) = non_empty(crate::config::SOPS_AGE_KEY_FILE.value()?) {
        files.push(file);
    }
    let xdg = non_empty(crate::config::XDG_CONFIG_HOME.value()?)
        .or_else(|| dirs::home_dir().map(|home| home.join(".config")));
    for base in [xdg, dirs::config_dir()].into_iter().flatten() {
        let file = base.join("sops").join("age").join("keys.txt");
        if !files.contains(&file) {
            files.push(file);
        }
    }
    Ok(files)
}

/// The `# public key: age1…` lines `age-keygen` writes above each identity.
fn public_keys(contents: &str) -> Vec<String> {
    contents
        .lines()
        .filter_map(|line| line.trim().strip_prefix("# public key:"))
        .map(|key| key.trim().to_string())
        .filter(|key| key.starts_with("age1"))
        .collect()
}

const CREDENTIALS_FILE_NAME: &str = "credentials.sops.json";

fn utf8(path: std::path::PathBuf) -> Result<Utf8PathBuf> {
    Utf8PathBuf::from_path_buf(path)
        .map_err(|path| anyhow::anyhow!("path is not UTF-8: {}", path.display()))
}

/// Move a login from `legacy` to `path` when only `legacy` exists. A no-op
/// when they are the same file (Linux) or the new one is already there.
fn move_legacy_login(legacy: &Utf8Path, path: &Utf8Path) -> Result<()> {
    if legacy == path || path.exists() || !legacy.exists() {
        return Ok(());
    }
    create_private_dir(path.parent().unwrap_or(Utf8Path::new(".")))?;
    std::fs::rename(legacy, path)
        .with_context(|| format!("failed to move the Sigiro login from {legacy} to {path}"))
}

fn create_private_dir(dir: &Utf8Path) -> Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder
        .create(dir)
        .with_context(|| format!("failed to create {dir}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_public_keys_from_an_age_key_file() {
        let contents = "# created: 2026-07-02T14:09:20+05:30\n\
                        # public key: age1first\n\
                        AGE-SECRET-KEY-1SECRET\n\
                        # public key: age1second\n\
                        AGE-SECRET-KEY-1OTHER\n";
        assert_eq!(public_keys(contents), ["age1first", "age1second"]);
    }

    #[test]
    fn ignores_files_without_age_public_keys() {
        assert!(public_keys("AGE-SECRET-KEY-1SECRET\n# public key: ssh-ed25519 x\n").is_empty());
    }

    /// Encrypts with the real `sops` and `age-keygen`, which the Nix check
    /// provides, to a throwaway key.
    #[test]
    fn round_trips_a_login_through_sops() {
        let dir = tempfile::tempdir().unwrap();
        let key_file = dir.path().join("keys.txt");
        let keygen = Command::new("age-keygen")
            .arg("-o")
            .arg(&key_file)
            .output()
            .expect("age-keygen must be on PATH for this test");
        assert!(keygen.status.success(), "{keygen:?}");
        let recipient = public_keys(&std::fs::read_to_string(&key_file).unwrap()).remove(0);
        let path =
            Utf8PathBuf::from_path_buf(dir.path().join("nested/credentials.sops.json")).unwrap();
        let mut store = SopsStore::new(path.clone());
        store.age = Some((recipient, key_file));

        let login: StoredCredentials = serde_json::from_value(serde_json::json!({
            "access_token": "access-secret",
            "refresh_token": "refresh-secret",
            "expires_at": 1,
            "scopes": ["openid"],
            "issuer": "https://sigiro.com/api/auth",
            "resource": "https://sigiro.com",
            "endpoint": "https://sigiro.com",
            "client_id": "cli",
            "token_endpoint": "https://sigiro.com/token",
            "revocation_endpoint": "https://sigiro.com/revoke",
        }))
        .unwrap();
        store.write(&login).unwrap();

        let on_disk = std::fs::read_to_string(&path).unwrap();
        assert!(
            !on_disk.contains("refresh-secret"),
            "the file must be encrypted"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |p: &Utf8Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(&path), 0o600);
            assert_eq!(mode(path.parent().unwrap()), 0o700);
        }
        let read = store.read().unwrap().expect("the login was written");
        assert_eq!(
            serde_json::to_value(&read).unwrap(),
            serde_json::to_value(&login).unwrap()
        );
        assert!(store.delete().unwrap());
        assert!(store.read().unwrap().is_none());
    }

    #[test]
    fn moves_a_login_out_of_the_data_directory_once() {
        let dir = tempfile::tempdir().unwrap();
        let root = Utf8PathBuf::from_path_buf(dir.path().to_path_buf()).unwrap();
        let legacy = root.join("Application Support/sigiro/credentials.sops.json");
        let path = root.join(".config/sigiro/credentials.sops.json");
        std::fs::create_dir_all(legacy.parent().unwrap()).unwrap();
        std::fs::write(&legacy, "old").unwrap();

        move_legacy_login(&legacy, &path).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "old");
        assert!(!legacy.exists());

        // A newer login at the new path is never overwritten.
        std::fs::write(&legacy, "stale").unwrap();
        std::fs::write(&path, "new").unwrap();
        move_legacy_login(&legacy, &path).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "new");
        assert!(legacy.exists());

        // Same path (Linux, where both directories are ~/.config): nothing moves.
        move_legacy_login(&path, &path).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "new");
    }

    #[test]
    fn a_missing_file_is_no_login_and_does_not_run_sops() {
        let dir = tempfile::tempdir().unwrap();
        let path = Utf8PathBuf::from_path_buf(dir.path().join("credentials.sops.json")).unwrap();
        let store = SopsStore::new(path);
        assert!(store.read().unwrap().is_none());
        assert!(!store.delete().unwrap());
    }
}
