//! The machine sigiro runs on, as telemetry, with nothing to set up.
//!
//! `sigiro serve` samples its host once a minute and stores the sample in the
//! `default` project as OpenTelemetry metrics named after the semantic
//! conventions' `system.*` metrics, the names the Collector's hostmetrics
//! receiver uses: CPU utilization and load, memory, swap, each disk, each
//! network interface, the process count and the uptime. Queries then see the
//! host over time beside its traces, logs and profiles.
//!
//! On macOS it also reads the launchd jobs of the user's `gui/<uid>` and
//! `user/<uid>` domains. `launchd.job.count` counts them by state, and each
//! job that starts, stops or restarts between two samples becomes one log
//! record (`event.name` `launchd.job.change`), with its domain, label, pid
//! and last exit status. A job that restarted while the jobs that depend on it
//! kept running shows up as a change on one side and none on the other.
//!
//! Only counters and job labels are stored: no command lines, environments or
//! file contents. `SIGIRO_HOST_METRICS=off` turns it off.

use anyhow::Result;
use axum::body::Bytes;
use opentelemetry_proto::tonic::collector::logs::v1::ExportLogsServiceRequest;
use opentelemetry_proto::tonic::collector::metrics::v1::ExportMetricsServiceRequest;
use opentelemetry_proto::tonic::common::v1::{AnyValue, InstrumentationScope, KeyValue, any_value};
use opentelemetry_proto::tonic::logs::v1::{LogRecord, ResourceLogs, ScopeLogs, SeverityNumber};
use opentelemetry_proto::tonic::metrics::v1::{
    AggregationTemporality, Gauge, Metric, NumberDataPoint, ResourceMetrics, ScopeMetrics, Sum,
    metric, number_data_point,
};
use opentelemetry_proto::tonic::resource::v1::Resource;
use prost::Message;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use sysinfo::{Disks, Networks, ProcessRefreshKind, ProcessesToUpdate, System};

use crate::inserter::MsgRouter;

/// How often the host is sampled.
const INTERVAL: Duration = Duration::from_secs(60);

/// The project the samples are stored in: open mode's only project.
const PROJECT: &str = "default";

/// The `service.name` of every sample, so queries can pick out the host.
const SERVICE_NAME: &str = "sigiro.host";

/// Whether `SIGIRO_HOST_METRICS` leaves the sampler on.
pub fn enabled() -> Result<bool> {
    let value = crate::config::HOST_METRICS
        .value()
        .map_err(anyhow::Error::from)?;
    match value.trim().to_ascii_lowercase().as_str() {
        "on" | "1" | "true" => Ok(true),
        "off" | "0" | "false" => Ok(false),
        other => anyhow::bail!("SIGIRO_HOST_METRICS must be on or off, not {other:?}"),
    }
}

