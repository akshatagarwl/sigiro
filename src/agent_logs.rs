//! Coding-agent session logs as traces, with nothing to set up.
//!
//! pi and Claude Code write every session to JSONL logs in the home directory.
//! `sigiro serve` reads those logs in place, about once a minute,
//! and stores each run (a prompt or harness wake-up and the agent's work on
//! it) as one trace: an `invoke_agent` root, a `chat` span per model response
//! and an `execute_tool` span per tool call, named after the OpenTelemetry
//! GenAI semantic conventions. The run is stored live: each response and
//! each finished tool call within about a minute, and the root, which spans
//! the whole run, once the run has finished. `SIGIRO_AGENT_LOGS=off` turns it
//! off.
//!
//! Names, timings, token counts, ids and the harness's error lines are
//! stored, and, unless `SIGIRO_AGENT_LOGS_CONTENT=off`, the conversation and
//! the tool calls, as Atuin Threads keeps them: redacted with Atuin's
//! patterns, held to 64 KiB each, and less of a call that involves a
//! credential (see [`content`]). Reasoning and system prompts are never kept.
//! Each span also records the log file and the record id to find the full
//! record by.
//!
//! `agent_logs/read.sql` reads the logs with the quackie_stack extension
//! (compiled into sigiro's DuckDB), which knows each agent's log format, and
//! keeps only what is above. quackie_stack holds a whole file in memory at
//! about 50 times its size, so a log larger than [`PIECE_BYTES`] is read in
//! pieces of whole lines and stitched back together (see [`read_in_pieces`]).
//! A log that still does not fit the reader's memory is skipped with a
//! warning.
//! `agent_logs/derive.sql` shapes finished runs into OTLP/JSON exports. Both run in a DuckDB instance of their own that can read only the
//! agents' log directories. The exports then take the same ingest path as an
//! OTLP/HTTP request, so a resent export is stored once.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::Write as _;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use axum::body::Bytes;
use camino::{Utf8Path, Utf8PathBuf};
use duckdb::Connection;

use crate::inserter::MsgRouter;

mod content;
pub mod search;

const READ_SQL: &str = include_str!("agent_logs/read.sql");
const DERIVE_SQL: &str = include_str!("agent_logs/derive.sql");

/// How often the logs are checked.
const INTERVAL: Duration = Duration::from_secs(60);
/// A session's last run counts as finished after this long without a record.
const IDLE_MINUTES: u64 = 10;
/// About this many spans go into one export.
const SPANS_PER_REQUEST: u64 = 2000;
/// About this many bytes of logs are read per query. quackie_stack needs
/// about 50 times the bytes it reads: 8 MiB peaks near 450 MB of the
/// reader's 1 GB, and 16 MiB does not fit.
const CHUNK_BYTES: u64 = 8 << 20;
/// A log larger than this is read in pieces of about this size.
const PIECE_BYTES: u64 = CHUNK_BYTES;
/// The project the runs are stored in: open mode's only project.
const PROJECT: &str = "default";

/// Where an agent keeps its session logs, relative to the home directory.
const AGENTS: &[(&str, &str)] = &[
    ("pi", ".pi/agent/sessions"),
    ("claude_code", ".claude/projects"),
];

/// One agent's log directory.
#[derive(Clone, Debug)]
pub struct LogDir {
    /// The agent, which also names its part of `read.sql`.
    pub runtime: &'static str,
    pub path: Utf8PathBuf,
}

/// Whether `SIGIRO_AGENT_LOGS` leaves the reader on.
pub fn enabled() -> Result<bool> {
    let value = crate::config::AGENT_LOGS
        .value()
        .map_err(anyhow::Error::from)?;
    match value.trim().to_ascii_lowercase().as_str() {
        "on" | "1" | "true" => Ok(true),
        "off" | "0" | "false" => Ok(false),
        other => anyhow::bail!("SIGIRO_AGENT_LOGS must be on or off, not {other:?}"),
    }
}

/// Whether `SIGIRO_AGENT_LOGS_CONTENT` keeps the conversation and tool calls.
pub fn content_enabled() -> Result<bool> {
    let value = crate::config::AGENT_LOGS_CONTENT
        .value()
        .map_err(anyhow::Error::from)?;
    match value.trim().to_ascii_lowercase().as_str() {
        "on" | "1" | "true" => Ok(true),
        "off" | "0" | "false" => Ok(false),
        other => anyhow::bail!("SIGIRO_AGENT_LOGS_CONTENT must be on or off, not {other:?}"),
    }
}

/// The agents' log directories that exist on this machine.
pub fn log_dirs() -> Vec<LogDir> {
    let Some(home) = dirs::home_dir().and_then(|h| Utf8PathBuf::from_path_buf(h).ok()) else {
        return Vec::new();
    };
    AGENTS
        .iter()
        .map(|(runtime, rel)| LogDir {
            runtime,
            path: home.join(rel),
        })
        .filter(|dir| dir.path.is_dir())
        .collect()
}

