//! What sigiro keeps of a session's text, with the defaults Atuin Threads has once its capture
//! is on (`capture_tools = true`, `secrets_filter = true`): the user's prompts and the model's
//! replies, and each tool call's input and output, every one redacted with Atuin's patterns
//! ([`crate::secrets`]) and held to 64 KiB. Reasoning, system prompts and harness text are not
//! kept. A tool call that involves a credential keeps less:
//!
//! | The call | What is kept |
//! |---|---|
//! | runs a command `secrets_filter` recognises a credential in | the tool's name only |
//! | writes to a credential file (`.env`, `~/.aws/credentials`, ...) | its input without what it writes, no output |
//! | reads one, names one in a command, or runs a command that prints credentials (`gh auth token`) | its input, no output |
//!
//! Text that cannot be redacted within [`REDACT_BUDGET`] is replaced by [`NOT_REDACTED`].
//!
//! The functions are DuckDB scalar functions on the reader's connection, so `read.sql` keeps
//! only redacted text in memory.

use std::borrow::Cow;
use std::error::Error;

use duckdb::Connection;
use duckdb::core::{DataChunkHandle, Inserter, LogicalTypeHandle, LogicalTypeId};
use duckdb::ffi::duckdb_string_t;
use duckdb::types::DuckString;
use duckdb::vscalar::{ScalarFunctionSignature, VScalar};
use duckdb::vtab::arrow::WritableVector;
use serde_json::Value;

use crate::secrets::files::SensitiveFiles;
use crate::secrets::{self, REDACT_BUDGET, Redactor};

/// What one field (a message, a tool call's input, its output) is held to.
const LIMIT: usize = 64 * 1024;
/// Bytes past each cut a long text is redacted with before it is cut, so a secret across the cut
/// is redacted whole (Atuin's `SECRET_MARGIN`).
const MARGIN: usize = 4 * 1024;
/// About the length of [`clip`]'s note.
const NOTE: usize = 40;
/// What text that could not be redacted in time is kept as.
pub(super) const NOT_REDACTED: &str = "[not captured: could not be redacted in time]";

/// The keys a tool names a file by (Atuin's `PATH_KEYS`).
const PATH_KEYS: &[&str] = &[
    "file_path",
    "filePath",
    "path",
    "notebook_path",
    "filename",
    "file",
    "paths",
    "file_paths",
];
/// The keys a tool names a command by.
const COMMAND_KEYS: &[&str] = &["command", "cmd"];
/// Tools that write to the file they name, in pi and Claude Code.
const WRITE_TOOLS: &[&str] = &["write", "edit", "multiedit", "notebookedit"];

/// What a tool call is kept with, from the most kept to the least.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Verdict {
    Keep,
    WithholdOutput,
    WithholdWritten,
    Drop,
}

impl Verdict {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Keep => "keep",
            Self::WithholdOutput => "withhold_output",
            Self::WithholdWritten => "withhold_written",
            Self::Drop => "drop",
        }
    }
}

/// The rules: Atuin's built-in credential files and patterns.
#[derive(Clone, Debug, Default)]
pub(super) struct Policy {
    files: SensitiveFiles,
    redactor: Redactor,
}

impl Policy {
    /// What a call to `tool` with `input` is kept with. A command that writes to a credential
    /// file (`printf ... > .env`) holds what it writes, so none of it is kept. A call that only
    /// writes files runs nothing, so what it writes (a doc naming `atuin key`) cannot make its
    /// output unsafe.
    pub(super) fn judge(&self, tool: &str, input: &Value) -> Verdict {
        let command = COMMAND_KEYS
            .iter()
            .find_map(|k| input.get(k).and_then(Value::as_str));
        let paths = paths(input);
        let writes = WRITE_TOOLS.contains(&tool.to_ascii_lowercase().as_str());
        let mut verdict = Verdict::Keep;
        if let Some(command) = command {
            if secrets::contains_secret(command) {
                return Verdict::Drop;
            }
            if redirect_targets(command).any(|t| self.files.matches(t, None)) {
                return Verdict::Drop;
            }
            if secrets::output_unsafe(command) || self.files.named_in_command(command, None) {
                verdict = Verdict::WithholdOutput;
            }
        }
        if paths.iter().any(|p| self.files.matches(p, None)) {
            verdict = verdict.max(if writes {
                Verdict::WithholdWritten
            } else {
                Verdict::WithholdOutput
            });
        }
        let writes_only = writes && command.is_none();
        if verdict == Verdict::Keep && !writes_only && runs_output_unsafe(input) {
            verdict = Verdict::WithholdOutput;
        }
        verdict
    }