/// Sample the host every [`INTERVAL`] for as long as the server runs.
pub async fn run(router: Arc<MsgRouter>, init_complete: Arc<AtomicBool>) {
    while !init_complete.load(Ordering::Acquire) {
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    tracing::info!(
        "host metrics: sampling this machine every minute (SIGIRO_HOST_METRICS=off turns this off)"
    );
    let mut sampler = match tokio::task::spawn_blocking(Sampler::new).await {
        Ok(sampler) => sampler,
        Err(error) => {
            tracing::error!("host metrics: could not start: {error}");
            return;
        }
    };
    loop {
        tokio::time::sleep(INTERVAL).await;
        let sampled = tokio::task::spawn_blocking(move || {
            let exports = sampler.sample(unix_nanos(SystemTime::now()));
            (sampler, exports)
        })
        .await;
        let (next, (metrics, logs)) = match sampled {
            Ok(sampled) => sampled,
            Err(error) => {
                tracing::error!("host metrics: sampling failed, stopping: {error}");
                return;
            }
        };
        sampler = next;
        let body = Bytes::from(metrics.encode_to_vec());
        if let Err(error) = crate::ingest::ingest_metrics_proto(&router, PROJECT, body).await {
            tracing::warn!("host metrics: {error:#}");
        }
        if let Some(logs) = logs {
            let body = Bytes::from(logs.encode_to_vec());
            if let Err(error) = crate::ingest::ingest_logs_proto(&router, PROJECT, body).await {
                tracing::warn!("host metrics: launchd changes: {error:#}");
            }
        }
    }
}

/// What one sample reads from, kept between samples: CPU utilization is the
/// change since the previous sample, and launchd changes are the difference
/// from the jobs seen then.
struct Sampler {
    system: System,
    disks: Disks,
    networks: Networks,
    resource: Resource,
    boot_nanos: u64,
    /// The jobs of each launchd domain at the previous sample.
    #[cfg(target_os = "macos")]
    jobs: BTreeMap<String, BTreeMap<String, Job>>,
}

impl Sampler {
    fn new() -> Self {
        let mut system = System::new();
        system.refresh_cpu_usage();
        Self {
            system,
            disks: Disks::new_with_refreshed_list(),
            networks: Networks::new_with_refreshed_list(),
            resource: host_resource(),
            boot_nanos: System::boot_time().saturating_mul(1_000_000_000),
            #[cfg(target_os = "macos")]
            jobs: BTreeMap::new(),
        }
    }

    fn sample(
        &mut self,
        now: u64,
    ) -> (
        ExportMetricsServiceRequest,
        Option<ExportLogsServiceRequest>,
    ) {
        let mut metrics = self.system_metrics(now);
        let logs = self.launchd(now, &mut metrics);
        (
            self.metrics_export(metrics),
            logs.map(|records| ExportLogsServiceRequest {
                resource_logs: vec![ResourceLogs {
                    resource: Some(self.resource.clone()),
                    scope_logs: vec![ScopeLogs {
                        scope: Some(scope()),
                        log_records: records,
                        ..Default::default()
                    }],
                    ..Default::default()
                }],
            }),
        )
    }

    fn metrics_export(&self, metrics: Vec<Metric>) -> ExportMetricsServiceRequest {
        ExportMetricsServiceRequest {
            resource_metrics: vec![ResourceMetrics {
                resource: Some(self.resource.clone()),
                scope_metrics: vec![ScopeMetrics {
                    scope: Some(scope()),
                    metrics,
                    ..Default::default()
                }],
                ..Default::default()
            }],
        }
    }

    fn system_metrics(&mut self, now: u64) -> Vec<Metric> {
        let start = self.boot_nanos;
        let system = &mut self.system;
        system.refresh_cpu_usage();
        system.refresh_memory();
        system.refresh_processes_specifics(
            ProcessesToUpdate::All,
            true,
            ProcessRefreshKind::nothing(),
        );
        self.disks.refresh(true);
        self.networks.refresh(true);

        let mut metrics = vec![
            gauge(
                "system.cpu.utilization",
                "1",
                vec![double(
                    &[],
                    f64::from(system.global_cpu_usage()) / 100.0,
                    0,
                    now,
                )],
            ),
            updown(
                "system.cpu.logical.count",
                "{cpu}",
                vec![int(&[], system.cpus().len() as i64, start, now)],
            ),
        ];
        #[cfg(unix)]
        {
            let load = System::load_average();
            for (name, value) in [("1m", load.one), ("5m", load.five), ("15m", load.fifteen)] {
                metrics.push(gauge(
                    &format!("system.cpu.load_average.{name}"),
                    "{thread}",
                    vec![double(&[], value, 0, now)],
                ));
            }
        }

        let total = system.total_memory();
        let used = system.used_memory();
        metrics.push(updown(
            "system.memory.usage",
            "By",
            vec![
                int(&[("system.memory.state", "used")], bytes(used), start, now),
                int(
                    &[("system.memory.state", "free")],
                    bytes(system.free_memory()),
                    start,
                    now,
                ),
            ],
        ));
        metrics.push(updown(
            "system.memory.limit",
            "By",
            vec![int(&[], bytes(total), start, now)],
        ));
        if total > 0 {
            metrics.push(gauge(
                "system.memory.utilization",
                "1",
                vec![double(
                    &[("system.memory.state", "used")],
                    used as f64 / total as f64,
                    0,
                    now,
                )],
            ));
        }
        metrics.push(updown(
            "system.paging.usage",
            "By",
            vec![
                int(
                    &[("system.paging.state", "used")],
                    bytes(system.used_swap()),
                    start,
                    now,
                ),
                int(
                    &[("system.paging.state", "free")],
                    bytes(system.free_swap()),
                    start,
                    now,
                ),
            ],
        ));

        let processes = system
            .processes()
            .values()
            .filter(|process| process.thread_kind().is_none())
            .count();
        metrics.push(updown(
            "system.process.count",
            "{process}",
            vec![int(&[], processes as i64, start, now)],
        ));
        metrics.push(gauge(
            "system.uptime",
            "s",
            vec![double(&[], System::uptime() as f64, 0, now)],
        ));

        let mut usage = Vec::new();
        let mut limit = Vec::new();
        for disk in self.disks.list() {
            let device = disk.name().to_string_lossy();
            let mountpoint = disk.mount_point().to_string_lossy();
            let kind = disk.file_system().to_string_lossy();
            let attrs = [
                ("system.device", device.as_ref()),
                ("system.filesystem.mountpoint", mountpoint.as_ref()),
                ("system.filesystem.type", kind.as_ref()),
            ];
            let total = disk.total_space();
            let free = disk.available_space();
            let with_state = |state| {
                let mut attrs = attrs.to_vec();
                attrs.push(("system.filesystem.state", state));
                attrs
            };
            usage.push(int(
                &with_state("used"),
                bytes(total.saturating_sub(free)),
                start,
                now,
            ));
            usage.push(int(&with_state("free"), bytes(free), start, now));
            limit.push(int(&attrs, bytes(total), start, now));
        }
        if !usage.is_empty() {
            metrics.push(updown("system.filesystem.usage", "By", usage));
            metrics.push(updown("system.filesystem.limit", "By", limit));
        }

        let mut io = Vec::new();
        for (interface, data) in &self.networks {
            let (received, sent) = (data.total_received(), data.total_transmitted());
            if received == 0 && sent == 0 {
                continue;
            }
            for (direction, value) in [("receive", received), ("transmit", sent)] {
                io.push(int(
                    &[
                        ("network.interface.name", interface.as_str()),
                        ("network.io.direction", direction),
                    ],
                    bytes(value),
                    start,
                    now,
                ));
            }
        }
        if !io.is_empty() {
            metrics.push(Metric {
                name: "system.network.io".into(),
                unit: "By".into(),
                data: Some(metric::Data::Sum(Sum {
                    data_points: io,
                    aggregation_temporality: AggregationTemporality::Cumulative as i32,
                    is_monotonic: true,
                })),
                ..Default::default()
            });
        }
        metrics
    }

    /// Read the launchd domains, add `launchd.job.count` to `metrics`, and
    /// return a log record per job that changed since the last sample.
    #[cfg(target_os = "macos")]
    fn launchd(&mut self, now: u64, metrics: &mut Vec<Metric>) -> Option<Vec<LogRecord>> {
        // SAFETY: getuid has no preconditions and cannot fail.
        let uid = unsafe { libc::getuid() };
        let mut counts = Vec::new();
        let mut records = Vec::new();
        for domain in [format!("gui/{uid}"), format!("user/{uid}")] {
            let Some(text) = launchctl_print(&domain) else {
                tracing::debug!(domain, "host metrics: launchd domain not readable");
                continue;
            };
            let jobs = parse_services(&text);
            let running = jobs.values().filter(|job| job.pid.is_some()).count();
            for (state, count) in [("running", running), ("stopped", jobs.len() - running)] {
                counts.push(int(
                    &[
                        ("launchd.domain", domain.as_str()),
                        ("launchd.job.state", state),
                    ],
                    count as i64,
                    self.boot_nanos,
                    now,
                ));
            }
            for change in changes(self.jobs.get(&domain), &jobs) {
                records.push(change.record(&domain, now));
            }
            self.jobs.insert(domain, jobs);
        }
        if !counts.is_empty() {
            metrics.push(updown("launchd.job.count", "{job}", counts));
        }
        (!records.is_empty()).then_some(records)
    }

    #[cfg(not(target_os = "macos"))]
    fn launchd(&mut self, _now: u64, _metrics: &mut [Metric]) -> Option<Vec<LogRecord>> {
        None
    }
}

/// How long `launchctl print` may take before the domain is skipped for this
/// sample: launchd can stall it, and a stuck call would stop every later sample.
#[cfg(target_os = "macos")]
const LAUNCHCTL_TIMEOUT: Duration = Duration::from_secs(5);

/// `launchctl print <domain>`, or `None` if it fails or takes longer than
/// [`LAUNCHCTL_TIMEOUT`] (it is then killed).
#[cfg(target_os = "macos")]
fn launchctl_print(domain: &str) -> Option<String> {
    use std::io::Read;
    use std::process::{Command, Stdio};

    let mut child = Command::new("/bin/launchctl")
        .args(["print", domain])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut stdout = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut text = String::new();
        stdout.read_to_string(&mut text).map(|_| text)
    });
    let deadline = std::time::Instant::now() + LAUNCHCTL_TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if std::time::Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(20));
            }
            Ok(None) | Err(_) => {
                if let Err(error) = child.kill() {
                    tracing::debug!(domain, "host metrics: could not stop launchctl: {error}");
                }
                if let Err(error) = child.wait() {
                    tracing::debug!(domain, "host metrics: could not reap launchctl: {error}");
                }
                break None;
            }
        }
    };
    let text = reader.join().ok()?.ok()?;
    status
        .filter(std::process::ExitStatus::success)
        .map(|_| text)
}