/// Read the logs every [`INTERVAL`] for as long as the server runs, into the
/// default project. A machine with no agent logs (a hosted server) reads
/// nothing.
pub async fn run(router: Arc<MsgRouter>, data_dir: Utf8PathBuf, init_complete: Arc<AtomicBool>) {
    let dirs = log_dirs();
    if dirs.is_empty() {
        tracing::info!("agent logs: no pi or Claude Code session logs found");
        return;
    }
    while !init_complete.load(Ordering::Acquire) {
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    let paths: Vec<&str> = dirs.iter().map(|d| d.path.as_str()).collect();
    let content = match content_enabled() {
        Ok(content) => content,
        Err(error) => {
            tracing::error!("agent logs: {error:#}");
            return;
        }
    };
    tracing::info!(
        dirs = ?paths,
        content,
        "agent logs: reading coding-agent sessions (SIGIRO_AGENT_LOGS=off turns this off; \
         SIGIRO_AGENT_LOGS_CONTENT=off keeps no conversation or tool call text)"
    );
    let mut reader = match Reader::open(&data_dir.join("agent-logs"), content) {
        Ok(reader) => reader,
        Err(error) => {
            tracing::error!("agent logs: {error:#}");
            return;
        }
    };
    loop {
        if let Err(error) = reader.sync(&router, &dirs).await {
            tracing::warn!(
                "agent logs: sync failed, retrying in {}s: {error:#}",
                INTERVAL.as_secs()
            );
        }
        tokio::time::sleep(INTERVAL).await;
    }
}

/// What has been sent: finished runs in `sent-runs.tsv` (session id, tab,
/// run number), and the spans already sent of runs still going in
/// `sent-spans.tsv` (session id, run number, span id).
struct Reader {
    state_file: Utf8PathBuf,
    spans_file: Utf8PathBuf,
    /// Spans sent of runs not yet in `sent`.
    sent_spans: HashSet<(String, i64, String)>,
    /// Where the reader's DuckDB spills what does not fit its memory limit.
    spill_dir: Utf8PathBuf,
    /// Where a large log's pieces are written, one at a time, to be read.
    pieces_dir: Utf8PathBuf,
    sent: HashSet<(String, i64)>,
    last_sync: Option<SystemTime>,
    /// Logs that could not be read, and their size then. A log only grows,
    /// so it is not read again unless it shrinks (was rewritten).
    unreadable: HashMap<Utf8PathBuf, u64>,
    /// Whether the conversation and tool calls are kept.
    content: bool,
}

/// What earlier syncs sent: finished runs, and spans of runs still going.
#[derive(Debug, Default)]
struct Sent {
    runs: Vec<(String, i64)>,
    spans: Vec<(String, i64, String)>,
}

/// One sync's output: exports in order, the finished runs each one
/// completes, the spans it sends of unfinished runs, and the logs that could
/// not be read.
struct Derived {
    requests: Vec<(i64, String)>,
    runs: BTreeMap<i64, Vec<(String, i64)>>,
    spans: BTreeMap<i64, Vec<(String, i64, String)>>,
    unreadable: Vec<LogFile>,
}

impl Reader {
    fn open(state_dir: &Utf8Path, content: bool) -> Result<Self> {
        std::fs::create_dir_all(state_dir)
            .with_context(|| format!("failed to create {state_dir}"))?;
        let state_file = state_dir.join("sent-runs.tsv");
        let sent: HashSet<(String, i64)> = read_tsv(&state_file)?
            .iter()
            .filter_map(|fields| match fields.as_slice() {
                [session, run] => Some((session.to_string(), run.parse().ok()?)),
                _ => None,
            })
            .collect();
        let spans_file = state_dir.join("sent-spans.tsv");
        let sent_spans = read_tsv(&spans_file)?
            .iter()
            .filter_map(|fields| match fields.as_slice() {
                [session, run, span] => {
                    Some((session.to_string(), run.parse().ok()?, span.to_string()))
                }
                _ => None,
            })
            .filter(|(session, run, _)| !sent.contains(&(session.clone(), *run)))
            .collect();
        let reader = Self {
            state_file,
            spans_file,
            sent_spans,
            spill_dir: state_dir.join("tmp"),
            pieces_dir: state_dir.join("pieces"),
            sent,
            last_sync: None,
            unreadable: HashMap::new(),
            content,
        };
        reader.rewrite_sent_spans()?;
        Ok(reader)
    }

    /// Read the logs changed since the last sync, looking back over the idle
    /// window too: a session whose last run has since gone idle must be read
    /// again to send that run.
    async fn sync(&mut self, router: &MsgRouter, dirs: &[LogDir]) -> Result<()> {
        let started = SystemTime::now();
        let since = self
            .last_sync
            .map(|t| t - Duration::from_secs(IDLE_MINUTES * 60) - INTERVAL);
        let mut files = changed_logs(dirs, since);
        files.retain(|f| {
            self.unreadable
                .get(&f.path)
                .is_none_or(|&bytes| f.bytes < bytes)
        });
        if files.is_empty() {
            self.last_sync = Some(started);
            return Ok(());
        }
        let oldest = oldest_kept(started)?;
        let sent = Sent {
            runs: self.sent.iter().cloned().collect(),
            spans: self.sent_spans.iter().cloned().collect(),
        };
        let dirs = dirs.to_vec();
        let spill_dir = self.spill_dir.clone();
        let pieces_dir = self.pieces_dir.clone();
        let file_count = files.len();
        let content = self.content;
        let derived = tokio::task::spawn_blocking(move || {
            let reader = ReaderSetup {
                dirs: &dirs,
                spill_dir: &spill_dir,
                pieces_dir: &pieces_dir,
                piece_bytes: PIECE_BYTES,
                content,
            };
            derive(&reader, &files, &sent, IDLE_MINUTES, oldest)
        })
        .await
        .context("agent log reader panicked")??;
        for file in derived.unreadable {
            self.unreadable.insert(file.path, file.bytes);
        }

        let (mut runs, mut spans) = (0, 0);
        for (req, body) in derived.requests {
            spans += crate::ingest::ingest_trace_json(router, PROJECT, Bytes::from(body)).await?;
            let req_spans = derived
                .spans
                .get(&req)
                .map(Vec::as_slice)
                .unwrap_or_default();
            self.record_spans(req_spans)?;
            let req_runs = derived
                .runs
                .get(&req)
                .map(Vec::as_slice)
                .unwrap_or_default();
            self.record(req_runs)?;
            runs += req_runs.len();
        }
        if spans > 0 {
            tracing::info!(
                finished_runs = runs,
                spans,
                logs = file_count,
                "agent logs: stored spans"
            );
        }
        self.last_sync = Some(started);
        Ok(())
    }

    /// Remember runs once sigiro has committed them.
    fn record(&mut self, runs: &[(String, i64)]) -> Result<()> {
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.state_file)
            .with_context(|| format!("failed to open {}", self.state_file))?;
        let mut text = String::new();
        for (session, run) in runs {
            text.push_str(&format!("{session}\t{run}\n"));
        }
        file.write_all(text.as_bytes())
            .with_context(|| format!("failed to write {}", self.state_file))?;
        self.sent.extend(runs.iter().cloned());
        let before = self.sent_spans.len();
        self.sent_spans
            .retain(|(session, run, _)| !self.sent.contains(&(session.clone(), *run)));
        if self.sent_spans.len() < before {
            self.rewrite_sent_spans()?;
        }
        Ok(())
    }

    /// Remember spans of unfinished runs once sigiro has committed them.
    fn record_spans(&mut self, spans: &[(String, i64, String)]) -> Result<()> {
        if spans.is_empty() {
            return Ok(());
        }
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.spans_file)
            .with_context(|| format!("failed to open {}", self.spans_file))?;
        let mut text = String::new();
        for (session, run, span) in spans {
            text.push_str(&format!("{session}\t{run}\t{span}\n"));
        }
        file.write_all(text.as_bytes())
            .with_context(|| format!("failed to write {}", self.spans_file))?;
        self.sent_spans.extend(spans.iter().cloned());
        Ok(())
    }

    /// Write `sent-spans.tsv` again with only the spans of runs still going,
    /// so it holds no more than those.
    fn rewrite_sent_spans(&self) -> Result<()> {
        let mut text = String::new();
        for (session, run, span) in &self.sent_spans {
            text.push_str(&format!("{session}\t{run}\t{span}\n"));
        }
        let tmp = self.spans_file.with_extension("tsv.tmp");
        std::fs::write(&tmp, text).with_context(|| format!("failed to write {tmp}"))?;
        std::fs::rename(&tmp, &self.spans_file)
            .with_context(|| format!("failed to replace {}", self.spans_file))
    }
}