    /// `text` redacted and clipped to [`LIMIT`], keeping its start and end.
    pub(super) fn text(&self, text: &str) -> String {
        if text.len() <= LIMIT + NOTE {
            return self.redact(text);
        }
        let head = self.redact(&text[..floor(text, LIMIT / 2 + MARGIN)]);
        let head = &head[..floor(&head, LIMIT / 2)];
        let tail = self.redact(&text[ceil(text, text.len() - (LIMIT / 2 + MARGIN))..]);
        let tail = &tail[ceil(&tail, tail.len().saturating_sub(LIMIT / 2))..];
        let omitted = text.len().saturating_sub(head.len() + tail.len());
        format!("{head}\n[… {omitted} bytes not captured …]\n{tail}")
    }

    /// The input a call is kept with, as JSON: every string redacted, the whole held to
    /// [`LIMIT`]; only the file names of a write to a credential file; `None` when the call
    /// keeps its tool's name only.
    pub(super) fn tool_input(&self, tool: &str, input: &str) -> Option<String> {
        let Ok(mut value) = serde_json::from_str::<Value>(input) else {
            return Some(self.text(input));
        };
        match self.judge(tool, &value) {
            Verdict::Drop => return None,
            Verdict::WithholdWritten => {
                let kept: serde_json::Map<String, Value> = PATH_KEYS
                    .iter()
                    .filter_map(|k| Some(((*k).to_string(), value.get(*k)?.clone())))
                    .collect();
                value = Value::Object(kept);
            }
            Verdict::Keep | Verdict::WithholdOutput => {}
        }
        self.redact_strings(&mut value);
        let json = value.to_string();
        Some(if json.len() > LIMIT + NOTE {
            clip(&json)
        } else {
            json
        })
    }

    fn redact(&self, text: &str) -> String {
        match self.redactor.redact_within(text, REDACT_BUDGET) {
            Some(Cow::Borrowed(text)) => text.to_owned(),
            Some(Cow::Owned(text)) => text,
            None => NOT_REDACTED.to_owned(),
        }
    }

    fn redact_strings(&self, value: &mut Value) {
        match value {
            Value::String(s) => *s = self.redact(s),
            Value::Array(items) => items.iter_mut().for_each(|v| self.redact_strings(v)),
            Value::Object(object) => object.values_mut().for_each(|v| self.redact_strings(v)),
            Value::Null | Value::Bool(_) | Value::Number(_) => {}
        }
    }
}

/// The file names in a tool call's input.
fn paths(input: &Value) -> Vec<&str> {
    PATH_KEYS
        .iter()
        .filter_map(|k| input.get(k))
        .flat_map(|v| match v {
            Value::String(s) => vec![s.as_str()],
            Value::Array(items) => items.iter().filter_map(Value::as_str).collect(),
            _ => Vec::new(),
        })
        .collect()
}

/// The files a shell command redirects its output to (`> .env`, `>> ~/.netrc`, `| tee .env`).
fn redirect_targets(command: &str) -> impl Iterator<Item = &str> {
    let redirected = command.split('>').skip(1).filter_map(|rest| {
        rest.trim_start_matches(['>', '|', '&', ' '])
            .split_whitespace()
            .next()
    });
    let teed = command
        .split("tee ")
        .skip(1)
        .filter_map(|rest| rest.split_whitespace().find(|word| !word.starts_with('-')));
    redirected
        .chain(teed)
        .map(|t| t.trim_matches(['"', '\'', ';', '&', '|']))
}

/// Whether any string in `input` runs a command whose output may hold a credential (Atuin's
/// `runs_output_unsafe`), JSON text included.
fn runs_output_unsafe(input: &Value) -> bool {
    match input {
        Value::String(text) => {
            secrets::output_unsafe(text)
                || serde_json::from_str::<Value>(text)
                    .ok()
                    .filter(|v| v.is_object() || v.is_array())
                    .is_some_and(|v| runs_output_unsafe(&v))
        }
        Value::Array(items) => {
            let argv: Option<Vec<&str>> = items.iter().map(Value::as_str).collect();
            argv.is_some_and(|argv| secrets::output_unsafe(&argv.join(" ")))
                || items.iter().any(runs_output_unsafe)
        }
        Value::Object(object) => object.values().any(runs_output_unsafe),
        Value::Null | Value::Bool(_) | Value::Number(_) => false,
    }
}

