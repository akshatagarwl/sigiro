use anyhow::{Context, Result, bail};

/// Explicit client auth mode — mirrors server-side AuthMode.
#[derive(Clone)]
pub enum ClientAuth {
    /// No access token configured. Server must be in open mode.
    Open,
    /// Bearer token auth.
    Bearer { token: String },
    /// OAuth tokens stored in the sops-encrypted credentials file.
    OAuth {
        session: std::sync::Arc<crate::oauth::OAuthSession>,
    },
}

impl ClientAuth {
    /// Build from a raw OAuth access token.
    /// Empty string → Open (logged once at build time).
    pub(crate) fn from_access_token(access_token: String) -> Self {
        if access_token.is_empty() {
            tracing::debug!("client_auth=open — no access token configured");
            ClientAuth::Open
        } else {
            ClientAuth::Bearer {
                token: access_token,
            }
        }
    }

    /// Apply authentication to a request.
    pub(crate) async fn apply(
        &self,
        req: reqwest::RequestBuilder,
    ) -> Result<reqwest::RequestBuilder> {
        match self {
            ClientAuth::Open => Ok(req),
            ClientAuth::Bearer { token } => Ok(req.bearer_auth(token)),
            ClientAuth::OAuth { session } => Ok(req.bearer_auth(session.access_token().await?)),
        }
    }

    async fn refresh(&self) -> Result<Option<String>> {
        match self {
            ClientAuth::OAuth { session } => session.force_refresh().await.map(Some),
            ClientAuth::Open | ClientAuth::Bearer { .. } => Ok(None),
        }
    }

    fn unauthorized_message(&self) -> &'static str {
        match self {
            ClientAuth::OAuth { .. } => {
                "Unauthorized (401): the stored OAuth session was rejected; run `sigiro auth login`"
            }
            ClientAuth::Bearer { .. } => {
                "Unauthorized (401): the configured bearer token was rejected"
            }
            ClientAuth::Open => "Unauthorized (401): this endpoint requires authentication",
        }
    }
}

/// HTTP client for hosted mode — CLI clients go through sigiro serve instead of direct DuckDB.
#[derive(Clone)]
pub struct SigiroClient {
    http: reqwest::Client,
    base_url: String,
    auth: ClientAuth,
}

impl SigiroClient {
    pub fn new(base_url: &str, auth: ClientAuth) -> Self {
        Self {
            http: crate::tls::http_client()
                .build()
                .expect("the HTTP client has a fixed, valid configuration"),
            base_url: base_url.trim_end_matches('/').to_string(),
            auth,
        }
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    /// Send once, and once more after the server's `Retry-After` when it
    /// answers 429. Every `/v1` call is read-only, so a retry is safe, and one
    /// retry rides out a briefly full query-admission queue.
    async fn send(&self, request: reqwest::RequestBuilder) -> Result<reqwest::Response> {
        let busy_retry = request.try_clone();
        let response = self.send_once(request).await?;
        if response.status() != reqwest::StatusCode::TOO_MANY_REQUESTS {
            return Ok(response);
        }
        let Some(again) = busy_retry else {
            return Ok(response);
        };
        let retry_after = response
            .headers()
            .get(reqwest::header::RETRY_AFTER)
            .and_then(|v| v.to_str().ok());
        tokio::time::sleep(busy_retry_delay(retry_after)).await;
        self.send_once(again).await
    }

    async fn send_once(&self, request: reqwest::RequestBuilder) -> Result<reqwest::Response> {
        let retry = request.try_clone();
        let response = self
            .auth
            .apply(request)
            .await?
            .send()
            .await
            .context("failed to connect to sigiro server")?;
        if response.status() != reqwest::StatusCode::UNAUTHORIZED {
            return Ok(response);
        }
        let Some(token) = self.auth.refresh().await? else {
            return Ok(response);
        };
        retry
            .context("authenticated request cannot be retried after token refresh")?
            .bearer_auth(token)
            .send()
            .await
            .context("failed to retry request after refreshing the access token")
    }

    async fn expect_ok(&self, resp: reqwest::Response) -> Result<reqwest::Response> {
        match resp.status().as_u16() {
            200 => Ok(resp),
            401 => bail!(self.auth.unauthorized_message()),
            429 => {
                let retry_after = resp
                    .headers()
                    .get(reqwest::header::RETRY_AFTER)
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_owned);
                let body = resp.text().await.unwrap_or_default();
                bail!(rate_limited_message(&body, retry_after.as_deref()))
            }
            s => {
                let body = resp.text().await.context("failed to read error body")?;
                bail!("Server error ({s}): {body}")
            }
        }
    }

