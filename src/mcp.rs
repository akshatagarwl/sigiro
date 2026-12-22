//! MCP (Model Context Protocol) endpoint of `sigiro serve`, at `/mcp` over
//! Streamable HTTP: service discovery, read-only telemetry queries and agent
//! log search for agent clients, plus the docs built into the binary.
//!
//! The tools run in the server that answers them, so their descriptions
//! always match the running version. They call the same functions as the
//! `/v1` handlers, after the same authentication and rate limits
//! ([`crate::server::build_http_router`]); each tool then checks its own
//! OAuth scope. Requests are stateless JSON: no session to lose when the
//! server restarts, and no stream held open per client.
//!
//! Tool descriptions are the agent's only documentation, so they carry the
//! same wording as the `#[utoipa::path]` descriptions in `server.rs`.

use std::sync::Arc;

use axum::http::request::Parts;
use rmcp::handler::server::router::tool::{ToolRoute, ToolRouter};
use rmcp::handler::server::tool::Extension;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{CallToolResult, ContentBlock, Implementation, ServerCapabilities, ServerConfig};
use rmcp::transport::streamable_http_server::{
    StreamableHttpServerConfig, StreamableHttpService, session::never::NeverSessionManager,
};
use rmcp::{ErrorData, ServerHandler, tool, tool_handler, tool_router};

use crate::TenantId;
use crate::auth::{AuthContext, QUERY_READ_SCOPE, SERVICES_READ_SCOPE};
use crate::docs_mcp::OfflineDocs;
use crate::server::AppState;

/// The `/mcp` service for [`crate::server::build_http_router`].
///
/// In open mode only loopback `Host` headers are accepted, so a web page
/// cannot reach an unauthenticated server through DNS rebinding. In hosted
/// mode every request carries a bearer token, which such a page cannot add.
pub fn service(state: Arc<AppState>) -> StreamableHttpService<SigiroMcp, NeverSessionManager> {
    let config = StreamableHttpServerConfig::default()
        .with_legacy_session_mode(false)
        .with_json_response(true)
        .with_sse_keep_alive(None);
    let config = if state.auth_mode.requires_auth() {
        config.disable_allowed_hosts()
    } else {
        config
    };
    let mcp = SigiroMcp::new(state);
    StreamableHttpService::new(
        move || Ok(mcp.clone()),
        Arc::new(NeverSessionManager::default()),
        config,
    )
}

/// Serialize any successful response to pretty JSON, matching the CLI's
/// "one format, so a human and a pipeline read the same bytes" rule.
fn json_result<T: serde::Serialize>(value: &T) -> Result<CallToolResult, ErrorData> {
    let text = serde_json::to_string_pretty(value).map_err(|e| {
        ErrorData::internal_error(format!("failed to serialize response: {e}"), None)
    })?;
    Ok(CallToolResult::success(vec![ContentBlock::text(text)]))
}

/// A failed call is a tool error the agent reads and can correct, with the
/// same title and detail the HTTP API returns.
fn tool_error(error: &axum_anyhow::ApiError) -> CallToolResult {
    let text = match error.detail() {
        Some(detail) => format!("{}: {detail}", error.title()),
        None => error.title().to_owned(),
    };
    CallToolResult::error(vec![ContentBlock::text(text)])
}

/// The tenant the authentication in front of `/mcp` put on the request, when
/// its credential may use `scope`. Open mode has no credential and one
/// tenant; in hosted mode a request without a credential gets nothing.
fn permitted_tenant(parts: &Parts, requires_auth: bool, scope: &str) -> Option<TenantId> {
    let permitted = match parts.extensions.get::<AuthContext>() {
        Some(context) => context.permits(scope),
        None => !requires_auth,
    };
    permitted
        .then(|| parts.extensions.get::<TenantId>().cloned())
        .flatten()
}

/// Tool argument structs.
///
/// `#[schemars(crate = "rmcp::schemars")]` is load-bearing. The `JsonSchema`
/// derive expands to a BARE `schemars::` path, so without it the macro looks
/// for a `schemars` crate in our dependency list and fails to compile —
/// re-exporting through `rmcp::schemars` alone does not satisfy the expansion.
/// The attribute points the derive at rmcp's re-export instead, which keeps
/// `schemars` out of our Cargo.toml and prevents a second, independently
/// versioned copy from drifting away from the one rmcp actually uses.
#[derive(Debug, serde::Deserialize, rmcp::schemars::JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct QueryArgs {
    /// Read-only SQL against allowlisted raw telemetry tables.
    pub(crate) sql: String,
}

#[derive(Debug, serde::Deserialize, rmcp::schemars::JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct DescribeServiceArgs {
    /// Service name, as returned by `list_services`.
    pub(crate) service: String,
    /// Hours of telemetry to describe, ending now. Default 24.
    pub(crate) hours: Option<u32>,
}