/// `text` cut to about [`LIMIT`] bytes, its start and end kept around a note (Atuin's `clip`).
fn clip(text: &str) -> String {
    let head = &text[..floor(text, LIMIT / 2)];
    let tail = &text[ceil(text, text.len() - (LIMIT - LIMIT / 2))..];
    let omitted = text.len() - head.len() - tail.len();
    format!("{head}\n[… {omitted} bytes not captured …]\n{tail}")
}

/// The largest char boundary in `s` at or below `i`.
fn floor(s: &str, i: usize) -> usize {
    let mut i = i.min(s.len());
    while !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

/// The smallest char boundary in `s` at or above `i`.
fn ceil(s: &str, i: usize) -> usize {
    let mut i = i.min(s.len());
    while !s.is_char_boundary(i) {
        i += 1;
    }
    i
}

/// Register `sigiro_redact(text)`, `sigiro_tool_input(tool, input)` and
/// `sigiro_tool_verdict(tool, input)` on `conn`.
pub(super) fn register(conn: &Connection) -> duckdb::Result<()> {
    let policy = Policy::default();
    conn.register_scalar_function_with_state::<RedactText>("sigiro_redact", &policy)?;
    conn.register_scalar_function_with_state::<ToolInput>("sigiro_tool_input", &policy)?;
    conn.register_scalar_function_with_state::<ToolVerdict>("sigiro_tool_verdict", &policy)?;
    Ok(())
}

/// Calls `f` on each row's VARCHAR arguments and writes what it returns, NULL for `None`. A panic
/// is caught (it must not unwind across DuckDB's FFI boundary) and makes the row NULL, so a field
/// is left out rather than kept unredacted.
fn each_row(
    input: &mut DataChunkHandle,
    output: &mut dyn WritableVector,
    f: impl Fn(&[String]) -> Option<String>,
) {
    let len = input.len();
    let columns: Vec<_> = (0..input.num_columns())
        .map(|c| input.flat_vector(c))
        .collect();
    let mut out = output.flat_vector();
    for row in 0..len {
        let mut args = Vec::with_capacity(columns.len());
        let mut null = false;
        for column in &columns {
            if column.row_is_null(row as u64) {
                null = true;
                break;
            }
            // SAFETY: every argument is VARCHAR, so each column holds `len` duckdb_string_t.
            let ptrs = unsafe { column.as_slice_with_len::<duckdb_string_t>(len) };
            args.push(DuckString::new(&mut { ptrs[row] }).as_str().into_owned());
        }
        let value = if null {
            None
        } else {
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(&args))).unwrap_or(None)
        };
        match value {
            Some(value) => out.insert(row, value.as_str()),
            None => out.set_null(row),
        }
    }
}

fn varchar() -> LogicalTypeHandle {
    LogicalTypeHandle::from(LogicalTypeId::Varchar)
}

struct RedactText;

impl VScalar for RedactText {
    type State = Policy;

    fn invoke(
        policy: &Policy,
        input: &mut DataChunkHandle,
        output: &mut dyn WritableVector,
    ) -> Result<(), Box<dyn Error>> {
        each_row(input, output, |args| Some(policy.text(&args[0])));
        Ok(())
    }

    fn signatures() -> Vec<ScalarFunctionSignature> {
        vec![ScalarFunctionSignature::exact(vec![varchar()], varchar())]
    }
}

struct ToolInput;

impl VScalar for ToolInput {
    type State = Policy;

    fn invoke(
        policy: &Policy,
        input: &mut DataChunkHandle,
        output: &mut dyn WritableVector,
    ) -> Result<(), Box<dyn Error>> {
        each_row(input, output, |args| policy.tool_input(&args[0], &args[1]));
        Ok(())
    }

    fn signatures() -> Vec<ScalarFunctionSignature> {
        vec![ScalarFunctionSignature::exact(
            vec![varchar(), varchar()],
            varchar(),
        )]
    }
}

struct ToolVerdict;

impl VScalar for ToolVerdict {
    type State = Policy;

    fn invoke(
        policy: &Policy,
        input: &mut DataChunkHandle,
        output: &mut dyn WritableVector,
    ) -> Result<(), Box<dyn Error>> {
        each_row(input, output, |args| {
            let value = serde_json::from_str(&args[1]).unwrap_or(Value::String(args[1].clone()));
            Some(policy.judge(&args[0], &value).as_str().to_owned())
        });
        Ok(())
    }

