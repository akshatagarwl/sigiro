use anyhow::Result;
use arrow::record_batch::RecordBatch;
use axum::{
    Router,
    body::Bytes,
    extract::State,
    http::{StatusCode, header::CONTENT_TYPE},
    response::{IntoResponse, Response as AxumResponse},
    routing::post,
};
use headers::HeaderMapExt;
use opentelemetry_proto::tonic::collector::{
    logs::v1::{
        ExportLogsPartialSuccess, ExportLogsServiceRequest, ExportLogsServiceResponse,
        logs_service_server::{LogsService, LogsServiceServer},
    },
    metrics::v1::{
        ExportMetricsPartialSuccess, ExportMetricsServiceRequest, ExportMetricsServiceResponse,
        metrics_service_server::{MetricsService, MetricsServiceServer},
    },
    profiles::v1development::{
        ExportProfilesPartialSuccess, ExportProfilesServiceRequest, ExportProfilesServiceResponse,
        profiles_service_server::{ProfilesService, ProfilesServiceServer},
    },
    trace::v1::{
        ExportTracePartialSuccess, ExportTraceServiceRequest, ExportTraceServiceResponse,
        trace_service_server::{TraceService, TraceServiceServer},
    },
};
use prost::Message;
use sigiro_segments::{InputFormat, MetricBatches, SplitTraces};
use std::sync::Arc;
use tonic::codec::CompressionEncoding;
use tonic::{Request, Response, Status};
use tower_governor::{GovernorLayer, governor::GovernorConfigBuilder};
use tracing_attributes::instrument;

use crate::inserter::{MsgRouter, RequestKey, RouterError};
use crate::types::IngestMsg;

/// Convenience helper for `Status::internal` to avoid repeating `format!` at call sites.
fn status_internal(msg: impl std::fmt::Display) -> Status {
    Status::internal(msg.to_string())
}

pub struct OtlpGrpcService {
    router: Arc<MsgRouter>,
    auth_mode: crate::auth::AuthMode,
    /// `SIGIRO_MAX_INGEST_BODY_BYTES` — resolved once at construction (see
    /// `crate::config::max_ingest_body_bytes`) and applied to every gRPC
    /// service via `max_decoding_message_size` below, matching the cap the
    /// OTLP HTTP router applies via `DefaultBodyLimit` (`otlp_http_router`).
    max_body_bytes: usize,
}

impl OtlpGrpcService {
    pub(crate) fn new(
        router: Arc<MsgRouter>,
        auth_mode: crate::auth::AuthMode,
        max_body_bytes: usize,
    ) -> Self {
        Self {
            router,
            auth_mode,
            max_body_bytes,
        }
    }

    /// Route a batch to the inserter.
    #[instrument(skip_all, fields(project_id))]
    async fn route_batch(&self, msg: IngestMsg, request: RequestKey) -> Result<(), Status> {
        let project_id = msg.project_id().to_string();
        if let Err(e) = self.router.send(msg, Some(request)).await {
            tracing::error!(project_id, "ingest router error: {e:?}");
            return Err(router_error_grpc_status(&e));
        }
        Ok(())
    }

    fn clone_inner(&self) -> Self {
        Self {
            router: Arc::clone(&self.router),
            auth_mode: self.auth_mode.clone(),
            max_body_bytes: self.max_body_bytes,
        }
    }

    pub(crate) fn trace_service(&self) -> TraceServiceServer<Self> {
        TraceServiceServer::new(self.clone_inner())
            .max_decoding_message_size(self.max_body_bytes)
            .accept_compressed(CompressionEncoding::Gzip)
            .accept_compressed(CompressionEncoding::Zstd)
    }

    pub(crate) fn logs_service(&self) -> LogsServiceServer<Self> {
        LogsServiceServer::new(self.clone_inner())
            .max_decoding_message_size(self.max_body_bytes)
            .accept_compressed(CompressionEncoding::Gzip)
            .accept_compressed(CompressionEncoding::Zstd)
    }

    pub(crate) fn metrics_service(&self) -> MetricsServiceServer<Self> {
        MetricsServiceServer::new(self.clone_inner())
            .max_decoding_message_size(self.max_body_bytes)
            .accept_compressed(CompressionEncoding::Gzip)
            .accept_compressed(CompressionEncoding::Zstd)
    }

    pub(crate) fn profiles_service(&self) -> ProfilesServiceServer<Self> {
        ProfilesServiceServer::new(self.clone_inner())
            .max_decoding_message_size(self.max_body_bytes)
            .accept_compressed(CompressionEncoding::Gzip)
            .accept_compressed(CompressionEncoding::Zstd)
    }
}

/// Extract project_id from gRPC metadata.
/// Uses the explicit AuthMode — Open mode skips auth, JWT mode validates Bearer or AgentAuth.
pub async fn extract_project_id_grpc(
    auth_mode: &crate::auth::AuthMode,
    metadata: &tonic::metadata::MetadataMap,
) -> Result<String, Status> {
    match auth_mode {
        crate::auth::AuthMode::Open => Ok("default".to_string()),
        crate::auth::AuthMode::Jwt { .. } => {
            let authorization = metadata
                .get("authorization")
                .ok_or_else(|| Status::unauthenticated("Missing Authorization metadata"))?
                .to_str()
                .map_err(|_| Status::unauthenticated("Invalid Authorization encoding"))?;
            let credential =
                crate::auth::parse_api_credential(authorization).map_err(|error| match error {
                    crate::auth::CredentialParseError::MissingScheme
                    | crate::auth::CredentialParseError::UnsupportedScheme => {
                        Status::unauthenticated("Expected Bearer or AgentAuth credential")
                    }
                    crate::auth::CredentialParseError::InvalidToken => {
                        Status::unauthenticated("Invalid Authorization metadata")
                    }
                })?;

            auth_mode
                .authenticate(
                    &credential.token,
                    crate::auth::TELEMETRY_INGEST_SCOPE,
                    credential.scheme,
                )
                .await
                .map(|context| context.tenant_id.as_ref().to_owned())
                .map_err(|error| {
                    let failure = IngestAuthFailure::from(error);
                    Status::new(failure.code, failure.message)
                })
        }
    }
}