/// The tab-separated fields of each line of `path`; none when it does not exist.
fn read_tsv(path: &Utf8Path) -> Result<Vec<Vec<String>>> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(text
            .lines()
            .map(|line| line.split('\t').map(str::to_owned).collect())
            .collect()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(error) => Err(error).with_context(|| format!("failed to read {path}")),
    }
}

/// Runs that ended before this are skipped: retention would delete them.
fn oldest_kept(now: SystemTime) -> Result<i64> {
    let days = crate::config::RETENTION_DAYS
        .value()
        .map_err(anyhow::Error::from)?;
    if days == 0 {
        return Ok(0);
    }
    let cutoff = now - Duration::from_secs(u64::from(days) * 86_400);
    Ok(cutoff
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64)
}

/// A session log and the agent that wrote it.
#[derive(Clone, Debug)]
struct LogFile {
    runtime: &'static str,
    path: Utf8PathBuf,
    bytes: u64,
}

/// Session logs modified since `since` (all of them when `None`).
fn changed_logs(dirs: &[LogDir], since: Option<SystemTime>) -> Vec<LogFile> {
    let mut files = Vec::new();
    for dir in dirs {
        for entry in walkdir::WalkDir::new(&dir.path)
            .max_depth(4)
            .follow_links(false)
        {
            let Ok(entry) = entry else { continue };
            if !entry.file_type().is_file()
                || entry.path().extension().is_none_or(|ext| ext != "jsonl")
            {
                continue;
            }
            let Ok(meta) = entry.metadata() else { continue };
            let fresh = match (since, meta.modified().ok()) {
                (None, _) | (_, None) => true,
                (Some(since), Some(modified)) => modified >= since,
            };
            if let (true, Some(path)) = (fresh, Utf8Path::from_path(entry.path())) {
                files.push(LogFile {
                    runtime: dir.runtime,
                    path: path.to_owned(),
                    bytes: meta.len(),
                });
            }
        }
    }
    files.sort_by(|a, b| a.path.cmp(&b.path));
    files
}