/// One launchd job as `launchctl print <domain>` lists it under `services`.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
struct Job {
    /// The running process, or `None` when the job is not running.
    pid: Option<u32>,
    /// The last exit status (a negative number is the signal), when it has
    /// exited before.
    last_exit: Option<String>,
}

/// The jobs in the `services = { … }` block of `launchctl print <domain>`,
/// by label. Each line there is `<pid> <last exit or -> <label>`, pid 0 for
/// a job that is not running.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn parse_services(text: &str) -> BTreeMap<String, Job> {
    let mut jobs = BTreeMap::new();
    let mut lines = text
        .lines()
        .skip_while(|line| line.trim() != "services = {");
    lines.next();
    for line in lines {
        let line = line.trim();
        if line == "}" {
            break;
        }
        let mut fields = line.split_whitespace();
        let (Some(pid), Some(exit), Some(label)) = (fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        let Ok(pid) = pid.parse::<u32>() else {
            continue;
        };
        jobs.insert(
            label.to_string(),
            Job {
                pid: (pid != 0).then_some(pid),
                last_exit: (exit != "-").then(|| exit.to_string()),
            },
        );
    }
    jobs
}

/// What happened to one job between two samples.
#[derive(Debug, PartialEq, Eq)]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
struct Change<'a> {
    label: &'a str,
    /// `seen` (running at the first sample), `started`, `stopped` or `restarted`.
    kind: &'static str,
    pid: Option<u32>,
    previous_pid: Option<u32>,
    last_exit: Option<&'a str>,
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
impl Change<'_> {
    fn record(&self, domain: &str, now: u64) -> LogRecord {
        let mut attributes = vec![
            string("event.name", "launchd.job.change"),
            string("launchd.domain", domain),
            string("launchd.job.label", self.label),
            string("launchd.job.change", self.kind),
        ];
        if let Some(pid) = self.pid {
            attributes.push(integer("process.pid", i64::from(pid)));
        }
        if let Some(pid) = self.previous_pid {
            attributes.push(integer("launchd.job.previous_pid", i64::from(pid)));
        }
        if let Some(exit) = self.last_exit {
            attributes.push(string("launchd.job.last_exit_status", exit));
        }
        LogRecord {
            time_unix_nano: now,
            observed_time_unix_nano: now,
            severity_number: SeverityNumber::Info as i32,
            severity_text: "INFO".into(),
            body: Some(AnyValue {
                value: Some(any_value::Value::StringValue(format!(
                    "{} {} in {domain}",
                    self.label, self.kind
                ))),
            }),
            attributes,
            event_name: "launchd.job.change".into(),
            ..Default::default()
        }
    }
}