/// Detect InputFormat from Content-Type header.
/// OTLP/HTTP spec: application/x-protobuf (default) or application/json.
fn detect_format(headers: &axum::http::HeaderMap) -> InputFormat {
    headers
        .typed_get::<headers::ContentType>()
        .map(|ct| {
            let mime: mime::Mime = ct.into();
            if mime.type_() == mime::APPLICATION && mime.subtype() == mime::JSON {
                InputFormat::Json
            } else {
                InputFormat::Protobuf
            }
        })
        .unwrap_or_else(|| {
            tracing::debug!("no Content-Type header, assuming OTLP protobuf (OTLP/HTTP default)");
            InputFormat::Protobuf
        })
}

/// Run a CPU-bound transform on the Tokio blocking pool.
/// Payload errors retain their status; only blocking-task failure is internal.
async fn spawn_transform<T>(
    workloads: crate::workload::WorkloadBudget,
    name: &'static str,
    f: impl FnOnce() -> Result<T, Status> + Send + 'static,
) -> Result<T, Status>
where
    T: Send + 'static,
{
    let permit = workloads
        .try_acquire(crate::workload::WorkloadClass::Transform)
        .map_err(|error| Status::resource_exhausted(error.to_string()))?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        f()
    })
    .await
    .map_err(|e| status_internal(format!("{name} task panicked: {e}")))?
}

fn warn_clamped_spans(project_id: &str, clamped_spans: usize) {
    if clamped_spans > 0 {
        tracing::warn!(
            project_id,
            clamped_spans,
            "otlp traces: spans ended before they started; stored with duration 0"
        );
    }
}

/// An OTLP warning: nothing was rejected, but the exporter learns that some
/// spans were stored with their end moved to their start.
fn clamped_spans_warning(clamped_spans: usize) -> Option<ExportTracePartialSuccess> {
    (clamped_spans > 0).then(|| ExportTracePartialSuccess {
        rejected_spans: 0,
        error_message: format!(
            "{clamped_spans} spans ended before they started; stored with duration 0"
        ),
    })
}

fn metric_batches_have_data(batches: &MetricBatches) -> bool {
    [
        &batches.gauge,
        &batches.sum,
        &batches.histogram,
        &batches.exp_histogram,
    ]
    .into_iter()
    .any(|batch| batch.as_ref().is_some_and(|b| b.num_rows() > 0))
}

/// The exact count of skipped data points and why, so the exporter learns what
/// was lost while the valid points in the same request are stored.
fn metric_partial_success(
    project_id: &str,
    skipped: &sigiro_segments::SkippedMetrics,
) -> Option<ExportMetricsPartialSuccess> {
    let rejected = skipped.total();
    if rejected == 0 {
        return None;
    }
    let error_message = skipped.message();
    tracing::warn!(
        project_id,
        rejected,
        error_message,
        "otlp metrics: skipped data points"
    );
    Some(ExportMetricsPartialSuccess {
        rejected_data_points: rejected as i64,
        error_message,
    })
}

/// Transform raw bytes into Arrow RecordBatch on the tokio blocking pool.
/// Supports both protobuf and JSON input based on Content-Type header.
#[instrument(skip_all, fields(endpoint = "/v1/traces"))]
async fn transform_traces(
    workloads: crate::workload::WorkloadBudget,
    bytes: Bytes,
    fmt: InputFormat,
) -> Result<SplitTraces, Status> {
    spawn_transform(workloads, "transform traces", move || {
        sigiro_segments::transform_traces_split(&bytes, fmt)
            .map_err(|error| Status::invalid_argument(error.to_string()))
    })
    .await
}

#[instrument(skip_all, fields(endpoint = "/v1/logs"))]
async fn transform_logs(
    workloads: crate::workload::WorkloadBudget,
    bytes: Bytes,
    fmt: InputFormat,
) -> Result<(RecordBatch, u64), Status> {
    spawn_transform(workloads, "transform logs", move || {
        sigiro_segments::transform_logs(&bytes, fmt)
            .map_err(|error| Status::invalid_argument(error.to_string()))
    })
    .await
}

#[instrument(skip_all, fields(endpoint = "/v1/metrics"))]
async fn transform_metrics(
    workloads: crate::workload::WorkloadBudget,
    bytes: Bytes,
    fmt: InputFormat,
) -> Result<MetricBatches, Status> {
    spawn_transform(workloads, "transform metrics", move || {
        sigiro_segments::transform_metrics(&bytes, fmt)
            .map_err(|error| Status::invalid_argument(error.to_string()))
    })
    .await
}