/// Group one agent's files of at most `piece_bytes` into chunks of about
/// [`CHUNK_BYTES`].
fn chunks<'a>(files: &'a [LogFile], runtime: &str, piece_bytes: u64) -> Vec<Vec<&'a LogFile>> {
    let mut chunks: Vec<Vec<&LogFile>> = Vec::new();
    let mut size = 0;
    for file in files
        .iter()
        .filter(|f| f.runtime == runtime && f.bytes <= piece_bytes)
    {
        if chunks.is_empty() || size + file.bytes > CHUNK_BYTES {
            chunks.push(Vec::new());
            size = 0;
        }
        size += file.bytes;
        chunks
            .last_mut()
            .expect("a chunk was just pushed")
            .push(file);
    }
    chunks
}

fn sql_string(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

/// `read.sql`: the table definitions, then one part per agent.
fn read_sql() -> Result<(&'static str, BTreeMap<&'static str, &'static str>)> {
    let mut parts = READ_SQL.split("\n-- @@ ");
    let schema = parts.next().context("read.sql is empty")?;
    let mut by_runtime = BTreeMap::new();
    for part in parts {
        let (runtime, sql) = part.split_once('\n').context("read.sql part has no name")?;
        by_runtime.insert(runtime.trim(), sql);
    }
    Ok((schema, by_runtime))
}

/// Read `files` and shape their unsent spans into exports: those of
/// unfinished runs that can no longer change, and the rest of each run once
/// it has been idle `idle_minutes` or a later run began. When a chunk of logs
/// fails, its logs are read one by one, so a log that cannot be read within
/// the reader's memory is skipped and cannot hold back the rest.
fn derive(
    reader: &ReaderSetup<'_>,
    files: &[LogFile],
    sent: &Sent,
    idle_minutes: u64,
    oldest_unix_secs: i64,
) -> Result<Derived> {
    let conn = open_reader(reader)?;
    conn.execute_batch(&format!(
        "SET VARIABLE idle_minutes = {idle_minutes};
         SET VARIABLE spans_per_request = {SPANS_PER_REQUEST};
         SET VARIABLE oldest = to_timestamp({oldest_unix_secs});
         CREATE TABLE done (session_id VARCHAR, run BIGINT);
         CREATE TABLE sent_spans (session_id VARCHAR, run BIGINT, span_id VARCHAR);"
    ))?;
    {
        let mut appender = conn.appender("done")?;
        for (session, run) in &sent.runs {
            appender.append_row(duckdb::params![session, run])?;
        }
    }
    {
        let mut appender = conn.appender("sent_spans")?;
        for (session, run, span) in &sent.spans {
            appender.append_row(duckdb::params![session, run, span])?;
        }
    }
    let (schema, by_runtime) = read_sql()?;
    conn.execute_batch(schema)?;
    let mut unreadable = Vec::new();
    let mut skip = |file: &LogFile, error: anyhow::Error| {
        tracing::warn!(
            path = %file.path,
            bytes = file.bytes,
            "agent logs: skipping a session log that cannot be read until it shrinks: {error:#}"
        );
        unreadable.push(file.clone());
    };
    for (runtime, sql) in &by_runtime {
        for chunk in chunks(files, runtime, reader.piece_bytes) {
            if read_chunk(&conn, sql, &chunk).is_ok() {
                continue;
            }
            for file in chunk {
                if let Err(error) = read_chunk(&conn, sql, &[file]) {
                    skip(file, error);
                }
            }
        }
        for file in files
            .iter()
            .filter(|f| f.runtime == *runtime && f.bytes > reader.piece_bytes)
        {
            if let Err(error) = read_in_pieces(&conn, sql, file, reader) {
                skip(file, error);
            }
        }
    }
    conn.execute_batch(DERIVE_SQL)
        .context("failed to shape the session logs into traces")?;

    let requests = conn
        .prepare("SELECT req, body FROM requests ORDER BY req")?
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<Result<Vec<(i64, String)>, _>>()?;
    let mut runs: BTreeMap<i64, Vec<(String, i64)>> = BTreeMap::new();
    let rows = conn
        .prepare("SELECT req, session_id, run FROM request_runs")?
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
        .collect::<Result<Vec<(i64, String, i64)>, _>>()?;
    for (req, session, run) in rows {
        runs.entry(req).or_default().push((session, run));
    }
    let mut spans: BTreeMap<i64, Vec<(String, i64, String)>> = BTreeMap::new();
    let rows = conn
        .prepare("SELECT req, session_id, run, span_id FROM request_spans")?
        .query_map([], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })?
        .collect::<Result<Vec<(i64, String, i64, String)>, _>>()?;
    for (req, session, run, span) in rows {
        spans.entry(req).or_default().push((session, run, span));
    }
    Ok(Derived {
        requests,
        runs,
        spans,
        unreadable,
    })
}

/// Read one chunk of logs with one agent's part of `read.sql`, all or nothing.
fn read_chunk(conn: &Connection, sql: &str, files: &[&LogFile]) -> Result<()> {
    let list = format!(
        "[{}]",
        files
            .iter()
            .map(|f| sql_string(f.path.as_str()))
            .collect::<Vec<_>>()
            .join(", ")
    );
    conn.execute_batch("BEGIN")?;
    match conn.execute_batch(&sql.replace("{files}", &list)) {
        Ok(()) => Ok(conn.execute_batch("COMMIT")?),
        Err(error) => {
            conn.execute_batch("ROLLBACK")?;
            Err(error.into())
        }
    }
}