#[derive(Debug, serde::Deserialize, rmcp::schemars::JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct SearchAgentLogsArgs {
    /// Up to 16 terms; a field matches when it holds any of them.
    pub(crate) terms: Vec<String>,
    /// Hours to search, ending now. Default 168 (a week), at most 2160.
    pub(crate) hours: Option<u32>,
    /// Hits to return, best first. Default 20, at most 100.
    pub(crate) limit: Option<u32>,
}

/// The MCP tool surface of a running sigiro server.
#[derive(Clone)]
pub struct SigiroMcp {
    state: Arc<AppState>,
    tool_router: ToolRouter<Self>,
}

#[tool_router]
impl SigiroMcp {
    /// The operational tools, and the documentation tools when this binary
    /// has docs built in.
    pub fn new(state: Arc<AppState>) -> Self {
        let mut mcp = Self {
            state,
            tool_router: Self::tool_router(),
        };
        if let Some(docs) = OfflineDocs::embedded() {
            mcp.add_docs(&docs);
        }
        mcp
    }

    /// Answer the documentation tools from `docs`: the same tool names,
    /// schemas and answers as the hosted docs MCP, with no network.
    fn add_docs(&mut self, docs: &Arc<OfflineDocs>) {
        for tool in docs.tools() {
            let name = tool.name.clone();
            if self.tool_router.map.contains_key(name.as_ref()) {
                tracing::warn!(%name, "documentation tool name collides with an operational tool");
                continue;
            }
            let docs = Arc::clone(docs);
            let route = ToolRoute::new_dyn(tool, move |context| {
                let result = docs.call(&name, &context.arguments.unwrap_or_default());
                Box::pin(std::future::ready(Ok(result.into())))
            });
            self.tool_router
                .map
                .insert(route.name().to_owned().into(), route);
        }
    }

    /// The caller's tenant, when its credential may use `scope`.
    fn caller(&self, parts: &Parts, scope: &'static str) -> Result<TenantId, CallToolResult> {
        permitted_tenant(parts, self.state.auth_mode.requires_auth(), scope).ok_or_else(|| {
            CallToolResult::error(vec![ContentBlock::text(format!(
                "insufficient scope: this tool needs the OAuth scope `{scope}`"
            ))])
        })
    }

    #[tool(
        description = "Every service that has reported telemetry, with the first and last \
timestamp seen for each, as microseconds since the Unix epoch (`*_ts`) and RFC 3339 (`*_iso`). \
The entry point of an agent loop: pick a service here, then query its telemetry. Fails rather than returning a partial list \
if service count exceeds SIGIRO_MAX_RESULT_ROWS."
    )]
    async fn list_services(
        &self,
        Extension(parts): Extension<Parts>,
    ) -> Result<CallToolResult, ErrorData> {
        let tenant = match self.caller(&parts, SERVICES_READ_SCOPE) {
            Ok(tenant) => tenant,
            Err(denied) => return Ok(denied),
        };
        match crate::server::load_services(&self.state, &tenant).await {
            Ok(services) => json_result(&crate::responses::ServicesResponse { services }),
            Err(error) => Ok(tool_error(&error)),
        }
    }

    #[tool(
        description = "What one service's telemetry looks like, read from the data. It lists \
the span, log and resource attribute keys from up to 10,000 recent rows, with how often each \
appears and its JSON types, and every metric with its kind, temporality, monotonicity, unit, \
data point attribute keys and how to total it. Call it before writing SQL for a service: it \
shows which keys a producer really sends (for example token counts under `input_tokens` \
rather than `gen_ai.usage.input_tokens`) and whether a metric must be summed or differenced. \
An unknown name fails with the closest known names."
    )]
    async fn describe_service(
        &self,
        Extension(parts): Extension<Parts>,
        Parameters(args): Parameters<DescribeServiceArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let tenant = match self.caller(&parts, SERVICES_READ_SCOPE) {
            Ok(tenant) => tenant,
            Err(denied) => return Ok(denied),
        };
        match crate::server::describe_service(&self.state, &tenant, args.service, args.hours).await
        {
            Ok(description) => json_result(&description),
            Err(error) => Ok(tool_error(&error)),
        }
    }

    #[tool(
        description = "Search what coding agents (pi, Claude Code) did in past sessions on \
this server: their prompts, replies, and each tool call's input and output, as stored \
(redacted). Pass several terms: the words you expect the text to hold, not a description of \
it, plus likely identifiers, error codes and messages, file names, commands and tool names \
(for example [\"memory limit\", \"code: 241\", \"MEMORY_LIMIT_EXCEEDED\", \"clickhouse\"]). \
A term matches case-insensitively, as a whole word when it starts and ends with a letter, \
digit or `_`. Hits rank by how many terms they match and how rare those are, then by \
recency. Each hit has `field` (prompt, reply, tool_input or tool_output), the `matched` \
terms, `snippets` of text around them, its `span_name`, the run's `session_id` and `cwd`, \
and `trace_id` and `span_id` for reading the whole run with `run_query`. `timestamp` is in \
microseconds. Search again with the words the snippets show to narrow down."
    )]
    async fn search_agent_logs(
        &self,
        Extension(parts): Extension<Parts>,
        Parameters(args): Parameters<SearchAgentLogsArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let search = crate::agent_logs::search::Search::new(args.terms, args.hours, args.limit)
            .map_err(|e| ErrorData::invalid_params(format!("{e:#}"), None))?;
        self.query(&parts, &search.sql()).await
    }

    #[tool(
        description = "Execute read-only SQL against allowlisted telemetry tables: one \
SELECT, WITH, DESCRIBE or SUMMARIZE statement. On a self-hosted server, `DESCRIBE sigiro_spans` \
lists a table's columns (information_schema is not readable). Read attributes with \
`otel_semconv_attr(span_attributes, '<current OTel name>')`, which also finds older names for it; \
the semantic conventions are the table `otel_semconv`. Every `*timestamp` column is a TIMESTAMPTZ and the session time zone is UTC: bound it with \
`now() - INTERVAL '1 hour'`, `TIMESTAMPTZ '2026-01-01 00:00:00+00'` or \
`make_timestamptz(<microseconds>)`, never a bare integer. Result \
rows render timestamps as microseconds since the Unix epoch, and `duration` and intervals \
(such as `end_timestamp - timestamp`) in microseconds."
    )]
    async fn run_query(
        &self,
        Extension(parts): Extension<Parts>,
        Parameters(args): Parameters<QueryArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        self.query(&parts, &args.sql).await
    }

    /// Run `sql` for the caller. Rows cut at SIGIRO_MAX_RESULT_ROWS come
    /// with a second text block that says so.
    async fn query(&self, parts: &Parts, sql: &str) -> Result<CallToolResult, ErrorData> {
        let tenant = match self.caller(parts, QUERY_READ_SCOPE) {
            Ok(tenant) => tenant,
            Err(denied) => return Ok(denied),
        };
        match crate::server::run_query(&self.state, &tenant, sql).await {
            Ok((rows, truncated)) => {
                let mut result = json_result(&rows)?;
                if truncated {
                    result.content.push(ContentBlock::text(
                        "Truncated at SIGIRO_MAX_RESULT_ROWS rows: aggregate, or narrow the time range.",
                    ));
                }
                Ok(result)
            }
            Err(error) => Ok(tool_error(&error)),
        }
    }
}