#[tonic::async_trait]
impl TraceService for OtlpGrpcService {
    #[instrument(skip_all, fields(project_id))]
    async fn export(
        &self,
        request: Request<ExportTraceServiceRequest>,
    ) -> Result<Response<ExportTraceServiceResponse>, Status> {
        let project_id = extract_project_id_grpc(&self.auth_mode, request.metadata()).await?;

        let bytes = Bytes::from(request.into_inner().encode_to_vec());
        let request_key = RequestKey::of("traces", &bytes);
        let SplitTraces {
            spans: batch,
            values,
            clamped_spans,
        } = transform_traces(self.router.workloads(), bytes, InputFormat::Protobuf).await?;
        warn_clamped_spans(&project_id, clamped_spans);
        if batch.num_rows() == 0 {
            tracing::warn!(project_id, "export traces: empty batch after transform");
            return Ok(Response::new(ExportTraceServiceResponse {
                partial_success: Some(ExportTracePartialSuccess {
                    rejected_spans: 1,
                    error_message: "empty batch after transform".to_string(),
                }),
            }));
        }
        self.route_batch(
            IngestMsg::Traces {
                project_id,
                batch,
                values,
            },
            request_key,
        )
        .await?;
        Ok(Response::new(ExportTraceServiceResponse {
            partial_success: clamped_spans_warning(clamped_spans),
        }))
    }
}

#[tonic::async_trait]
impl LogsService for OtlpGrpcService {
    #[instrument(skip_all, fields(project_id))]
    async fn export(
        &self,
        request: Request<ExportLogsServiceRequest>,
    ) -> Result<Response<ExportLogsServiceResponse>, Status> {
        let project_id = extract_project_id_grpc(&self.auth_mode, request.metadata()).await?;
        let bytes = Bytes::from(request.into_inner().encode_to_vec());
        let request_key = RequestKey::of("logs", &bytes);
        let (batch, rejected) =
            transform_logs(self.router.workloads(), bytes, InputFormat::Protobuf).await?;
        if batch.num_rows() == 0 {
            tracing::warn!(
                project_id,
                rejected,
                "export logs: empty batch after transform"
            );
            return Ok(Response::new(ExportLogsServiceResponse {
                partial_success: Some(ExportLogsPartialSuccess {
                    rejected_log_records: rejected.max(1) as i64,
                    error_message: "no usable log records after transform".to_string(),
                }),
            }));
        }
        if rejected > 0 {
            tracing::warn!(
                project_id,
                rejected,
                "export logs: skipped unusable records"
            );
        }
        self.route_batch(IngestMsg::Logs { project_id, batch }, request_key)
            .await?;
        let partial_success = (rejected > 0).then(|| ExportLogsPartialSuccess {
            rejected_log_records: rejected as i64,
            error_message:
                "some log records had an invalid trace_id, span_id or timestamp and were skipped"
                    .to_string(),
        });
        Ok(Response::new(ExportLogsServiceResponse { partial_success }))
    }
}

#[tonic::async_trait]
impl MetricsService for OtlpGrpcService {
    #[instrument(skip_all, fields(project_id))]
    async fn export(
        &self,
        request: Request<ExportMetricsServiceRequest>,
    ) -> Result<Response<ExportMetricsServiceResponse>, Status> {
        let project_id = extract_project_id_grpc(&self.auth_mode, request.metadata()).await?;
        let bytes = Bytes::from(request.into_inner().encode_to_vec());
        let request_key = RequestKey::of("metrics", &bytes);
        let batches =
            transform_metrics(self.router.workloads(), bytes, InputFormat::Protobuf).await?;
        let partial_success = metric_partial_success(&project_id, &batches.skipped);
        if metric_batches_have_data(&batches) {
            self.route_batch(
                IngestMsg::Metrics {
                    project_id,
                    batches,
                },
                request_key,
            )
            .await?;
        }
        Ok(Response::new(ExportMetricsServiceResponse {
            partial_success,
        }))
    }
}

#[tonic::async_trait]
impl ProfilesService for OtlpGrpcService {
    #[instrument(skip_all, fields(project_id))]
    async fn export(
        &self,
        request: Request<ExportProfilesServiceRequest>,
    ) -> Result<Response<ExportProfilesServiceResponse>, Status> {
        let project_id = extract_project_id_grpc(&self.auth_mode, request.metadata()).await?;
        let bytes = request.into_inner().encode_to_vec();
        let request_key = RequestKey::of("profiles", &bytes);
        let batch = spawn_transform(self.router.workloads(), "transform profiles", move || {
            sigiro_segments::transform_otlp_profiles(&bytes).map_err(decode_status)
        })
        .await?;
        if batch.num_rows() == 0 {
            tracing::warn!(project_id, "export profiles: empty batch after transform");
            return Ok(Response::new(ExportProfilesServiceResponse {
                partial_success: Some(ExportProfilesPartialSuccess {
                    rejected_profiles: 1,
                    error_message: "empty batch after transform".to_string(),
                }),
            }));
        }
        self.route_batch(IngestMsg::Profiles { project_id, batch }, request_key)
            .await?;
        Ok(Response::new(ExportProfilesServiceResponse {
            partial_success: None,
        }))
    }
}

pub(crate) struct OtlpHttpState {
    router: Arc<MsgRouter>,
    auth_mode: crate::auth::AuthMode,
}