/// The jobs that started, stopped or restarted from `before` to `after`.
/// With no `before` (the domain's first sample), every running job is `seen`.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn changes<'a>(
    before: Option<&BTreeMap<String, Job>>,
    after: &'a BTreeMap<String, Job>,
) -> Vec<Change<'a>> {
    after
        .iter()
        .filter_map(|(label, job)| {
            let previous_pid = match before {
                None => {
                    return job.pid.map(|pid| Change {
                        label,
                        kind: "seen",
                        pid: Some(pid),
                        previous_pid: None,
                        last_exit: None,
                    });
                }
                Some(before) => before.get(label).and_then(|job| job.pid),
            };
            let kind = match (previous_pid, job.pid) {
                (None, Some(_)) => "started",
                (Some(_), None) => "stopped",
                (Some(old), Some(new)) if old != new => "restarted",
                _ => return None,
            };
            Some(Change {
                label,
                kind,
                pid: job.pid,
                previous_pid,
                last_exit: job.last_exit.as_deref(),
            })
        })
        .collect()
}

fn host_resource() -> Resource {
    let mut attributes = vec![string("service.name", SERVICE_NAME)];
    if let Some(name) = System::host_name() {
        attributes.push(string("host.name", &name));
    }
    attributes.push(string("host.arch", &System::cpu_arch()));
    attributes.push(string("os.type", std::env::consts::OS));
    if let Some(description) = System::long_os_version() {
        attributes.push(string("os.description", &description));
    }
    Resource {
        attributes,
        ..Default::default()
    }
}