    pub async fn query(&self, sql: &str) -> Result<Vec<serde_json::Value>> {
        let req = self
            .http
            .post(format!("{}/v1/query", self.base_url))
            .body(sql.to_string());
        let resp = self.send(req).await?;

        let resp = self.expect_ok(resp).await?;
        resp.json().await.context("failed to parse query response")
    }

    /// Search the agent transcripts this server keeps, as one `/v1/query` query
    /// ([`crate::agent_logs::search`]); the hits, best first.
    pub async fn search_agent_logs(
        &self,
        search: &crate::agent_logs::search::Search,
    ) -> Result<Vec<serde_json::Value>> {
        self.query(&search.sql()).await
    }

    /// GET /v1/services — every service that has reported telemetry, with
    /// per-signal counts and the first and last timestamps seen. Returns an
    /// error rather than an incomplete list if SIGIRO_MAX_RESULT_ROWS is exceeded.
    pub async fn services(&self) -> Result<crate::responses::ServicesResponse> {
        let req = self.http.get(format!("{}/v1/services", self.base_url));
        let resp = self.send(req).await?;

        let resp = self.expect_ok(resp).await?;
        resp.json()
            .await
            .context("failed to parse services response")
    }

    /// GET /v1/services/{name} — the shape of one service's telemetry.
    pub async fn describe_service(
        &self,
        name: &str,
        hours: Option<u32>,
    ) -> Result<crate::describe::ServiceDescription> {
        let mut url = reqwest::Url::parse(&format!("{}/v1/services/", self.base_url))
            .context("invalid server URL")?;
        url.path_segments_mut()
            .map_err(|()| anyhow::anyhow!("server URL cannot have a path"))?
            .pop_if_empty()
            .push(name);
        let mut req = self.http.get(url);
        if let Some(hours) = hours {
            req = req.query(&[("hours", hours)]);
        }
        let resp = self.send(req).await?;
        let resp = self.expect_ok(resp).await?;
        resp.json()
            .await
            .context("failed to parse service description")
    }

    /// Read a 2xx JSON body, or turn the failure into an error that carries the
    /// server's own reason.
    async fn json_or_error(&self, resp: reqwest::Response) -> Result<serde_json::Value> {
        let status = resp.status();
        if status == reqwest::StatusCode::NO_CONTENT {
            return Ok(serde_json::Value::Null);
        }
        if status.is_success() {
            return resp.json().await.context("failed to parse response");
        }
        let body = resp.text().await.unwrap_or_default();
        let detail = serde_json::from_str::<serde_json::Value>(&body)
            .ok()
            .and_then(|value| {
                value
                    .get("detail")
                    .and_then(|d| d.as_str())
                    .map(str::to_owned)
            })
            .unwrap_or(body);
        match status.as_u16() {
            401 => bail!("{} {detail}", self.auth.unauthorized_message()),
            s => bail!("Server error ({s}): {detail}"),
        }
    }

    /// GET /v1/ingest-keys — the workspace's ingest keys, without secrets.
    pub async fn list_ingest_keys(&self) -> Result<serde_json::Value> {
        let req = self.http.get(format!("{}/v1/ingest-keys", self.base_url));
        let resp = self.send(req).await?;
        self.json_or_error(resp).await
    }

    /// POST /v1/ingest-keys — create a key; the response holds the secret once.
    pub async fn create_ingest_key(&self, name: &str) -> Result<serde_json::Value> {
        let req = self
            .http
            .post(format!("{}/v1/ingest-keys", self.base_url))
            .json(&serde_json::json!({ "name": name }));
        let resp = self.send(req).await?;
        self.json_or_error(resp).await
    }

    /// DELETE /v1/ingest-keys/{id}.
    pub async fn revoke_ingest_key(&self, id: &str) -> Result<()> {
        let req = self
            .http
            .delete(format!("{}/v1/ingest-keys/{id}", self.base_url));
        let resp = self.send(req).await?;
        self.json_or_error(resp).await.map(drop)
    }

    /// GET /health — typed response. Returns the parsed `HealthResponse` for
    /// both 200 (Ready) and 503 (Starting/Degraded) so callers can branch on
    /// the variant. Auth is not required (health is public).
    pub async fn health(&self) -> Result<crate::responses::HealthResponse> {
        let req = self.http.get(format!("{}/health", self.base_url));
        let resp = self.send(req).await?;

        match resp.status().as_u16() {
            200 | 503 => resp
                .json::<crate::responses::HealthResponse>()
                .await
                .context("failed to parse /health response"),
            401 => bail!(self.auth.unauthorized_message()),
            s => {
                let body = resp.text().await.context("failed to read error body")?;
                bail!("Server error ({s}): {body}")
            }
        }
    }
}