/// `max_body_bytes` is `SIGIRO_MAX_INGEST_BODY_BYTES` (see
/// `crate::config::max_ingest_body_bytes`), resolved once by the caller.
/// `DefaultBodyLimit` only marks the request (an extension flag consulted by
/// the `Bytes` extractor each handler uses); the actual cap is enforced when
/// that extractor collects the body, which happens *after*
/// `RequestDecompressionLayer` (applied by the caller around this whole
/// router — see `run_servers`) has already un-gzipped it. So this bounds the
/// DECOMPRESSED size regardless of which layer is nested outside the other —
/// closing the gzip-bomb hole, not just capping wire size.
pub fn otlp_http_router(
    router: Arc<MsgRouter>,
    auth_mode: crate::auth::AuthMode,
    max_body_bytes: usize,
) -> Router {
    let rate_limit = auth_mode.requires_auth();
    let state = Arc::new(OtlpHttpState { router, auth_mode });
    let app = Router::new()
        .route("/v1/traces", post(otlp_http_traces))
        .route("/v1/logs", post(otlp_http_logs))
        .route("/v1/metrics", post(otlp_http_metrics))
        .route("/v1development/profiles", post(otlp_http_profiles))
        .layer(axum::extract::DefaultBodyLimit::max(max_body_bytes))
        .layer(axum::middleware::map_response(retry_after_on_unavailable))
        .with_state(state);

    if rate_limit {
        let governor = GovernorConfigBuilder::default()
            .key_extractor(crate::server::SourceRateLimitKeyExtractor)
            .per_millisecond(20)
            .burst_size(100)
            .finish()
            .expect("valid OTLP/HTTP source governor config");
        app.layer(
            GovernorLayer::new(governor).error_handler(crate::server::rate_limit_error_response),
        )
    } else {
        app
    }
}

/// Extract project_id from HTTP Authorization header.
/// Uses the explicit AuthMode — Open mode skips auth, JWT mode validates Bearer or AgentAuth.
pub(crate) async fn extract_project_id_http(
    auth_mode: &crate::auth::AuthMode,
    headers: &axum::http::HeaderMap,
) -> Result<String, IngestAuthFailure> {
    match auth_mode {
        crate::auth::AuthMode::Open => Ok("default".to_string()),
        crate::auth::AuthMode::Jwt { .. } => {
            let value = headers
                .get(axum::http::header::AUTHORIZATION)
                .ok_or_else(|| {
                    tracing::warn!("OTLP HTTP: missing Authorization header");
                    IngestAuthFailure::unauthenticated(MISSING_AUTHORIZATION)
                })?
                .to_str()
                .map_err(|_| IngestAuthFailure::unauthenticated(MALFORMED_AUTHORIZATION))?;
            let credential = crate::auth::parse_api_credential(value).map_err(|_| {
                tracing::warn!("OTLP HTTP: malformed Authorization header");
                IngestAuthFailure::unauthenticated(MALFORMED_AUTHORIZATION)
            })?;

            auth_mode
                .authenticate(
                    &credential.token,
                    crate::auth::TELEMETRY_INGEST_SCOPE,
                    credential.scheme,
                )
                .await
                .map(|context| context.tenant_id.as_ref().to_owned())
                .map_err(|error| {
                    tracing::warn!("OTLP HTTP: authentication failed: {error}");
                    IngestAuthFailure::from(error)
                })
        }
    }
}

const MISSING_AUTHORIZATION: &str = "Missing Authorization header. Send `Authorization: Bearer <ingest key>`; create a key with `sigiro ingest-keys create`.";
const MALFORMED_AUTHORIZATION: &str = "Malformed Authorization header. Expected `Authorization: Bearer <ingest key or access token>`.";

/// Why an ingest request was not authenticated, in a form the sender can log.
///
/// A bare 401 left a service's exporter logging "401" with nothing to act on,
/// and the most common cause, a 15-minute token that has expired, looked the
/// same as a typo.
#[derive(Debug)]
pub(crate) struct IngestAuthFailure {
    pub(crate) status: StatusCode,
    pub(crate) code: tonic::Code,
    pub(crate) message: String,
}

impl IngestAuthFailure {
    fn unauthenticated(message: &str) -> Self {
        Self {
            status: StatusCode::UNAUTHORIZED,
            code: tonic::Code::Unauthenticated,
            message: message.to_owned(),
        }
    }

    /// OTLP/HTTP failure response: a `google.rpc.Status` in the request's own
    /// encoding, which SDKs decode and log, so a JSON request reads
    /// `{"code":16,"message":"…"}`.
    pub(crate) fn otlp_response(&self, format: InputFormat) -> AxumResponse {
        metrics_http_error_response(format, self.status, self.code, &self.message)
    }
}

impl From<crate::auth::AuthError> for IngestAuthFailure {
    fn from(error: crate::auth::AuthError) -> Self {
        let status = error.status();
        let code = match status {
            StatusCode::FORBIDDEN => tonic::Code::PermissionDenied,
            StatusCode::SERVICE_UNAVAILABLE => tonic::Code::Unavailable,
            _ => tonic::Code::Unauthenticated,
        };
        Self {
            status,
            code,
            message: error.reason(),
        }
    }
}

/// How long a sender should wait before retrying a 503. A 503 means the
/// project's writer is behind or a commit failed; neither lasts long, and the
/// request was not stored, so retrying it soon is safe.
const UNAVAILABLE_RETRY_AFTER_SECS: &str = "1";

/// HTTP status for a router rejection. Only a full disk is 507: a full queue,
/// a failed commit or a stopped writer is a temporary server-side condition
/// (503, retryable per OTLP), and a full admission budget is backpressure (429).
fn router_error_http_status(error: &RouterError) -> StatusCode {
    match error {
        RouterError::DiskCapacityExceeded => StatusCode::INSUFFICIENT_STORAGE,
        RouterError::QueueFull { .. }
        | RouterError::CommitFailed { .. }
        | RouterError::CommitTimedOut { .. }
        | RouterError::WriterStopped { .. } => StatusCode::SERVICE_UNAVAILABLE,
        RouterError::Admission(_) => StatusCode::TOO_MANY_REQUESTS,
        RouterError::ConnectionFailed { .. } => StatusCode::INTERNAL_SERVER_ERROR,
    }
}