    fn signatures() -> Vec<ScalarFunctionSignature> {
        vec![ScalarFunctionSignature::exact(
            vec![varchar(), varchar()],
            varchar(),
        )]
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;
    use serde_json::json;

    use super::*;

    #[rstest]
    #[case::secret_command("bash", json!({"command": "atuin login -u me -p hunter2"}), Verdict::Drop)]
    #[case::write_dotenv_in_shell("bash", json!({"command": "printf '%s' 'violetmeadow' > .env"}), Verdict::Drop)]
    #[case::credential_command("bash", json!({"command": "gh auth token"}), Verdict::WithholdOutput)]
    #[case::kube_secret("bash", json!({"command": "kubectl get secret db -o yaml"}), Verdict::WithholdOutput)]
    #[case::cat_dotenv("Bash", json!({"command": "cat .env"}), Verdict::WithholdOutput)]
    #[case::pi_read_dotenv("read", json!({"path": "/w/.env"}), Verdict::WithholdOutput)]
    #[case::claude_read_key("Read", json!({"file_path": "~/.ssh/id_ed25519"}), Verdict::WithholdOutput)]
    #[case::read_kubeconfig("read", json!({"path": "~/.kube/config"}), Verdict::WithholdOutput)]
    #[case::pi_write_dotenv("write", json!({"path": ".env", "content": "A=1"}), Verdict::WithholdWritten)]
    #[case::claude_edit_dotenv("Edit", json!({"file_path": ".env", "old_string": "A=1", "new_string": "A=2"}), Verdict::WithholdWritten)]
    #[case::write_naming_atuin_key("write", json!({"path": "docs.md", "content": "Run `atuin key` to see it."}), Verdict::Keep)]
    #[case::unknown_tool_naming_atuin_key("codemode", json!({"script": "atuin key"}), Verdict::WithholdOutput)]
    #[case::read_example("read", json!({"path": ".env.example"}), Verdict::Keep)]
    #[case::ordinary("bash", json!({"command": "cargo test"}), Verdict::Keep)]
    fn what_a_call_is_kept_with(
        #[case] tool: &str,
        #[case] input: Value,
        #[case] verdict: Verdict,
    ) {
        assert_eq!(Policy::default().judge(tool, &input), verdict);
    }

    #[test]
    fn a_tool_input_is_redacted_and_a_credential_write_keeps_its_path_only() {
        let policy = Policy::default();
        let kept = policy
            .tool_input(
                "bash",
                r#"{"command":"psql postgres://me:violetmeadow@db/app"}"#,
            )
            .unwrap();
        assert!(!kept.contains("violetmeadow"), "{kept}");
        assert!(kept.contains("postgres://me:"), "{kept}");
        assert_eq!(
            policy.tool_input(
                "bash",
                r#"{"command":"export AWS_SECRET_ACCESS_KEY=PRIVATEKEY"}"#
            ),
            None
        );
        assert_eq!(
            policy
                .tool_input("write", r#"{"path":".env","content":"A=hunter2"}"#)
                .unwrap(),
            r#"{"path":".env"}"#
        );
        assert_eq!(
            policy.tool_input("bash", r#"{"command":"atuin login -p hunter2"}"#),
            None
        );
    }

    #[test]
    fn long_text_keeps_its_start_and_end_and_a_secret_across_the_cut_is_redacted() {
        let policy = Policy::default();
        let key = "ghp_0123456789abcdefghijklmnopqrstuvwxyz";
        let mut text = "a".repeat(LIMIT / 2 - 10);
        text.push_str(key);
        text.push_str(&"b".repeat(LIMIT));
        text.push_str("THE END");
        let kept = policy.text(&text);
        assert!(kept.len() <= LIMIT + 2 * NOTE, "{}", kept.len());
        assert!(kept.starts_with("aaa") && kept.ends_with("THE END"));
        assert!(
            !kept.contains("ghp_0123"),
            "the part of the key before the cut"
        );
        assert!(kept.contains("bytes not captured"));
    }

    #[test]
    fn the_functions_redact_inside_duckdb() {
        let conn = crate::pool::open_duckdb().unwrap();
        register(&conn).unwrap();
        let (text, input, verdict): (String, Option<String>, String) = conn
            .query_row(
                "SELECT sigiro_redact('token ghp_0123456789abcdefghijklmnopqrstuvwxyz'),
                        sigiro_tool_input('bash', '{\"command\":\"atuin login -p hunter2\"}'),
                        sigiro_tool_verdict('read', '{\"path\":\".env\"}')",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap();
        assert_eq!(text, "token ****");
        assert_eq!(input, None);
        assert_eq!(verdict, "withhold_output");
    }
}
