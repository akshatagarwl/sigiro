//! Searching the transcripts sigiro keeps of coding-agent sessions.
//!
//! A search is one read-only SQL query over `sigiro_spans`, sent to `/v1/query` like any other,
//! so it needs no index, no new endpoint and no scope beyond reading telemetry, and it sees
//! exactly the redacted text the reader stored. It looks for terms, grep-style, in the prompt,
//! the replies and each tool call's input and output of the spans the reader wrote (scope
//! `sigiro.agent_logs`), and returns the best fields with a snippet around each match.
//!
//! An agent finds things best by searching for the words it expects the text to hold rather
//! than by describing them, so a search takes several terms: words, identifiers, error codes,
//! file names, commands. A term matches case-insensitively, and as a whole word when it starts
//! and ends with a letter, digit or `_` (`OOM` does not match `zoom`). A field ranks by the
//! terms it matches, each weighted by how rare it is among the fields that match any (the
//! inverse document frequency of BM25, without its term counts), then by recency.

use anyhow::{Result, ensure};

/// The most terms a search takes.
pub const MAX_TERMS: usize = 16;
/// The longest term, in characters.
pub const MAX_TERM_CHARS: usize = 200;
/// The hours searched when a search does not say.
pub const DEFAULT_HOURS: u32 = 7 * 24;
/// The most hours a search covers.
pub const MAX_HOURS: u32 = 90 * 24;
/// The hits returned when a search does not say.
pub const DEFAULT_LIMIT: u32 = 20;
/// The most hits a search returns.
pub const MAX_LIMIT: u32 = 100;
/// Characters of context on each side of a match in a snippet.
const CONTEXT: usize = 120;
/// Snippets per hit, for its first matched terms.
const SNIPPETS: usize = 3;

/// A search over agent transcripts.
#[derive(Debug, Clone)]
pub struct Search {
    /// What to look for; a field matches when it holds any of them.
    pub terms: Vec<String>,
    /// How many hours back from now to search.
    pub hours: u32,
    /// How many hits to return, best first.
    pub limit: u32,
}

impl Search {
    /// A search for `terms` over the last `hours` (default a week), returning `limit` hits
    /// (default 20). Blank terms are dropped; a search needs at least one other.
    pub fn new(terms: Vec<String>, hours: Option<u32>, limit: Option<u32>) -> Result<Self> {
        let terms: Vec<String> = terms
            .into_iter()
            .map(|t| t.trim().to_owned())
            .filter(|t| !t.is_empty())
            .collect();
        ensure!(!terms.is_empty(), "a search needs at least one term");
        ensure!(
            terms.len() <= MAX_TERMS,
            "a search takes at most {MAX_TERMS} terms, not {}",
            terms.len()
        );
        if let Some(long) = terms.iter().find(|t| t.chars().count() > MAX_TERM_CHARS) {
            anyhow::bail!("a term is at most {MAX_TERM_CHARS} characters: {long:.40}…");
        }
        let hours = hours.unwrap_or(DEFAULT_HOURS);
        ensure!(
            (1..=MAX_HOURS).contains(&hours),
            "hours must be 1 to {MAX_HOURS}, not {hours}"
        );
        let limit = limit.unwrap_or(DEFAULT_LIMIT);
        ensure!(
            (1..=MAX_LIMIT).contains(&limit),
            "limit must be 1 to {MAX_LIMIT}, not {limit}"
        );
        Ok(Self {
            terms,
            hours,
            limit,
        })
    }

    /// The query: one row per hit, best first, with `timestamp` (µs), `trace_id`, `span_id`,
    /// `span_name`, the run's `session_id` and `cwd`, `field` (`prompt`, `reply`, `tool_input`
    /// or `tool_output`), the `matched` terms, `score` and `snippets`. Each term's pattern is a
    /// constant in the text, so DuckDB compiles it once rather than once per row, as it would a
    /// pattern read from a column.
    pub fn sql(&self) -> String {
        let terms = self
            .terms
            .iter()
            .map(|t| {
                format!(
                    "{{'term': {}, 'snippet': {}}}",
                    literal(t),
                    literal(&format!(
                        "(?is).{{0,{CONTEXT}}}(?:{}).{{0,{CONTEXT}}}",
                        whole_word(t)
                    )),
                )
            })
            .collect::<Vec<_>>()
            .join(", ");
        let matches = self
            .terms
            .iter()
            .map(|t| {
                format!(
                    "CASE WHEN regexp_matches(fields.text, {}) THEN {} END",
                    literal(&format!("(?i){}", whole_word(t))),
                    literal(t)
                )
            })
            .collect::<Vec<_>>()
            .join(", ");
        format!(
            include_str!("search.sql"),
            terms = terms,
            matches = matches,
            hours = self.hours,
            limit = self.limit,
            snippets = SNIPPETS,
        )
    }
}