/// gRPC status for a router rejection; `UNAVAILABLE` is the retryable OTLP
/// code for a temporary outage, `RESOURCE_EXHAUSTED` is for capacity.
fn router_error_grpc_status(error: &RouterError) -> Status {
    match error {
        RouterError::DiskCapacityExceeded => Status::resource_exhausted("disk capacity exceeded"),
        RouterError::QueueFull { .. }
        | RouterError::CommitFailed { .. }
        | RouterError::CommitTimedOut { .. }
        | RouterError::WriterStopped { .. } => Status::unavailable(error.to_string()),
        RouterError::Admission(_) => Status::resource_exhausted(error.to_string()),
        RouterError::ConnectionFailed { .. } => Status::internal("ingest failed"),
    }
}

/// gRPC code carried in an OTLP/HTTP error body for a given HTTP status.
fn http_status_grpc_code(status: StatusCode) -> tonic::Code {
    match status {
        StatusCode::SERVICE_UNAVAILABLE => tonic::Code::Unavailable,
        StatusCode::TOO_MANY_REQUESTS | StatusCode::INSUFFICIENT_STORAGE => {
            tonic::Code::ResourceExhausted
        }
        _ => tonic::Code::Internal,
    }
}

/// OTLP/HTTP senders honour `Retry-After` on 429 and 503 (OTLP spec,
/// "Retryable Response Codes").
async fn retry_after_on_unavailable(mut response: AxumResponse) -> AxumResponse {
    let retry_after = match response.status() {
        StatusCode::SERVICE_UNAVAILABLE => UNAVAILABLE_RETRY_AFTER_SECS,
        StatusCode::TOO_MANY_REQUESTS => "1",
        _ => return response,
    };
    response
        .headers_mut()
        .entry(axum::http::header::RETRY_AFTER)
        .or_insert(axum::http::HeaderValue::from_static(retry_after));
    response
}

/// Common helper: send ingest message; 200 on success, else the rejection's status.
async fn route_ingest_msg(
    state: &OtlpHttpState,
    msg: IngestMsg,
    request: RequestKey,
) -> StatusCode {
    let project_id = msg.project_id().to_string();
    if let Err(e) = state.router.send(msg, Some(request)).await {
        tracing::error!(project_id, "ingest router error: {e:?}");
        return router_error_http_status(&e);
    }
    StatusCode::OK
}

fn decode_status(error: sigiro_segments::DecodeError) -> Status {
    match error {
        sigiro_segments::DecodeError::TooLarge(detail) => Status::resource_exhausted(detail),
        sigiro_segments::DecodeError::Arrow(error) => {
            Status::internal(format!("arrow error: {error}"))
        }
        other => Status::invalid_argument(other.to_string()),
    }
}

fn transform_http_status(status: &Status) -> StatusCode {
    match status.code() {
        tonic::Code::InvalidArgument => StatusCode::BAD_REQUEST,
        tonic::Code::ResourceExhausted => StatusCode::TOO_MANY_REQUESTS,
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    }
}

fn metrics_http_response(
    format: InputFormat,
    status: StatusCode,
    partial_success: Option<ExportMetricsPartialSuccess>,
) -> AxumResponse {
    let response = ExportMetricsServiceResponse { partial_success };
    let (content_type, body) = match format {
        InputFormat::Json => {
            let body = match &response.partial_success {
                Some(partial) => serde_json::to_vec(&serde_json::json!({
                    "partialSuccess": {
                        "rejectedDataPoints": partial.rejected_data_points.to_string(),
                        "errorMessage": partial.error_message,
                    }
                }))
                .expect("OTLP metrics response must serialize"),
                None => b"{}".to_vec(),
            };
            ("application/json", body)
        }
        InputFormat::Protobuf => ("application/x-protobuf", response.encode_to_vec()),
    };
    (status, [(CONTENT_TYPE, content_type)], body).into_response()
}

fn metrics_http_error_response(
    format: InputFormat,
    status: StatusCode,
    code: tonic::Code,
    message: &str,
) -> AxumResponse {
    let code = code as i32;
    let (content_type, body) = match format {
        InputFormat::Json => (
            "application/json",
            serde_json::to_vec(&serde_json::json!({
                "code": code,
                "message": message,
            }))
            .expect("OTLP error response must serialize"),
        ),
        InputFormat::Protobuf => (
            "application/x-protobuf",
            tonic_types::pb::Status {
                code,
                message: message.to_string(),
                details: Vec::new(),
            }
            .encode_to_vec(),
        ),
    };
    (status, [(CONTENT_TYPE, content_type)], body).into_response()
}

#[instrument(skip_all, fields(endpoint = "/v1/traces"))]
async fn otlp_http_traces(
    State(state): State<Arc<OtlpHttpState>>,
    headers: axum::http::HeaderMap,
    body: Bytes,
) -> AxumResponse {
    let project_id = match extract_project_id_http(&state.auth_mode, &headers).await {
        Ok(id) => id,
        Err(failure) => return failure.otlp_response(detect_format(&headers)),
    };
    ingest_traces(&state, project_id, &headers, body)
        .await
        .into_response()
}

async fn ingest_traces(
    state: &OtlpHttpState,
    project_id: String,
    headers: &axum::http::HeaderMap,
    body: Bytes,
) -> StatusCode {
    let fmt = detect_format(headers);
    let request_key = RequestKey::of("traces", &body);
    let SplitTraces {
        spans: batch,
        values,
        clamped_spans,
    } = match transform_traces(state.router.workloads(), body, fmt).await {
        Ok(b) => b,
        Err(e) => {
            tracing::error!("failed to transform traces: {e}");
            return transform_http_status(&e);
        }
    };
    warn_clamped_spans(&project_id, clamped_spans);

    if batch.num_rows() == 0 {
        return StatusCode::OK;
    }
    route_ingest_msg(
        state,
        IngestMsg::Traces {
            project_id,
            batch,
            values,
        },
        request_key,
    )
    .await
}