#[tool_handler(router = self.tool_router)]
impl ServerHandler for SigiroMcp {
    fn get_info(&self) -> ServerConfig {
        let mut info = ServerConfig::default()
            .with_server_info(Implementation::new("sigiro", env!("SIGIRO_VERSION")));
        info.instructions = Some(
            "Observability tools over a sigiro server. Use `list_services` to find a \
service, `describe_service` to learn its attribute keys and metric shapes, then `run_query` \
to inspect its raw telemetry. `search_agent_logs` finds past coding-agent work by its words. \
Bound every query by \
`timestamp` with TIMESTAMPTZ values (`now() - INTERVAL '1 hour'`, or `make_timestamptz(<µs>)`); \
comparing it to a bare integer fails. Query results render timestamps, `duration` and \
intervals in MICROSECONDS."
                .to_string(),
        );
        info.capabilities = ServerCapabilities::builder().enable_tools().build();
        info
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;
    use crate::auth::{CredentialKind, TELEMETRY_INGEST_SCOPE};

    fn tenant() -> TenantId {
        TenantId::try_new("acme".to_owned()).expect("valid tenant")
    }

    fn request(context: Option<&[&str]>) -> Parts {
        let (mut parts, ()) = axum::http::Request::new(()).into_parts();
        parts.extensions.insert(tenant());
        if let Some(scopes) = context {
            parts.extensions.insert(AuthContext {
                tenant_id: tenant(),
                subject: "user".to_owned(),
                scopes: scopes
                    .iter()
                    .map(|s| (*s).to_owned())
                    .collect::<HashSet<_>>(),
                kind: CredentialKind::User,
            });
        }
        parts
    }

    #[test]
    fn open_mode_lets_every_tool_run() {
        let parts = request(None);
        assert_eq!(
            permitted_tenant(&parts, false, QUERY_READ_SCOPE),
            Some(tenant())
        );
    }

    #[test]
    fn hosted_mode_without_a_credential_gets_nothing() {
        let parts = request(None);
        assert_eq!(permitted_tenant(&parts, true, SERVICES_READ_SCOPE), None);
    }

    #[test]
    fn each_tool_needs_its_own_scope() {
        let parts = request(Some(&[SERVICES_READ_SCOPE]));
        assert_eq!(
            permitted_tenant(&parts, true, SERVICES_READ_SCOPE),
            Some(tenant())
        );
        assert_eq!(permitted_tenant(&parts, true, QUERY_READ_SCOPE), None);
    }

    #[test]
    fn an_ingest_only_credential_reads_nothing() {
        let parts = request(Some(&[TELEMETRY_INGEST_SCOPE]));
        assert_eq!(permitted_tenant(&parts, true, SERVICES_READ_SCOPE), None);
        assert_eq!(permitted_tenant(&parts, true, QUERY_READ_SCOPE), None);
    }
}