/// `term` as an RE2 pattern: escaped, and bounded by `\b` on each side that starts or ends with
/// a word character.
fn whole_word(term: &str) -> String {
    let word = |c: Option<char>| c.is_some_and(|c| c.is_ascii_alphanumeric() || c == '_');
    let edge = |w: bool| if w { r"\b" } else { "" };
    format!(
        "{}{}{}",
        edge(word(term.chars().next())),
        regex::escape(term),
        edge(word(term.chars().last())),
    )
}

/// `s` as a SQL string literal.
fn literal(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pool::{ProjectPool, ReaderPool};
    use crate::storage::StorageMode;

    /// A project with one run: a prompt about a ClickHouse failure, a reply, and a tool call
    /// whose output holds the error. Another run's prompt mentions only `zoom`.
    fn project() -> (tempfile::TempDir, ProjectPool, ReaderPool) {
        let dir = tempfile::tempdir().unwrap();
        let data = camino::Utf8PathBuf::from_path_buf(dir.path().to_path_buf()).unwrap();
        let pool = ProjectPool::new(data, 4, StorageMode::local());
        let writer = pool.create_project_writer("p").unwrap();
        let span = |trace: &str, span: &str, parent: &str, name: &str, attrs: serde_json::Value| {
            format!(
                "(now() - INTERVAL '1 hour', now() - INTERVAL '1 hour', 1, '{trace}', '{span}', \
                 '{parent}', 'pi', '{name}', 0, 0, 'sigiro.agent_logs', {})",
                literal(&attrs.to_string())
            )
        };
        let messages = |role: &str, text: &str| {
            serde_json::json!([{"role": role, "parts": [{"type": "text", "content": text}]}])
                .to_string()
        };
        let rows = [
            span(
                "t1",
                "root",
                "",
                "invoke_agent pi",
                serde_json::json!({
                    "gen_ai.conversation.id": "session-1",
                    "process.working_directory": "/work/app",
                    "gen_ai.input.messages": messages("user", "why did the ClickHouse query fail?"),
                }),
            ),
            span(
                "t1",
                "chat",
                "root",
                "chat model",
                serde_json::json!({
                    "gen_ai.output.messages": messages("assistant", "Checking the query log for the failure."),
                }),
            ),
            span(
                "t1",
                "tool",
                "root",
                "execute_tool bash",
                serde_json::json!({
                    "gen_ai.tool.call.arguments": "{\"command\":\"clickhouse-client -q 'SELECT 1'\"}",
                    "gen_ai.tool.call.result": "Code: 241. DB::Exception: Memory limit (total) exceeded: OOM",
                }),
            ),
            span(
                "t3",
                "live",
                "root3",
                "execute_tool bash",
                serde_json::json!({
                    "gen_ai.conversation.id": "session-3",
                    "process.working_directory": "/work/live",
                    "gen_ai.tool.call.result": "still running: segfault in worker",
                }),
            ),
            span(
                "t2",
                "root2",
                "",
                "invoke_agent pi",
                serde_json::json!({
                    "gen_ai.conversation.id": "session-2",
                    "gen_ai.input.messages": messages("user", "join the zoom call"),
                }),
            ),
        ];
        writer
            .execute_batch(&format!(
                "INSERT INTO lake.sigiro_spans (timestamp, end_timestamp, duration, trace_id, \
                 span_id, parent_span_id, service_name, span_name, span_kind, status_code, \
                 scope_name, span_attributes) VALUES {}",
                rows.join(", ")
            ))
            .unwrap();
        pool.return_writer("p", writer);
        let readers = pool.create_project("p").unwrap();
        (dir, pool, readers)
    }

    /// Search for `terms` as `/v1/query` would run it: checked against the policy, then on a
    /// reader.
    fn hits(readers: &ReaderPool, terms: &[&str]) -> Vec<serde_json::Value> {
        let terms = terms.iter().map(|t| (*t).to_owned()).collect();
        let sql = Search::new(terms, None, None).unwrap().sql();
        readers.check(&sql).unwrap_or_else(|e| panic!("{e}\n{sql}"));
        let reader = readers.get().unwrap();
        let mut stmt = reader
            .prepare(&format!("SELECT to_json(h)::VARCHAR FROM ({sql}) h"))
            .unwrap();
        stmt.query_map([], |row| row.get::<_, String>(0))
            .unwrap()
            .map(|json| serde_json::from_str(&json.unwrap()).unwrap())
            .collect()
    }

    #[test]
    fn the_field_with_the_rarest_terms_ranks_first_with_its_run() {
        let (_dir, _pool, readers) = project();
        let hits = hits(&readers, &["failure", "code: 241", "OOM", "clickhouse"]);
        let first = &hits[0];
        assert_eq!(first["field"], "tool_output");
        assert_eq!(first["session_id"], "session-1");
        assert_eq!(first["cwd"], "/work/app");
        assert_eq!(first["matched"], serde_json::json!(["code: 241", "OOM"]));
        let snippets = first["snippets"].as_array().unwrap();
        assert_eq!(snippets.len(), 1, "overlapping matches share a snippet");
        let snippet = snippets[0].as_str().unwrap();
        assert!(snippet.contains("Code: 241. DB::Exception"), "{snippet}");
        let fields: Vec<&str> = hits.iter().map(|h| h["field"].as_str().unwrap()).collect();
        assert!(
            fields.contains(&"prompt")
                && fields.contains(&"reply")
                && fields.contains(&"tool_input"),
            "{fields:?}"
        );
    }

    #[test]
    fn a_prompt_is_searched_as_text_not_json() {
        let (_dir, _pool, readers) = project();
        assert!(hits(&readers, &["role"]).is_empty());
        let prompt = hits(&readers, &["why did"]);
        assert_eq!(
            prompt[0]["snippets"][0],
            "why did the ClickHouse query fail?"
        );
        let input = hits(&readers, &["command"]);
        assert!(input.is_empty(), "{input:?}");
    }

    #[test]
    fn a_word_matches_whole_words_and_punctuation_matches_anywhere() {
        let (_dir, _pool, readers) = project();
        assert!(hits(&readers, &["oo"]).is_empty());
        let zoom = hits(&readers, &["zoom"]);
        assert_eq!(zoom.len(), 1);
        assert_eq!(zoom[0]["session_id"], "session-2");
        let oom = hits(&readers, &["oom"]);
        assert!(!oom.is_empty() && oom.iter().all(|h| h["session_id"] == "session-1"));
        assert_eq!(hits(&readers, &["::"]).len(), 1);
        assert_eq!(hits(&readers, &["'SELECT 1'"]).len(), 1);
    }

    #[test]
    fn a_hit_in_a_running_run_names_its_session_from_the_span() {
        let (_dir, _pool, readers) = project();
        let hits = hits(&readers, &["segfault"]);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0]["session_id"], "session-3");
        assert_eq!(hits[0]["cwd"], "/work/live");
    }

    #[test]
    fn a_search_is_bounded() {
        assert!(Search::new(vec![" ".into()], None, None).is_err());
        assert!(Search::new(vec!["a".into(); MAX_TERMS + 1], None, None).is_err());
        assert!(Search::new(vec!["x".repeat(MAX_TERM_CHARS + 1)], None, None).is_err());
        assert!(Search::new(vec!["a".into()], Some(0), None).is_err());
        assert!(Search::new(vec!["a".into()], None, Some(MAX_LIMIT + 1)).is_err());
        let s = Search::new(vec![" a ".into(), String::new()], None, None).unwrap();
        assert_eq!(
            (s.terms, s.hours, s.limit),
            (vec!["a".to_owned()], DEFAULT_HOURS, DEFAULT_LIMIT)
        );
    }

    #[test]
    fn terms_are_quoted_and_escaped() {
        assert_eq!(literal("it's"), "'it''s'");
        assert_eq!(whole_word("code: 241"), r"\bcode: 241\b");
        assert_eq!(whole_word("a.b"), r"\ba\.b\b");
        assert_eq!(whole_word("::"), "::");
        assert_eq!(whole_word("-v"), r"\-v\b");
    }
}
