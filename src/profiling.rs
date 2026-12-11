//! Self-profiling over OTLP, with [otelprofile](https://github.com/akshatagarwl/otelprofile-rs).
//!
//! With `SIGIRO_SELF_PROFILING=true`, sigiro samples its own CPU at 100 Hz
//! and, when jemalloc heap profiling is enabled, its heap, and every 10
//! seconds sends both as OTLP profiles to:
//!
//!   1. `OTEL_EXPORTER_OTLP_PROFILES_ENDPOINT`, used as-is, when set;
//!   2. else `OTEL_EXPORTER_OTLP_ENDPOINT` + `/v1development/profiles`;
//!   3. else this server's own OTLP/HTTP listener on 127.0.0.1.
//!
//! Requests carry `Authorization: Bearer $SIGIRO_OTEL_AUTH_KEY` when that key
//! is set, like the rest of the self-instrumentation (see `src/otel.rs`).
//! Profiles are tagged `service.name=$OTEL_SERVICE_NAME` (default `sigiro`).
//! CPU samples taken inside a traced span link to it.
//!
//! Heap profiles need jemalloc's sampler, which only starts with the process:
//! run with `MALLOC_CONF=prof:true,prof_active:true,lg_prof_sample:19` (on
//! macOS `_RJEM_MALLOC_CONF`). Without it only CPU is sent.

use std::time::Duration;

use anyhow::{Context, Result};
use tracing_attributes::instrument;

/// How often a profile is collected and sent.
const WINDOW: Duration = Duration::from_secs(10);

/// Running self-profiler. Dropping it sends the last window and stops.
pub struct ProfilingHandle {
    _profiler: otelprofile::Profiler,
}

/// Start self-profiling if `SIGIRO_SELF_PROFILING` is enabled. Returns `None`
/// when it is not.
#[instrument(skip_all)]
pub fn start_profiling() -> Result<Option<ProfilingHandle>> {
    let enabled = crate::config::SELF_PROFILING
        .value()
        .map_err(anyhow::Error::from)?;
    if !matches!(enabled.trim(), "true" | "1") {
        return Ok(None);
    }
    let endpoint = own_endpoint(
        &crate::config::OTEL_EXPORTER_OTLP_PROFILES_ENDPOINT
            .value()
            .unwrap_or_default(),
        &crate::config::OTEL_EXPORTER_OTLP_ENDPOINT
            .value()
            .unwrap_or_default(),
        crate::config::OTLP_HTTP_PORT
            .value()
            .map_err(anyhow::Error::from)?,
    );
    let service_name = crate::config::OTEL_SERVICE_NAME
        .value()
        .map_err(anyhow::Error::from)?;
    let auth_key = crate::otel::otel_auth_key_from_env()?;
    let headers = auth_key
        .as_ref()
        .map(|key| {
            (
                "Authorization".to_string(),
                format!("Bearer {}", key.as_ref()),
            )
        })
        .into_iter()
        .collect();
    let heap = heap_profiling_active();

    let profiler = otelprofile::start(otelprofile::Config {
        service_name: service_name.clone(),
        endpoint: endpoint.clone().unwrap_or_default(),
        headers,
        tags: vec![(
            "service.version".to_string(),
            env!("CARGO_PKG_VERSION").into(),
        )],
        profile_types: if heap {
            vec![
                otelprofile::ProfileType::Cpu,
                otelprofile::ProfileType::Heap,
            ]
        } else {
            vec![otelprofile::ProfileType::Cpu]
        },
        interval: WINDOW,
    })
    .context("failed to start self-profiling")?;

    tracing::info!(
        endpoint = endpoint.as_deref().unwrap_or("from OTEL_EXPORTER_OTLP_*"),
        service = %service_name,
        heap,
        auth_configured = auth_key.is_some(),
        "self-profiling enabled"
    );
    if !heap {
        tracing::info!(
            "self-profiling sends CPU only; start with {MALLOC_CONF}=prof:true,prof_active:true,lg_prof_sample:19 to add heap"
        );
    }
    Ok(Some(ProfilingHandle {
        _profiler: profiler,
    }))
}

/// This server's own OTLP/HTTP listener, when neither OTLP endpoint variable
/// names another receiver. otelprofile reads those variables itself.
fn own_endpoint(profiles: &str, base: &str, otlp_http_port: u16) -> Option<String> {
    (profiles.trim().is_empty() && base.trim().is_empty())
        .then(|| format!("http://127.0.0.1:{otlp_http_port}"))
}

/// The variable jemalloc reads its options from: prefixed on macOS, where
/// jemalloc does not replace the system allocator's symbols.
const MALLOC_CONF: &str = if cfg!(target_os = "macos") {
    "_RJEM_MALLOC_CONF"
} else {
    "MALLOC_CONF"
};

/// Whether jemalloc's heap sampler is on (`opt.prof`, from [`MALLOC_CONF`]
/// at process start).
fn heap_profiling_active() -> bool {
    tikv_jemalloc_ctl::profiling::prof::read().unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profiles_go_to_this_server_unless_an_otlp_endpoint_is_set() {
        assert_eq!(own_endpoint(" https://p.example/x ", "", 4318), None);
        assert_eq!(own_endpoint("", "https://o.example/", 4318), None);
        assert_eq!(
            own_endpoint(" ", "", 14318).as_deref(),
            Some("http://127.0.0.1:14318")
        );
    }
}