/// Store one OTLP/JSON trace export that sigiro produced itself (agent
/// session logs, `crate::agent_logs`). It takes the same path as an OTLP/HTTP
/// request, including the request-key deduplication of resends.
pub(crate) async fn ingest_trace_json(
    router: &MsgRouter,
    project_id: &str,
    body: Bytes,
) -> anyhow::Result<usize> {
    let request_key = RequestKey::of("traces", &body);
    let SplitTraces {
        spans: batch,
        values,
        clamped_spans,
    } = transform_traces(router.workloads(), body, InputFormat::Json)
        .await
        .map_err(|status| anyhow::anyhow!("invalid trace export: {}", status.message()))?;
    warn_clamped_spans(project_id, clamped_spans);
    let rows = batch.num_rows();
    if rows == 0 {
        return Ok(0);
    }
    router
        .send(
            IngestMsg::Traces {
                project_id: project_id.to_string(),
                batch,
                values,
            },
            Some(request_key),
        )
        .await
        .map_err(|error| anyhow::anyhow!("failed to store agent runs: {error}"))?;
    Ok(rows)
}

/// Store one OTLP protobuf metrics export that sigiro produced itself (host
/// metrics, `crate::host_metrics`), on the same path as an OTLP/HTTP request.
pub(crate) async fn ingest_metrics_proto(
    router: &MsgRouter,
    project_id: &str,
    body: Bytes,
) -> anyhow::Result<()> {
    let request_key = RequestKey::of("metrics", &body);
    let batches = transform_metrics(router.workloads(), body, InputFormat::Protobuf)
        .await
        .map_err(|status| anyhow::anyhow!("invalid metrics export: {}", status.message()))?;
    if let Some(skipped) = metric_partial_success(project_id, &batches.skipped) {
        anyhow::bail!("metrics export rejected points: {}", skipped.error_message);
    }
    if !metric_batches_have_data(&batches) {
        return Ok(());
    }
    router
        .send(
            IngestMsg::Metrics {
                project_id: project_id.to_string(),
                batches,
            },
            Some(request_key),
        )
        .await
        .map_err(|error| anyhow::anyhow!("failed to store metrics: {error}"))
}

/// Store one OTLP protobuf logs export that sigiro produced itself (launchd
/// job changes, `crate::host_metrics`), on the same path as an OTLP/HTTP
/// request.
pub(crate) async fn ingest_logs_proto(
    router: &MsgRouter,
    project_id: &str,
    body: Bytes,
) -> anyhow::Result<()> {
    let request_key = RequestKey::of("logs", &body);
    let (batch, _rejected) = transform_logs(router.workloads(), body, InputFormat::Protobuf)
        .await
        .map_err(|status| anyhow::anyhow!("invalid logs export: {}", status.message()))?;
    if batch.num_rows() == 0 {
        return Ok(());
    }
    router
        .send(
            IngestMsg::Logs {
                project_id: project_id.to_string(),
                batch,
            },
            Some(request_key),
        )
        .await
        .map_err(|error| anyhow::anyhow!("failed to store logs: {error}"))
}

#[instrument(skip_all, fields(endpoint = "/v1/logs"))]
async fn otlp_http_logs(
    State(state): State<Arc<OtlpHttpState>>,
    headers: axum::http::HeaderMap,
    body: Bytes,
) -> AxumResponse {
    let project_id = match extract_project_id_http(&state.auth_mode, &headers).await {
        Ok(id) => id,
        Err(failure) => return failure.otlp_response(detect_format(&headers)),
    };
    ingest_logs(&state, project_id, &headers, body)
        .await
        .into_response()
}

async fn ingest_logs(
    state: &OtlpHttpState,
    project_id: String,
    headers: &axum::http::HeaderMap,
    body: Bytes,
) -> StatusCode {
    let fmt = detect_format(headers);
    let request_key = RequestKey::of("logs", &body);
    let (batch, rejected) = match transform_logs(state.router.workloads(), body, fmt).await {
        Ok(b) => b,
        Err(e) => {
            tracing::error!("failed to transform logs: {e}");
            return transform_http_status(&e);
        }
    };

    if rejected > 0 {
        tracing::warn!(project_id, rejected, "otlp logs: skipped unusable records");
    }

    if batch.num_rows() == 0 {
        return StatusCode::OK;
    }
    route_ingest_msg(state, IngestMsg::Logs { project_id, batch }, request_key).await
}

#[instrument(skip_all, fields(endpoint = "/v1/metrics"))]
async fn otlp_http_metrics(
    State(state): State<Arc<OtlpHttpState>>,
    headers: axum::http::HeaderMap,
    body: Bytes,
) -> AxumResponse {
    let fmt = detect_format(&headers);
    let project_id = match extract_project_id_http(&state.auth_mode, &headers).await {
        Ok(id) => id,
        Err(failure) => return failure.otlp_response(fmt),
    };
    let request_key = RequestKey::of("metrics", &body);
    let batches = match transform_metrics(state.router.workloads(), body, fmt).await {
        Ok(b) => b,
        Err(e) => {
            tracing::error!("failed to transform metrics: {e}");
            return metrics_http_error_response(
                fmt,
                transform_http_status(&e),
                e.code(),
                e.message(),
            );
        }
    };
    let partial_success = metric_partial_success(&project_id, &batches.skipped);
    if !metric_batches_have_data(&batches) {
        return metrics_http_response(fmt, StatusCode::OK, partial_success);
    }
    let status = route_ingest_msg(
        &state,
        IngestMsg::Metrics {
            project_id,
            batches,
        },
        request_key,
    )
    .await;
    if status != StatusCode::OK {
        let code = http_status_grpc_code(status);
        return metrics_http_error_response(fmt, status, code, "failed to ingest metrics");
    }
    metrics_http_response(fmt, status, partial_success)
}

