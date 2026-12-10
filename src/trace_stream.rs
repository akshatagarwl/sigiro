use std::{convert::Infallible, sync::Arc, time::Duration};

use axum::{
    Extension,
    extract::State,
    http::HeaderMap,
    response::{
        IntoResponse, Sse,
        sse::{Event, KeepAlive},
    },
};
use axum_anyhow::{ApiResult, bad_request, too_many_requests};
use axum_extra::routing::TypedPath;
use serde_json::json;

use crate::{
    auth,
    server::{AppState, execute_sql},
    types::TenantId,
};

static STREAM_LIMIT: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(32);

#[derive(TypedPath, serde::Deserialize)]
#[typed_path("/traces/{trace_id}/stream")]
pub(crate) struct TraceStreamPath {
    trace_id: String,
}

#[utoipa::path(
    get,
    path = "/v1/traces/{trace_id}/stream",
    tag = "Telemetry",
    operation_id = "stream-trace",
    summary = "Follow a trace's stored spans",
    description = "Streams tenant-scoped snapshots once per second when stored spans change. Each snapshot contains spans and a truncated flag. Connections rotate after 60 seconds; reconnect to continue. Credentials are revalidated before every query. OTLP normally exports completed spans: connection status is not trace lifecycle status. Producers may explicitly record sigiro.trace.state on the root span as running or completed. No completion is inferred from inactivity.",
    params(("trace_id" = String, Path, description = "32 hexadecimal characters")),
    responses((status = 200, description = "snapshot events contain JSON; stream-error events terminate the stream. A ready event confirms connection. Heartbeat comments keep idle streams open.", content_type = "text/event-stream"))
)]
pub(crate) async fn trace_stream_handler(
    TraceStreamPath { trace_id }: TraceStreamPath,
    State(state): State<Arc<AppState>>,
    Extension(tenant): Extension<TenantId>,
    headers: HeaderMap,
) -> ApiResult<impl IntoResponse> {
    let sql = trace_sql(&trace_id)?;
    let permit = STREAM_LIMIT.try_acquire().map_err(|_| {
        too_many_requests("Too many trace streams", "Pause another stream and retry.")
    })?;
    let credential = match &state.auth_mode {
        auth::AuthMode::Open => None,
        auth::AuthMode::Jwt { .. } => Some(auth::extract_api_credential(&headers)?),
    };
    Ok(trace_response(state, tenant, credential, sql, permit))
}

fn trace_sql(trace_id: &str) -> ApiResult<String> {
    if trace_id.len() != 32 || !trace_id.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(bad_request(
            "Invalid trace id",
            "Expected 32 hexadecimal characters",
        ));
    }
    Ok(format!(
        concat!(
            "SELECT * FROM (SELECT DISTINCT ON (span_id) ",
            "epoch_us(timestamp) AS start_us, duration, service_name, span_name, ",
            "span_id, parent_span_id, status_code, status_message, span_attributes, ",
            "resource_attributes, events_json, links_json FROM sigiro_spans ",
            "WHERE trace_id = '{}' ORDER BY span_id, duration DESC) latest ",
            "ORDER BY start_us, span_id LIMIT 2001"
        ),
        trace_id.to_ascii_lowercase()
    ))
}

async fn stream_auth_error(
    mode: &auth::AuthMode,
    tenant: &TenantId,
    credential: &Option<auth::ApiCredential>,
) -> Option<&'static str> {
    let Some(credential) = credential else {
        return mode.requires_auth().then_some("unauthorized");
    };
    match mode
        .authenticate(
            &credential.token,
            auth::TRACES_READ_SCOPE,
            credential.scheme,
        )
        .await
    {
        Ok(context) if &context.tenant_id == tenant => None,
        Err(auth::AuthError::JwksUnavailable) => Some("authentication_unavailable"),
        _ => Some("unauthorized"),
    }
}

fn trace_response(
    state: Arc<AppState>,
    tenant: TenantId,
    credential: Option<auth::ApiCredential>,
    sql: String,
    permit: tokio::sync::SemaphorePermit<'static>,
) -> impl IntoResponse {
    let stream = async_stream::stream! {
        let _permit = permit;
        yield Ok::<_, Infallible>(Event::default().event("ready").data("{}"));
        let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
        let mut previous = String::new();
        while tokio::time::Instant::now() < deadline {
            if let Some(code) = stream_auth_error(&state.auth_mode, &tenant, &credential).await {
                let error = Event::default().event("stream-error");
                yield Ok(error.data(json!({"code": code}).to_string()));
                break;
            }
            match execute_sql(&state, &tenant, &sql).await {
                Ok((mut spans, capped)) => {
                    let truncated = capped || spans.len() > 2000;
                    spans.truncate(2000);
                    let snapshot = json!({"spans": spans, "truncated": truncated}).to_string();
                    if snapshot != previous {
                        yield Ok(Event::default().event("snapshot").data(snapshot.clone()));
                        previous = snapshot;
                    }
                }
                Err(error) => {
                    tracing::warn!(%error, "trace stream query failed");
                    yield Ok(Event::default().event("stream-error").data(r#"{"code":"query_failed"}"#));
                    break;
                }
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    };
    (
        [
            ("cache-control", "no-store, no-transform"),
            ("x-accel-buffering", "no"),
        ],
        Sse::new(stream).keep_alive(KeepAlive::new().interval(Duration::from_secs(10))),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn stream_auth_revalidates_credentials() {
        use auth::test_support::{jwt_mode, user_token};

        let (mode, _) = jwt_mode();
        let tenant = TenantId::try_new("tenant_a".to_owned()).unwrap();
        for (token_tenant, scope, expires_in, expected) in [
            ("tenant_a", auth::TRACES_READ_SCOPE, 3600, None),
            (
                "tenant_b",
                auth::TRACES_READ_SCOPE,
                3600,
                Some("unauthorized"),
            ),
            (
                "tenant_a",
                auth::TELEMETRY_INGEST_SCOPE,
                3600,
                Some("unauthorized"),
            ),
            (
                "tenant_a",
                auth::TRACES_READ_SCOPE,
                -120,
                Some("unauthorized"),
            ),
        ] {
            let credential = Some(auth::ApiCredential {
                scheme: auth::CredentialScheme::Bearer,
                token: user_token(token_tenant, scope, expires_in),
            });
            assert_eq!(
                stream_auth_error(&mode, &tenant, &credential).await,
                expected
            );
        }
        assert_eq!(
            stream_auth_error(&mode, &tenant, &None).await,
            Some("unauthorized")
        );
        assert_eq!(
            stream_auth_error(&auth::AuthMode::Open, &tenant, &None).await,
            None
        );
    }

    #[test]
    fn stream_route_is_relative_to_the_v1_router() {
        let route = TraceStreamPath {
            trace_id: "a".repeat(32),
        };
        assert_eq!(
            route.to_string(),
            format!("/traces/{}/stream", "a".repeat(32))
        );
    }

    #[test]
    fn trace_ids_are_validated_before_sql_construction() {
        for invalid in [
            "",
            "abc",
            "' OR 1=1 --",
            "../../admin",
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaag",
        ] {
            assert!(trace_sql(invalid).is_err(), "{invalid}");
        }
        let sql = trace_sql(&"AB".repeat(16)).unwrap();
        assert!(sql.contains(&format!("trace_id = '{}'", "ab".repeat(16))));
        assert!(sql.ends_with("LIMIT 2001"));
    }
}