fn scope() -> InstrumentationScope {
    InstrumentationScope {
        name: "sigiro.host_metrics".into(),
        version: env!("CARGO_PKG_VERSION").into(),
        ..Default::default()
    }
}

fn gauge(name: &str, unit: &str, data_points: Vec<NumberDataPoint>) -> Metric {
    Metric {
        name: name.into(),
        unit: unit.into(),
        data: Some(metric::Data::Gauge(Gauge { data_points })),
        ..Default::default()
    }
}

/// A cumulative, non-monotonic sum: an amount that goes up and down.
fn updown(name: &str, unit: &str, data_points: Vec<NumberDataPoint>) -> Metric {
    Metric {
        name: name.into(),
        unit: unit.into(),
        data: Some(metric::Data::Sum(Sum {
            data_points,
            aggregation_temporality: AggregationTemporality::Cumulative as i32,
            is_monotonic: false,
        })),
        ..Default::default()
    }
}

fn double(attrs: &[(&str, &str)], value: f64, start: u64, now: u64) -> NumberDataPoint {
    point(attrs, number_data_point::Value::AsDouble(value), start, now)
}

fn int(attrs: &[(&str, &str)], value: i64, start: u64, now: u64) -> NumberDataPoint {
    point(attrs, number_data_point::Value::AsInt(value), start, now)
}

fn point(
    attrs: &[(&str, &str)],
    value: number_data_point::Value,
    start: u64,
    now: u64,
) -> NumberDataPoint {
    NumberDataPoint {
        attributes: attrs
            .iter()
            .map(|(key, value)| string(key, value))
            .collect(),
        start_time_unix_nano: start,
        time_unix_nano: now,
        value: Some(value),
        ..Default::default()
    }
}

fn string(key: &str, value: &str) -> KeyValue {
    KeyValue {
        key: key.into(),
        value: Some(AnyValue {
            value: Some(any_value::Value::StringValue(value.into())),
        }),
        ..Default::default()
    }
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn integer(key: &str, value: i64) -> KeyValue {
    KeyValue {
        key: key.into(),
        value: Some(AnyValue {
            value: Some(any_value::Value::IntValue(value)),
        }),
        ..Default::default()
    }
}

/// A byte count as an OTLP integer; no host has 8 EiB.
fn bytes(value: u64) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}