/// Read a log larger than `piece_bytes` in pieces of whole lines, as if it
/// had been read whole, all or nothing.
///
/// Each piece is written to the pieces directory and read like a small log,
/// then its events are given back what a whole read would have given them:
///
/// - its file name;
/// - its line numbers (`source_seq`), which derive.sql orders a session by;
/// - its turn. quackie_stack counts turns from each file's start and leaves
///   the events before a file's first prompt without one, so a piece's turns
///   go on from the last turn read before it.
///
/// A pi piece after the first starts with the session header, which pi's
/// format needs first and which yields no event. A Claude Code piece starts
/// at a `user` record, so no model response, which Claude Code writes over
/// several lines, is split; only the first piece's session row is kept.
fn read_in_pieces(
    conn: &Connection,
    sql: &str,
    file: &LogFile,
    reader: &ReaderSetup<'_>,
) -> Result<()> {
    use std::io::BufRead as _;

    std::fs::create_dir_all(reader.pieces_dir)
        .with_context(|| format!("failed to create {}", reader.pieces_dir))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(reader.pieces_dir, std::fs::Permissions::from_mode(0o700))
            .with_context(|| format!("failed to restrict {}", reader.pieces_dir))?;
    }
    let piece = piece_path(reader.pieces_dir, &file.path);
    if let Some(parent) = piece.parent() {
        std::fs::create_dir_all(parent).with_context(|| format!("failed to create {parent}"))?;
    }
    let log =
        std::fs::File::open(&file.path).with_context(|| format!("failed to open {}", file.path))?;
    let mut lines = std::io::BufReader::new(log);
    let pi = file.runtime == "pi";
    let mut header: Option<Vec<u8>> = None;
    let mut buf: Vec<u8> = Vec::new();
    let mut first_line: i64 = 1;
    let mut line_no: i64 = 0;
    let mut pieces: u64 = 0;
    let mut line = Vec::new();
    conn.execute_batch("BEGIN")?;
    let result = (|| -> Result<()> {
        loop {
            line.clear();
            let read = lines.read_until(b'\n', &mut line)?;
            let starts_piece = read > 0
                && buf.len() as u64 >= reader.piece_bytes
                && (pi || is_claude_user_record(&line));
            if read == 0 || starts_piece {
                if !buf.is_empty() {
                    pieces += 1;
                    let start = if pi && pieces > 1 { 2 } else { 1 };
                    let at = Piece {
                        path: &piece,
                        number: pieces,
                        offset: first_line - start,
                    };
                    read_piece(conn, sql, file, &buf, &at)?;
                }
                if read == 0 {
                    return Ok(());
                }
                buf.clear();
                if let (true, Some(header)) = (pi, &header) {
                    buf.extend_from_slice(header);
                }
                first_line = line_no + 1;
            }
            line_no += 1;
            if pi
                && line.len() as u64 > reader.piece_bytes
                && let Some(slim) = without_details(&line)
            {
                line = slim;
            }
            if pi && header.is_none() && !line.trim_ascii().is_empty() {
                let mut h = line.trim_ascii_end().to_vec();
                h.push(b'\n');
                header = Some(h);
            }
            buf.extend_from_slice(&line);
        }
    })();
    if let Err(error) = std::fs::remove_dir_all(reader.pieces_dir) {
        tracing::debug!(dir = %reader.pieces_dir, "agent logs: failed to remove the pieces: {error}");
    }
    match result {
        Ok(()) => Ok(conn.execute_batch("COMMIT")?),
        Err(error) => {
            conn.execute_batch("ROLLBACK")?;
            Err(error)
        }
    }
}

/// Where a piece of `log` is written: under `pieces_dir`, with the log's
/// file name and its two parent directories, which quackie_stack takes the
/// session id from (a Claude Code session and its subagents).
fn piece_path(pieces_dir: &Utf8Path, log: &Utf8Path) -> Utf8PathBuf {
    let tail: Vec<&str> = log.components().rev().take(3).map(|c| c.as_str()).collect();
    tail.iter()
        .rev()
        .filter(|c| **c != "/")
        .fold(pieces_dir.to_owned(), |path, c| path.join(c))
}

/// Where one piece of a large log is written and where it sits in the log.
struct Piece<'a> {
    /// The file it is written to.
    path: &'a Utf8Path,
    /// Its number, from 1.
    number: u64,
    /// What its line numbers are shifted by to be the log's.
    offset: i64,
}

/// Read one piece of `file` and give its events the file's name, line
/// numbers shifted by the piece's offset, and turns that go on from the
/// pieces before.
fn read_piece(
    conn: &Connection,
    sql: &str,
    file: &LogFile,
    text: &[u8],
    at: &Piece<'_>,
) -> Result<()> {
    let (piece, number, offset) = (at.path, at.number, at.offset);
    std::fs::write(piece, text).with_context(|| format!("failed to write {piece}"))?;
    conn.execute_batch(&sql.replace("{files}", &format!("[{}]", sql_string(piece.as_str()))))?;
    let (piece, path) = (sql_string(piece.as_str()), sql_string(file.path.as_str()));
    let turn = if number == 1 {
        "turn".to_owned()
    } else {
        format!(
            "nullif((SELECT coalesce(max(turn), 0) FROM ev WHERE filename = {path}) + coalesce(turn, 0), 0)"
        )
    };
    conn.execute_batch(&format!(
        "UPDATE ev SET filename = {path}, source_seq = source_seq + {offset}, turn = {turn}
           WHERE filename = {piece};
         DELETE FROM sess WHERE filename = {piece} AND {later};
         UPDATE sess SET filename = {path} WHERE filename = {piece};",
        later = number > 1,
    ))?;
    Ok(())
}