#[instrument(skip_all, fields(endpoint = "/v1development/profiles"))]
async fn otlp_http_profiles(
    State(state): State<Arc<OtlpHttpState>>,
    headers: axum::http::HeaderMap,
    body: Bytes,
) -> AxumResponse {
    let project_id = match extract_project_id_http(&state.auth_mode, &headers).await {
        Ok(id) => id,
        Err(failure) => return failure.otlp_response(detect_format(&headers)),
    };
    ingest_profiles(&state, project_id, body)
        .await
        .into_response()
}

async fn ingest_profiles(state: &OtlpHttpState, project_id: String, body: Bytes) -> StatusCode {
    let request_key = RequestKey::of("profiles", &body);
    let batch = match spawn_transform(state.router.workloads(), "transform profiles", move || {
        sigiro_segments::transform_otlp_profiles(&body).map_err(decode_status)
    })
    .await
    {
        Ok(batch) => batch,
        Err(error) => {
            tracing::error!("failed to transform profiles: {error}");
            return transform_http_status(&error);
        }
    };
    if batch.num_rows() == 0 {
        tracing::warn!(
            project_id,
            "batch empty after transform — profile data lost"
        );
        return StatusCode::BAD_REQUEST;
    }
    route_ingest_msg(
        state,
        IngestMsg::Profiles { project_id, batch },
        request_key,
    )
    .await
}

#[cfg(test)]
mod ingest_auth_reason_tests {
    use super::*;
    use crate::auth::test_support::{jwt_mode, user_token};
    use axum::http::{HeaderMap, HeaderValue, header::AUTHORIZATION};

    fn bearer(token: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(
            AUTHORIZATION,
            HeaderValue::from_str(&format!("Bearer {token}")).unwrap(),
        );
        headers
    }

    async fn json_body(response: AxumResponse) -> (StatusCode, serde_json::Value) {
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), 1 << 16)
            .await
            .unwrap();
        (status, serde_json::from_slice(&bytes).unwrap())
    }

    #[tokio::test]
    async fn every_401_says_why() {
        let (mode, keys) = jwt_mode();
        let acme = crate::types::TenantId::try_new("acme".to_owned()).unwrap();
        let created = keys.create(&acme, "svc", "user-1").await.unwrap();

        assert_eq!(
            extract_project_id_http(&mode, &bearer(&created.key))
                .await
                .unwrap(),
            "acme"
        );

        let cases = [
            (HeaderMap::new(), "Missing Authorization header"),
            (
                bearer(&user_token("acme", "telemetry:ingest", -300)),
                "expired",
            ),
            (bearer("sigiro_abc_def"), "not valid"),
            (bearer("garbage"), "could not be verified"),
        ];
        for (headers, expected) in cases {
            let failure = extract_project_id_http(&mode, &headers).await.unwrap_err();
            let (status, body) = json_body(failure.otlp_response(InputFormat::Json)).await;
            assert_eq!(status, StatusCode::UNAUTHORIZED, "{expected}");
            assert_eq!(body["code"], 16, "{expected}");
            assert!(
                body["message"].as_str().unwrap().contains(expected),
                "{body} lacks {expected}"
            );
        }

        keys.revoke(&acme, &created.info.id).await.unwrap();
        let failure = extract_project_id_http(&mode, &bearer(&created.key))
            .await
            .unwrap_err();
        let (status, body) = json_body(failure.otlp_response(InputFormat::Json)).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert!(body["message"].as_str().unwrap().contains("revoked"));

        let response = failure.otlp_response(InputFormat::Protobuf);
        let bytes = axum::body::to_bytes(response.into_body(), 1 << 16)
            .await
            .unwrap();
        let status = tonic_types::pb::Status::decode(bytes).unwrap();
        assert_eq!(status.code, tonic::Code::Unauthenticated as i32);
        assert!(status.message.contains("revoked"));
    }
}

#[cfg(test)]
mod router_error_status_tests {
    use super::*;
    use axum::http::header::RETRY_AFTER;

    fn queue_full() -> RouterError {
        RouterError::QueueFull {
            project_id: "default".to_owned(),
        }
    }

    fn admission() -> RouterError {
        RouterError::Admission(crate::workload::AdmissionError {
            workload: crate::workload::WorkloadClass::Query,
            scope: crate::workload::AdmissionScope::Process,
            capacity: 1,
        })
    }

    #[test]
    fn only_a_full_disk_is_insufficient_storage() {
        let cases = [
            (
                RouterError::DiskCapacityExceeded,
                StatusCode::INSUFFICIENT_STORAGE,
                tonic::Code::ResourceExhausted,
            ),
            (
                queue_full(),
                StatusCode::SERVICE_UNAVAILABLE,
                tonic::Code::Unavailable,
            ),
            (
                admission(),
                StatusCode::TOO_MANY_REQUESTS,
                tonic::Code::ResourceExhausted,
            ),
        ];
        for (error, http, grpc) in cases {
            assert_eq!(router_error_http_status(&error), http, "{error}");
            assert_eq!(router_error_grpc_status(&error).code(), grpc, "{error}");
            assert_eq!(http_status_grpc_code(http), grpc, "{error}");
        }
    }