fn unix_nanos(time: SystemTime) -> u64 {
    time.duration_since(UNIX_EPOCH)
        .map(|elapsed| u64::try_from(elapsed.as_nanos()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use sigiro_segments::InputFormat;

    const PRINT: &str = "gui/501 = {\n\
        \ttype = gui\n\
        \tservices = {\n\
        \t\t   63132      - \tcom.apple.container.apiserver\n\
        \t\t   65148    -15 \tcom.apple.container.machine-apiserver\n\
        \t\t       0      0 \tnix-apple-container.runtime\n\
        \t}\n\
        \tendpoints = {\n\
        \t\t\"com.apple.x\" = {\n\
        \t}\n\
        }\n";

    fn job(pid: u32) -> Job {
        Job {
            pid: Some(pid),
            last_exit: None,
        }
    }

    #[test]
    fn launchctl_print_services_are_parsed_by_label() {
        let jobs = parse_services(PRINT);
        assert_eq!(jobs.len(), 3);
        assert_eq!(jobs["com.apple.container.apiserver"], job(63132));
        assert_eq!(
            jobs["com.apple.container.machine-apiserver"],
            Job {
                pid: Some(65148),
                last_exit: Some("-15".into())
            }
        );
        assert_eq!(
            jobs["nix-apple-container.runtime"],
            Job {
                pid: None,
                last_exit: Some("0".into())
            }
        );
    }

    #[test]
    fn a_domain_s_first_sample_lists_its_running_jobs() {
        let jobs = parse_services(PRINT);
        let kinds: Vec<_> = changes(None, &jobs)
            .iter()
            .map(|change| (change.label, change.kind))
            .collect();
        assert_eq!(
            kinds,
            [
                ("com.apple.container.apiserver", "seen"),
                ("com.apple.container.machine-apiserver", "seen"),
            ]
        );
    }

    #[test]
    fn only_jobs_that_started_stopped_or_restarted_change() {
        let before = BTreeMap::from([
            ("kept".to_string(), job(1)),
            ("restarted".to_string(), job(2)),
            ("stopped".to_string(), job(3)),
            (
                "idle".to_string(),
                Job {
                    pid: None,
                    last_exit: None,
                },
            ),
        ]);
        let after = BTreeMap::from([
            ("kept".to_string(), job(1)),
            ("restarted".to_string(), job(20)),
            (
                "stopped".to_string(),
                Job {
                    pid: None,
                    last_exit: Some("-9".into()),
                },
            ),
            (
                "idle".to_string(),
                Job {
                    pid: None,
                    last_exit: None,
                },
            ),
            ("new".to_string(), job(4)),
        ]);
        let changed = changes(Some(&before), &after);
        assert_eq!(
            changed,
            [
                Change {
                    label: "new",
                    kind: "started",
                    pid: Some(4),
                    previous_pid: None,
                    last_exit: None
                },
                Change {
                    label: "restarted",
                    kind: "restarted",
                    pid: Some(20),
                    previous_pid: Some(2),
                    last_exit: None
                },
                Change {
                    label: "stopped",
                    kind: "stopped",
                    pid: None,
                    previous_pid: Some(3),
                    last_exit: Some("-9")
                },
            ]
        );
    }

    #[test]
    fn a_change_is_a_log_record_sigiro_stores() {
        let change = Change {
            label: "com.apple.container.apiserver",
            kind: "restarted",
            pid: Some(7),
            previous_pid: Some(6),
            last_exit: Some("-15"),
        };
        let request = ExportLogsServiceRequest {
            resource_logs: vec![ResourceLogs {
                resource: Some(host_resource()),
                scope_logs: vec![ScopeLogs {
                    scope: Some(scope()),
                    log_records: vec![change.record("gui/501", 1)],
                    ..Default::default()
                }],
                ..Default::default()
            }],
        };
        let (batch, rejected) =
            sigiro_segments::transform_logs(&request.encode_to_vec(), InputFormat::Protobuf)
                .expect("the export decodes");
        assert_eq!((batch.num_rows(), rejected), (1, 0));
    }

    #[test]
    fn a_host_sample_is_a_metrics_export_sigiro_stores() {
        let mut sampler = Sampler::new();
        let sampled = sampler.system_metrics(unix_nanos(SystemTime::now()));
        let metrics = sampler.metrics_export(sampled);
        let names: Vec<&str> = metrics.resource_metrics[0].scope_metrics[0]
            .metrics
            .iter()
            .map(|metric| metric.name.as_str())
            .collect();
        for expected in [
            "system.cpu.utilization",
            "system.memory.usage",
            "system.paging.usage",
            "system.process.count",
            "system.uptime",
        ] {
            assert!(
                names.contains(&expected),
                "{expected} missing from {names:?}"
            );
        }
        let batches =
            sigiro_segments::transform_metrics(&metrics.encode_to_vec(), InputFormat::Protobuf)
                .expect("the export decodes");
        assert_eq!(batches.skipped.total(), 0);
        assert!(batches.gauge.is_some_and(|batch| batch.num_rows() > 0));
        assert!(batches.sum.is_some_and(|batch| batch.num_rows() > 0));
    }
}