/// A pi record without `message.details`, or None when it has none.
///
/// pi keeps there what its interface shows of a tool call, which the model
/// never sees and `read.sql` never reads: one codemode result carried 27 MB
/// of it, a line no piece could hold.
fn without_details(line: &[u8]) -> Option<Vec<u8>> {
    let mut record: serde_json::Value = serde_json::from_slice(line).ok()?;
    record
        .get_mut("message")?
        .as_object_mut()?
        .remove("details")?;
    let mut slim = serde_json::to_vec(&record).ok()?;
    slim.push(b'\n');
    Some(slim)
}

/// Whether `line` is a Claude Code record of type `user`, where a piece can
/// start without splitting a model response.
fn is_claude_user_record(line: &[u8]) -> bool {
    #[derive(serde::Deserialize)]
    struct Record<'a> {
        #[serde(rename = "type", borrow)]
        kind: Option<std::borrow::Cow<'a, str>>,
    }
    serde_json::from_slice::<Record<'_>>(line).is_ok_and(|r| r.kind.as_deref() == Some("user"))
}

/// How the reader's DuckDB is set up.
struct ReaderSetup<'a> {
    /// The only directories it can read, with `pieces_dir`.
    dirs: &'a [LogDir],
    /// Where it spills, which keeps a large log within its memory limit:
    /// without it, a 40 MB log needs more than 1 GB.
    spill_dir: &'a Utf8Path,
    /// Where a large log's pieces are written to be read.
    pieces_dir: &'a Utf8Path,
    /// A log larger than this is read in pieces of about this size.
    piece_bytes: u64,
    /// Whether it keeps the conversation and tool calls (`read.sql`'s `content`).
    content: bool,
}