    #[test]
    fn unavailable_grpc_status_says_why() {
        let status = router_error_grpc_status(&queue_full());
        assert!(
            status
                .message()
                .contains("queue for project default is full")
        );
    }

    #[tokio::test]
    async fn retryable_rejections_tell_the_sender_when_to_retry() {
        let unavailable =
            retry_after_on_unavailable(StatusCode::SERVICE_UNAVAILABLE.into_response()).await;
        assert_eq!(unavailable.headers().get(RETRY_AFTER).unwrap(), "1");
        let busy = retry_after_on_unavailable(StatusCode::TOO_MANY_REQUESTS.into_response()).await;
        assert_eq!(busy.headers().get(RETRY_AFTER).unwrap(), "1");
        for status in [StatusCode::OK, StatusCode::INSUFFICIENT_STORAGE] {
            let response = retry_after_on_unavailable(status.into_response()).await;
            assert!(response.headers().get(RETRY_AFTER).is_none(), "{status}");
        }
    }
}

#[cfg(test)]
mod metric_partial_success_tests {
    use super::*;

    /// A gauge point, a summary point and a NaN gauge point in one OTLP/JSON
    /// request, as a mixed SDK export sends them.
    fn mixed_request() -> Vec<u8> {
        serde_json::to_vec(&serde_json::json!({"resourceMetrics": [{
            "resource": {"attributes": [
                {"key": "service.name", "value": {"stringValue": "checkout"}}
            ]},
            "scopeMetrics": [{"metrics": [
                {"name": "kept", "gauge": {"dataPoints": [
                    {"timeUnixNano": "1700000000000000000", "asDouble": 1.0}
                ]}},
                {"name": "summary", "summary": {"dataPoints": [
                    {"timeUnixNano": "1700000000000000000", "count": "1", "sum": 1.0}
                ]}},
                {"name": "nan", "gauge": {"dataPoints": [
                    {"timeUnixNano": "1700000000000000000", "asDouble": "NaN"}
                ]}}
            ]}]
        }]}))
        .unwrap()
    }

    /// #111: the valid points are stored and the exporter is told exactly how
    /// many were skipped and why, over JSON as over protobuf and gRPC.
    #[tokio::test]
    async fn skipped_points_are_reported_exactly_while_valid_points_are_kept() {
        let batches = sigiro_segments::transform_metrics(&mixed_request(), InputFormat::Json)
            .expect("a mixed request decodes");
        assert!(metric_batches_have_data(&batches));
        assert_eq!(batches.gauge.as_ref().unwrap().num_rows(), 1);

        let partial = metric_partial_success("default", &batches.skipped).unwrap();
        assert_eq!(partial.rejected_data_points, 2);
        assert!(partial.error_message.contains("1 unsupported summary"));
        assert!(partial.error_message.contains("1 NaN"));

        let response = metrics_http_response(InputFormat::Json, StatusCode::OK, Some(partial));
        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), 1 << 16)
            .await
            .unwrap();
        let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(body["partialSuccess"]["rejectedDataPoints"], "2");
    }

    #[test]
    fn a_request_with_nothing_skipped_reports_full_success() {
        let skipped = sigiro_segments::SkippedMetrics::default();
        assert!(metric_partial_success("default", &skipped).is_none());
    }
}

#[cfg(test)]
mod grpc_compression_tests {
    use super::*;
    use std::io::Write;
    use tonic::codegen::Service;

    /// One gRPC message frame of `message`, gzip-compressed as the
    /// OpenTelemetry Collector's `otlp` exporter sends it by default.
    fn gzip_frame(message: &[u8]) -> Vec<u8> {
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        encoder.write_all(message).unwrap();
        let compressed = encoder.finish().unwrap();
        let mut frame = vec![1];
        frame.extend_from_slice(&u32::try_from(compressed.len()).unwrap().to_be_bytes());
        frame.extend_from_slice(&compressed);
        frame
    }

    /// A gzip-compressed export is decoded and answered, not refused with
    /// `Unimplemented`. An empty request stops before storage, so no project
    /// is written.
    #[tokio::test]
    async fn a_gzip_compressed_export_is_accepted() {
        let dir = tempfile::tempdir().unwrap();
        let data = camino::Utf8PathBuf::from_path_buf(dir.path().to_path_buf()).unwrap();
        let pool = Arc::new(crate::pool::ProjectPool::new(
            data,
            8,
            crate::storage::StorageMode::local(),
        ));
        let router = Arc::new(
            MsgRouter::new(pool, crate::disk_gate::DiskCapacityState::disabled()).unwrap(),
        );
        let service = OtlpGrpcService::new(router, crate::auth::AuthMode::Open, 1 << 20);
        let body = gzip_frame(&ExportProfilesServiceRequest::default().encode_to_vec());
        let request = axum::http::Request::post(
            "/opentelemetry.proto.collector.profiles.v1development.ProfilesService/Export",
        )
        .header("content-type", "application/grpc")
        .header("grpc-encoding", "gzip")
        .header("te", "trailers")
        .body(tonic::body::Body::new(axum::body::Body::from(body)))
        .unwrap();
        let response = service.profiles_service().call(request).await.unwrap();
        let status = response
            .headers()
            .get("grpc-status")
            .map(|v| v.to_str().unwrap().to_string());
        let message = response
            .headers()
            .get("grpc-message")
            .map(|v| v.to_str().unwrap().to_string());
        assert_eq!(status, None, "refused: {message:?}");
    }
}