/// Build a client from config.
///
/// An explicit `SIGIRO_ACCESS_TOKEN` takes precedence over the sops-encrypted
/// credentials file. A stored OAuth login selects the hosted endpoint unless
/// `SIGIRO_ENDPOINT` is explicitly configured.
pub async fn try_build_client() -> anyhow::Result<SigiroClient> {
    let configured_endpoint = crate::config::ENDPOINT
        .value()
        .map_err(anyhow::Error::from)?;
    let access_token = crate::config::ACCESS_TOKEN.value().unwrap_or_default();
    if !access_token.is_empty() {
        let endpoint = if configured_endpoint.is_empty() {
            "http://localhost:9999".to_string()
        } else {
            configured_endpoint
        };
        return Ok(SigiroClient::new(
            &endpoint,
            ClientAuth::from_access_token(access_token),
        ));
    }
    if let Some(session) = crate::oauth::OAuthSession::load().await? {
        let endpoint = if configured_endpoint.is_empty() {
            session.endpoint().await
        } else {
            configured_endpoint
        };
        return Ok(SigiroClient::new(
            &endpoint,
            ClientAuth::OAuth {
                session: std::sync::Arc::new(session),
            },
        ));
    }
    let endpoint = if configured_endpoint.is_empty() {
        "http://localhost:9999".to_string()
    } else {
        configured_endpoint
    };
    Ok(SigiroClient::new(&endpoint, ClientAuth::Open))
}

/// How long to wait before retrying a 429: the server's `Retry-After` in
/// seconds, clamped to 1..=5 so a large hint cannot stall the caller.
fn busy_retry_delay(retry_after: Option<&str>) -> std::time::Duration {
    let secs = retry_after
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(1)
        .clamp(1, 5);
    std::time::Duration::from_secs(secs)
}

/// Describe a 429 with the server's reason and retry hint, so a caller can
/// tell a full query-admission queue from the request rate limiter.
fn rate_limited_message(body: &str, retry_after: Option<&str>) -> String {
    let detail = serde_json::from_str::<serde_json::Value>(body)
        .ok()
        .and_then(|v| {
            let title = v.get("title")?.as_str()?.to_owned();
            Some(match v.get("detail").and_then(|d| d.as_str()) {
                Some(detail) if !detail.is_empty() => format!("{title}: {detail}"),
                _ => title,
            })
        })
        .unwrap_or_else(|| body.trim().chars().take(200).collect());
    let mut message = String::from("Server busy (429)");
    if !detail.is_empty() {
        message.push_str(": ");
        message.push_str(&detail);
    }
    match retry_after {
        Some(secs) => message.push_str(&format!(". Retry after {secs}s.")),
        None => message.push_str(". Try again later."),
    }
    message
}

#[cfg(test)]
mod tests {
    use super::{busy_retry_delay, rate_limited_message};
    use std::time::Duration;

    #[test]
    fn busy_retry_delay_follows_retry_after_within_bounds() {
        assert_eq!(busy_retry_delay(Some("2")), Duration::from_secs(2));
        assert_eq!(busy_retry_delay(Some("0")), Duration::from_secs(1));
        assert_eq!(busy_retry_delay(Some("600")), Duration::from_secs(5));
        assert_eq!(
            busy_retry_delay(Some("Wed, 21 Oct 2026 07:28:00 GMT")),
            Duration::from_secs(1)
        );
        assert_eq!(busy_retry_delay(None), Duration::from_secs(1));
    }

    #[test]
    fn rate_limited_message_names_the_admission_queue() {
        let body = r#"{"status":429,"title":"query rejected","detail":"query workload admission rejected: per-tenant capacity 4 is in use"}"#;
        assert_eq!(
            rate_limited_message(body, Some("1")),
            "Server busy (429): query rejected: query workload admission rejected: per-tenant capacity 4 is in use. Retry after 1s."
        );
    }

    #[test]
    fn rate_limited_message_handles_plain_and_empty_bodies() {
        assert_eq!(
            rate_limited_message("Too Many Requests!", None),
            "Server busy (429): Too Many Requests!. Try again later."
        );
        assert_eq!(
            rate_limited_message("", None),
            "Server busy (429). Try again later."
        );
    }
}