/// A DuckDB of its own that can read the agents' log directories and nothing
/// else, with the redaction functions `read.sql` keeps text through.
fn open_reader(reader: &ReaderSetup<'_>) -> Result<Connection> {
    let conn = crate::pool::open_duckdb()?;
    let allowed = reader
        .dirs
        .iter()
        .map(|d| d.path.as_str())
        .chain([reader.pieces_dir.as_str()])
        .map(sql_string)
        .collect::<Vec<_>>()
        .join(", ");
    conn.execute_batch(&format!(
        "LOAD json; LOAD icu; LOAD quackie_stack;
         SET threads = 2; SET memory_limit = '1GB'; SET preserve_insertion_order = false;
         SET temp_directory = {spill}; SET max_temp_directory_size = '4GB';
         SET allowed_directories = [{allowed}]; SET enable_external_access = false;
         SET VARIABLE content = {content};",
        spill = sql_string(reader.spill_dir.as_str()),
        content = reader.content,
    ))
    .context("failed to set up the agent log reader")?;
    content::register(&conn).context("failed to register the agent log redaction functions")?;
    Ok(conn)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(runtime: &'static str) -> (Vec<LogDir>, Vec<LogFile>) {
        let path = Utf8PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/agent-logs")
            .join(runtime);
        let dirs = vec![LogDir { runtime, path }];
        let files = changed_logs(&dirs, None);
        assert_eq!(files.len(), 1, "the fixture session log");
        (dirs, files)
    }

    fn setup<'a>(dirs: &'a [LogDir], spill_dir: &'a Utf8Path, content: bool) -> ReaderSetup<'a> {
        ReaderSetup {
            dirs,
            spill_dir,
            pieces_dir: spill_dir,
            piece_bytes: PIECE_BYTES,
            content,
        }
    }

    fn spill_dir() -> (tempfile::TempDir, Utf8PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = Utf8PathBuf::from_path_buf(dir.path().to_path_buf()).unwrap();
        (dir, path)
    }

    fn spans(derived: &Derived) -> Vec<serde_json::Value> {
        let body = body(derived);
        assert!(
            !body.contains("SECRET"),
            "message text reached the export: {body}"
        );
        export_spans(body)
    }

    fn body(derived: &Derived) -> &str {
        assert_eq!(derived.requests.len(), 1);
        &derived.requests[0].1
    }

    fn export_spans(body: &str) -> Vec<serde_json::Value> {
        let export: serde_json::Value = serde_json::from_str(body).unwrap();
        export["resourceSpans"][0]["scopeSpans"][0]["spans"]
            .as_array()
            .unwrap()
            .clone()
    }

    fn names(spans: &[serde_json::Value]) -> Vec<String> {
        let mut names: Vec<String> = spans
            .iter()
            .map(|s| s["name"].as_str().unwrap().to_string())
            .collect();
        names.sort_unstable();
        names
    }

    fn duration_ns(span: &serde_json::Value) -> i64 {
        let ns = |k: &str| span[k].as_str().unwrap().parse::<i64>().unwrap();
        ns("endTimeUnixNano") - ns("startTimeUnixNano")
    }

    fn attr(span: &serde_json::Value, key: &str) -> Option<String> {
        span["attributes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["key"] == key)
            .map(|a| a["value"]["stringValue"].as_str().unwrap().to_string())
    }

    #[test]
    fn the_conversation_and_tool_calls_are_kept_and_reasoning_is_not() {
        for runtime in ["pi", "claude_code"] {
            let (dirs, files) = fixture(runtime);
            let (_spill, spill) = spill_dir();
            let derived = derive(
                &setup(&dirs, &spill, true),
                &files,
                &Sent::default(),
                IDLE_MINUTES,
                0,
            )
            .unwrap();
            let body = body(&derived);
            assert!(
                !body.contains("SECRET-THOUGHT"),
                "reasoning was kept: {body}"
            );
            let spans = export_spans(body);
            let by_name = |prefix: &str| -> Vec<&serde_json::Value> {
                spans
                    .iter()
                    .filter(|s| s["name"].as_str().unwrap().starts_with(prefix))
                    .collect()
            };
            let prompts: Vec<String> = by_name(runtime)
                .iter()
                .filter_map(|s| attr(s, "gen_ai.input.messages"))
                .collect();
            assert!(
                prompts
                    .iter()
                    .any(|p| p.contains("SECRET-PROMPT") && p.contains(r#""role":"user""#)),
                "{runtime}: {prompts:?}"
            );
            let replies: Vec<String> = by_name("chat ")
                .iter()
                .filter_map(|s| attr(s, "gen_ai.output.messages"))
                .collect();
            assert!(
                replies.iter().any(|r| r.contains("SECRET-ANSWER")),
                "{runtime}: {replies:?}"
            );
            let tool = by_name("execute_tool ")[0];
            assert!(
                attr(tool, "gen_ai.tool.call.arguments")
                    .unwrap()
                    .contains("SECRET-ARG"),
                "{runtime}"
            );
            assert_eq!(
                attr(tool, "gen_ai.tool.call.result").as_deref(),
                Some("SECRET-OUTPUT"),
                "{runtime}"
            );
        }
    }

    #[test]
    fn a_pi_session_becomes_one_trace_per_run_without_its_text() {
        let (dirs, files) = fixture("pi");
        let (_spill, spill) = spill_dir();
        let derived = derive(
            &setup(&dirs, &spill, false),
            &files,
            &Sent::default(),
            IDLE_MINUTES,
            0,
        )
        .unwrap();
        let spans = spans(&derived);
        assert_eq!(
            names(&spans),
            [
                "chat claude-demo",
                "chat claude-demo",
                "chat claude-demo",
                "execute_tool bash",
                "pi \u{b7} demo \u{b7} prompt",
                "pi \u{b7} demo \u{b7} prompt",
            ]
        );
        let tool = spans
            .iter()
            .find(|s| s["name"] == "execute_tool bash")
            .unwrap();
        assert_eq!(duration_ns(tool), 2_000_000_000);

        let failed = spans
            .iter()
            .find(|s| s["status"]["code"] == 2 && s["name"] == "chat claude-demo")
            .unwrap();
        assert_eq!(failed["status"]["message"], "terminated: read ECONNRESET");
        assert_eq!(
            duration_ns(failed),
            180_000_000_000,
            "the second prompt's model call hung for three minutes"
        );

        let runs: Vec<(String, i64)> = derived.runs.values().flatten().cloned().collect();
        assert_eq!(runs.len(), 2);
        let again = derive(
            &setup(&dirs, &spill, false),
            &files,
            &Sent {
                runs,
                spans: Vec::new(),
            },
            IDLE_MINUTES,
            0,
        )
        .unwrap();
        assert!(again.requests.is_empty(), "sent runs are not sent again");
    }

    /// A session still going: its last run's responses and tool calls are
    /// sent while it runs, each once, and its root when it has finished.
    #[test]
    fn a_running_run_is_sent_live_and_its_root_when_it_finishes() {
        let (dirs, files) = fixture("pi");
        let (_spill, spill) = spill_dir();
        let reader = setup(&dirs, &spill, false);
        let never_idle = 100 * 365 * 24 * 60;
        let live = derive(&reader, &files, &Sent::default(), never_idle, 0).unwrap();
        let live_spans = spans(&live);
        let roots = |spans: &[serde_json::Value]| {
            spans
                .iter()
                .filter(|s| s["name"].as_str().unwrap().starts_with("pi "))
                .count()
        };
        assert_eq!(roots(&live_spans), 1, "only the first run has finished");
        let finished: Vec<(String, i64)> = live.runs.values().flatten().cloned().collect();
        let sent: Vec<(String, i64, String)> = live.spans.values().flatten().cloned().collect();
        assert_eq!(finished.len(), 1);
        assert!(!sent.is_empty(), "the running run's spans went out");
        assert!(sent.iter().all(|(_, run, _)| *run != finished[0].1));
        let chat = live_spans
            .iter()
            .find(|s| s["status"]["code"] == 2 && s["name"] == "chat claude-demo")
            .expect("the running run's failed model call");
        assert!(attr(chat, "gen_ai.conversation.id").is_some_and(|id| id == sent[0].0));
        assert_eq!(
            attr(chat, "process.working_directory").as_deref(),
            Some("/tmp/demo")
        );

        let both = Sent {
            runs: finished.clone(),
            spans: sent.clone(),
        };
        let again = derive(&reader, &files, &both, never_idle, 0).unwrap();
        assert!(again.requests.is_empty(), "sent spans are not sent again");

        let done = derive(&reader, &files, &both, IDLE_MINUTES, 0).unwrap();
        let done_spans = spans(&done);
        assert_eq!(
            names(&done_spans),
            ["pi \u{b7} demo \u{b7} prompt"],
            "only the root was left"
        );
        assert!(done.spans.is_empty());
        let runs: Vec<(String, i64)> = done.runs.values().flatten().cloned().collect();
        assert_eq!(runs, [(sent[0].0.clone(), sent[0].1)]);
    }

    #[test]
    fn a_claude_code_response_split_over_lines_counts_its_tokens_once() {
        let (dirs, files) = fixture("claude_code");
        let (_spill, spill) = spill_dir();
        let derived = derive(
            &setup(&dirs, &spill, false),
            &files,
            &Sent::default(),
            IDLE_MINUTES,
            0,
        )
        .unwrap();
        let spans = spans(&derived);
        assert_eq!(
            names(&spans),
            [
                "chat claude-demo",
                "chat claude-demo",
                "claude_code \u{b7} demo \u{b7} prompt",
                "execute_tool Bash",
            ]
        );
        let first = spans
            .iter()
            .filter(|s| s["name"] == "chat claude-demo")
            .min_by_key(|s| {
                s["startTimeUnixNano"]
                    .as_str()
                    .unwrap()
                    .parse::<i64>()
                    .unwrap()
            })
            .unwrap();
        let output = first["attributes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["key"] == "gen_ai.usage.output_tokens")
            .unwrap();
        assert_eq!(output["value"]["intValue"], "20");
        let tool = spans
            .iter()
            .find(|s| s["name"] == "execute_tool Bash")
            .unwrap();
        assert_eq!(duration_ns(tool), 2_000_000_000);
        assert_eq!(tool["status"]["code"], 2, "the tool result was an error");
    }

    /// Every span, as sorted JSON text.
    fn all_spans(derived: &Derived) -> Vec<String> {
        let mut spans: Vec<String> = derived
            .requests
            .iter()
            .flat_map(|(_, body)| export_spans(body))
            .map(|s| s.to_string())
            .collect();
        spans.sort_unstable();
        spans
    }

    #[test]
    fn a_log_read_in_pieces_gives_the_traces_of_a_whole_read() {
        for runtime in ["pi", "claude_code"] {
            let (dirs, files) = fixture(runtime);
            let (_spill, spill) = spill_dir();
            let pieces = spill.join("pieces");
            let whole = derive(
                &setup(&dirs, &spill, true),
                &files,
                &Sent::default(),
                IDLE_MINUTES,
                0,
            )
            .unwrap();
            let cut = ReaderSetup {
                pieces_dir: &pieces,
                piece_bytes: 1,
                ..setup(&dirs, &spill, true)
            };
            let pieced = derive(&cut, &files, &Sent::default(), IDLE_MINUTES, 0).unwrap();
            assert!(pieced.unreadable.is_empty(), "{runtime}");
            let spans = all_spans(&whole);
            assert!(spans.len() >= 4, "{runtime}: {spans:?}");
            assert_eq!(all_spans(&pieced), spans, "{runtime}");
            assert_eq!(
                pieced.runs.values().flatten().count(),
                whole.runs.values().flatten().count(),
                "{runtime}"
            );
            assert!(!pieces.exists(), "the pieces are removed");
        }
    }

    #[test]
    fn a_piece_keeps_the_log_name_and_its_two_parent_directories() {
        let pieces = Utf8Path::new("/state/pieces");
        assert_eq!(
            piece_path(
                pieces,
                Utf8Path::new("/home/u/.claude/projects/p/s1/subagents/agent-a.jsonl")
            ),
            "/state/pieces/s1/subagents/agent-a.jsonl"
        );
        assert_eq!(
            piece_path(pieces, Utf8Path::new("/s.jsonl")),
            "/state/pieces/s.jsonl"
        );
    }

    #[test]
    fn a_pi_line_too_large_for_a_piece_drops_its_details() {
        let line = br#"{"type":"message","message":{"role":"toolResult","content":[],"details":{"calls":[1,2]}}}"#;
        let slim = without_details(line).unwrap();
        assert_eq!(
            slim,
            b"{\"message\":{\"content\":[],\"role\":\"toolResult\"},\"type\":\"message\"}\n"
        );
        assert_eq!(without_details(&slim), None);
        assert_eq!(without_details(b"not json"), None);
    }

    #[test]
    fn a_claude_code_piece_starts_at_a_user_record() {
        assert!(is_claude_user_record(br#"{"type":"user","message":{}}"#));
        assert!(!is_claude_user_record(
            br#"{"type":"assistant","message":{}}"#
        ));
        assert!(!is_claude_user_record(b"not json"));
    }

    #[test]
    fn the_reader_cannot_open_files_outside_the_log_directories() {
        let (dirs, _) = fixture("pi");
        let (_spill, spill) = spill_dir();
        let conn = open_reader(&setup(&dirs, &spill, false)).unwrap();
        let outside = format!("{}/Cargo.toml", env!("CARGO_MANIFEST_DIR"));
        let error = conn
            .execute_batch(&format!(
                "SELECT * FROM read_text({})",
                sql_string(&outside)
            ))
            .unwrap_err();
        assert!(
            error.to_string().contains("disabled by configuration"),
            "{error}"
        );
    }
}
