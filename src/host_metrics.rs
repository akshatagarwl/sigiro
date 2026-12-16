//! The machine sigiro runs on, as telemetry, with nothing to set up.
//!
//! `sigiro serve` samples its host once a minute and stores the sample in the
//! `default` project as OpenTelemetry metrics that follow the semantic
//! conventions' `system.*` metrics: CPU time and utilization per logical CPU
//! and mode, memory, swap, each filesystem, each network interface, processes
//! by state and the uptime. The load average, which the conventions do not
//! define, is named as the Collector's hostmetrics receiver names it. A test
//! checks every name, unit, instrument and attribute against the registry in
//! [`crate::otel_semconv`]. Queries then see the host over time beside its
//! traces, logs and profiles.
//!
//! The readings come from seven small DuckDB extensions compiled into the
//! binary by duckdb-static: [cpustat], [loadavg], [memstat], [fsstat],
//! [netif], [procstat] and [launchd]. They run on a private in-memory DuckDB
//! instance that only this module queries, with file access and extension
//! loading locked off: the extensions need `enable_external_access`, which
//! every project instance turns off, and `/v1/query` never reaches this one.
//!
//! On macOS it also reads the launchd jobs of the user's `gui/<uid>` and
//! `user/<uid>` domains. `sigiro.launchd.job.count` counts them by state, and
//! each job that starts, stops or restarts between two samples becomes one log
//! record (event name `sigiro.launchd.job.change`), with its domain, label,
//! pid and last exit. A job that restarted while the jobs that depend on it
//! kept running shows up as a change on one side and none on the other.
//!
//! Only counters and job labels are stored: no command lines, environments or
//! file contents. `SIGIRO_HOST_METRICS=off` turns it off.
//!
//! [cpustat]: https://github.com/akshatagarwl/duckdb-cpustat
//! [loadavg]: https://github.com/akshatagarwl/duckdb-loadavg
//! [memstat]: https://github.com/akshatagarwl/duckdb-memstat
//! [fsstat]: https://github.com/akshatagarwl/duckdb-fsstat
//! [netif]: https://github.com/akshatagarwl/duckdb-netif
//! [procstat]: https://github.com/akshatagarwl/duckdb-procstat
//! [launchd]: https://github.com/akshatagarwl/duckdb-launchd

use anyhow::{Context, Result};
use axum::body::Bytes;
use duckdb::Connection;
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

use crate::inserter::MsgRouter;

/// How often the host is sampled.
const INTERVAL: Duration = Duration::from_secs(60);

/// The project the samples are stored in: open mode's only project.
const PROJECT: &str = "default";

/// The `service.name` of every sample, so queries can pick out the host.
const SERVICE_NAME: &str = "sigiro.host";

/// The extensions the readings come from, all statically linked.
const EXTENSIONS: &[&str] = &[
    "cpustat", "loadavg", "memstat", "fsstat", "netif", "procstat", "launchd",
];

/// Locks the sampler's instance down once the extensions are loaded: no other
/// extension, and no file access through DuckDB. The extensions read the
/// kernel's counters themselves, not through DuckDB's file systems.
const LOCKDOWN_SQL: &str = "SET autoload_known_extensions = false; \
     SET autoinstall_known_extensions = false; \
     SET disabled_filesystems = 'LocalFileSystem'; \
     SET lock_configuration = true;";

/// Filesystem types left out: kernel interfaces, in-memory and image mounts
/// that hold no data of their own and would add a series per mount.
const PSEUDO_FILESYSTEMS: &str = "'autofs', 'binfmt_misc', 'bpf', 'cgroup', 'cgroup2', \
     'configfs', 'debugfs', 'devfs', 'devpts', 'devtmpfs', 'efivarfs', 'fusectl', 'hugetlbfs', \
     'mqueue', 'nsfs', 'nullfs', 'proc', 'pstore', 'securityfs', 'squashfs', 'sysfs', 'tmpfs', \
     'tracefs'";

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
    let mut sampler = match tokio::task::spawn_blocking(Sampler::new).await {
        Ok(Ok(sampler)) => sampler,
        Ok(Err(error)) => {
            tracing::error!("host metrics: could not start: {error:#}");
            return;
        }
        Err(error) => {
            tracing::error!("host metrics: could not start: {error}");
            return;
        }
    };
    tracing::info!(
        "host metrics: sampling this machine every minute (SIGIRO_HOST_METRICS=off turns this off)"
    );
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
/// change in CPU time since the previous sample, and launchd changes are the
/// difference from the jobs seen then.
struct Sampler {
    conn: Connection,
    resource: Resource,
    /// Each logical CPU's seconds per mode at the previous sample.
    cpu: BTreeMap<(i64, String), f64>,
    /// The jobs of each launchd domain at the previous sample.
    #[cfg(target_os = "macos")]
    jobs: BTreeMap<String, BTreeMap<String, Job>>,
}

impl Sampler {
    fn new() -> Result<Self> {
        let conn = crate::pool::open_duckdb()?;
        crate::storage::load_extensions(&conn, EXTENSIONS)?;
        conn.execute_batch(LOCKDOWN_SQL)
            .context("failed to lock down the host metrics instance")?;
        Ok(Self {
            conn,
            resource: host_resource(),
            cpu: BTreeMap::new(),
            #[cfg(target_os = "macos")]
            jobs: BTreeMap::new(),
        })
    }

    fn sample(
        &mut self,
        now: u64,
    ) -> (
        ExportMetricsServiceRequest,
        Option<ExportLogsServiceRequest>,
    ) {
        let reading = Reading::read(&self.conn);
        let mut metrics = reading.metrics(&self.cpu, now);
        self.cpu = reading.cpu_seconds();
        let logs = self.launchd(now, reading.start(), &mut metrics);
        (
            metrics_export(&self.resource, metrics),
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

    /// Read the launchd domains, add `sigiro.launchd.job.count` to `metrics`,
    /// and return a log record per job that changed since the last sample.
    #[cfg(target_os = "macos")]
    fn launchd(
        &mut self,
        now: u64,
        start: u64,
        metrics: &mut Vec<Metric>,
    ) -> Option<Vec<LogRecord>> {
        // SAFETY: getuid has no preconditions and cannot fail.
        let uid = unsafe { libc::getuid() };
        let mut counts = Vec::new();
        let mut records = Vec::new();
        for domain in [format!("gui/{uid}"), format!("user/{uid}")] {
            let jobs = match read_jobs(&self.conn, &domain) {
                Ok(jobs) => jobs,
                Err(error) => {
                    tracing::debug!(domain, "host metrics: launchd domain not readable: {error}");
                    continue;
                }
            };
            let running = jobs.values().filter(|job| job.pid.is_some()).count();
            for (state, count) in [("running", running), ("stopped", jobs.len() - running)] {
                counts.push(int(
                    strings(&[
                        ("sigiro.launchd.domain", domain.as_str()),
                        ("sigiro.launchd.job.state", state),
                    ]),
                    count as i64,
                    start,
                    now,
                ));
            }
            for change in changes(self.jobs.get(&domain), &jobs) {
                records.push(change.record(&domain, now));
            }
            self.jobs.insert(domain, jobs);
        }
        if !counts.is_empty() {
            metrics.push(updown("sigiro.launchd.job.count", "{job}", counts));
        }
        (!records.is_empty()).then_some(records)
    }

    #[cfg(not(target_os = "macos"))]
    fn launchd(
        &mut self,
        _now: u64,
        _start: u64,
        _metrics: &mut [Metric],
    ) -> Option<Vec<LogRecord>> {
        None
    }
}

/// One logical CPU's time in one mode since boot.
#[derive(Debug, Clone, PartialEq)]
struct CpuTime {
    cpu: i64,
    mode: String,
    seconds: f64,
}

/// Physical memory in bytes; the columns a platform lacks are `None`.
#[derive(Debug, Default, Clone)]
struct Memory {
    total: Option<u64>,
    available: Option<u64>,
    used: Option<u64>,
    free: Option<u64>,
    inactive: Option<u64>,
    /// Linux only, so its presence tells the platforms apart.
    cached: Option<u64>,
    buffers: Option<u64>,
}

#[derive(Debug, Default, Clone)]
struct Swap {
    total: u64,
    used: u64,
    free: u64,
}

#[derive(Debug, Clone)]
struct Filesystem {
    mount_point: String,
    device: String,
    kind: String,
    read_only: bool,
    total: u64,
    used: u64,
    free: u64,
    available: u64,
}

#[derive(Debug, Default, Clone)]
struct Interface {
    name: String,
    rx_bytes: u64,
    rx_packets: u64,
    rx_errors: u64,
    rx_dropped: u64,
    tx_bytes: u64,
    tx_packets: u64,
    tx_errors: u64,
    /// `None` on macOS, which does not count it.
    tx_dropped: Option<u64>,
}

/// Everything one sample read. A part that could not be read is empty.
#[derive(Debug, Default)]
struct Reading {
    /// Boot time in nanoseconds since the Unix epoch, and the uptime in seconds.
    boot: Option<(u64, f64)>,
    cpu: Vec<CpuTime>,
    load: Option<[f64; 3]>,
    memory: Option<Memory>,
    swap: Option<Swap>,
    /// Processes per `process.state`; `None` is processes whose state is unknown.
    processes: Vec<(Option<String>, u64)>,
    filesystems: Vec<Filesystem>,
    interfaces: Vec<Interface>,
}

impl Reading {
    fn read(conn: &Connection) -> Self {
        Self {
            boot: query(
                conn,
                "the boot time",
                "SELECT epoch_us(boot_time::TIMESTAMP), uptime FROM boot_time()",
                |row| {
                    let micros: i64 = row.get(0)?;
                    Ok((
                        u64::try_from(micros).unwrap_or(0).saturating_mul(1000),
                        row.get(1)?,
                    ))
                },
            )
            .pop(),
            cpu: query(
                conn,
                "CPU times",
                "SELECT cpu, mode, seconds FROM cpu_times()",
                |row| {
                    Ok(CpuTime {
                        cpu: row.get(0)?,
                        mode: row.get(1)?,
                        seconds: row.get(2)?,
                    })
                },
            ),
            load: query(
                conn,
                "the load average",
                "SELECT load_1m, load_5m, load_15m FROM load_average()",
                |row| Ok([row.get(0)?, row.get(1)?, row.get(2)?]),
            )
            .pop(),
            memory: query(
                conn,
                "memory",
                "SELECT total, available, used, free, inactive, cached, buffers FROM memory()",
                |row| {
                    Ok(Memory {
                        total: row.get(0)?,
                        available: row.get(1)?,
                        used: row.get(2)?,
                        free: row.get(3)?,
                        inactive: row.get(4)?,
                        cached: row.get(5)?,
                        buffers: row.get(6)?,
                    })
                },
            )
            .pop(),
            swap: query(
                conn,
                "swap",
                "SELECT total, used, free FROM swap()",
                |row| {
                    Ok(Swap {
                        total: row.get(0)?,
                        used: row.get(1)?,
                        free: row.get(2)?,
                    })
                },
            )
            .pop(),
            processes: query(
                conn,
                "processes",
                "SELECT state, count FROM process_states() ORDER BY state",
                |row| Ok((row.get(0)?, row.get(1)?)),
            ),
            filesystems: query(
                conn,
                "filesystems",
                &format!(
                    "SELECT mount_point, device, type, read_only, total, used, free, available \
                     FROM filesystems() WHERE total > 0 AND type NOT IN ({PSEUDO_FILESYSTEMS}) \
                     ORDER BY mount_point"
                ),
                |row| {
                    Ok(Filesystem {
                        mount_point: row.get(0)?,
                        device: row.get(1)?,
                        kind: row.get(2)?,
                        read_only: row.get(3)?,
                        total: row.get(4)?,
                        used: row.get(5)?,
                        free: row.get(6)?,
                        available: row.get(7)?,
                    })
                },
            ),
            interfaces: query(
                conn,
                "network interfaces",
                "SELECT name, rx_bytes, rx_packets, rx_errors, rx_dropped, tx_bytes, tx_packets, \
                 tx_errors, tx_dropped FROM network_interfaces() \
                 WHERE rx_bytes > 0 OR tx_bytes > 0 ORDER BY name",
                |row| {
                    Ok(Interface {
                        name: row.get(0)?,
                        rx_bytes: row.get(1)?,
                        rx_packets: row.get(2)?,
                        rx_errors: row.get(3)?,
                        rx_dropped: row.get(4)?,
                        tx_bytes: row.get(5)?,
                        tx_packets: row.get(6)?,
                        tx_errors: row.get(7)?,
                        tx_dropped: row.get(8)?,
                    })
                },
            ),
        }
    }

    /// The start time of the cumulative series: the boot time.
    fn start(&self) -> u64 {
        self.boot.map_or(0, |(boot, _)| boot)
    }

    fn cpu_seconds(&self) -> BTreeMap<(i64, String), f64> {
        self.cpu
            .iter()
            .map(|time| ((time.cpu, time.mode.clone()), time.seconds))
            .collect()
    }

    /// The sample as metrics. `before` is the CPU time at the previous sample,
    /// for utilization; with none, utilization is left out.
    fn metrics(&self, before: &BTreeMap<(i64, String), f64>, now: u64) -> Vec<Metric> {
        let mut metrics = Vec::new();
        self.cpu_metrics(before, now, &mut metrics);
        self.memory_metrics(now, &mut metrics);
        self.filesystem_metrics(now, &mut metrics);
        self.network_metrics(now, &mut metrics);
        let start = self.start();
        if !self.processes.is_empty() {
            let points = self
                .processes
                .iter()
                .map(|(state, count)| {
                    let attributes = state
                        .as_deref()
                        .map(|state| vec![string("process.state", state)])
                        .unwrap_or_default();
                    int(attributes, saturating(*count), start, now)
                })
                .collect();
            metrics.push(updown("system.process.count", "{process}", points));
        }
        if let Some((_, uptime)) = self.boot {
            metrics.push(gauge(
                "system.uptime",
                "s",
                vec![double(Vec::new(), uptime, 0, now)],
            ));
        }
        metrics
    }

    fn cpu_metrics(
        &self,
        before: &BTreeMap<(i64, String), f64>,
        now: u64,
        metrics: &mut Vec<Metric>,
    ) {
        if self.cpu.is_empty() {
            return;
        }
        let start = self.start();
        let cpu_attributes = |cpu: i64, mode: &str| {
            vec![integer("cpu.logical_number", cpu), string("cpu.mode", mode)]
        };
        let times = self
            .cpu
            .iter()
            .map(|time| {
                double(
                    cpu_attributes(time.cpu, &time.mode),
                    time.seconds,
                    start,
                    now,
                )
            })
            .collect();
        metrics.push(counter("system.cpu.time", "s", times));
        let utilization: Vec<_> = cpu_utilization(&self.cpu, before)
            .into_iter()
            .map(|(cpu, mode, value)| double(cpu_attributes(cpu, mode), value, 0, now))
            .collect();
        if !utilization.is_empty() {
            metrics.push(gauge("system.cpu.utilization", "1", utilization));
        }
        let cpus: std::collections::BTreeSet<i64> = self.cpu.iter().map(|time| time.cpu).collect();
        metrics.push(updown(
            "system.cpu.logical.count",
            "{cpu}",
            vec![int(Vec::new(), cpus.len() as i64, start, now)],
        ));
        if let Some(load) = self.load {
            for (name, value) in ["1m", "5m", "15m"].into_iter().zip(load) {
                metrics.push(gauge(
                    &format!("system.cpu.load_average.{name}"),
                    "{thread}",
                    vec![double(Vec::new(), value, 0, now)],
                ));
            }
        }
    }

    fn memory_metrics(&self, now: u64, metrics: &mut Vec<Metric>) {
        let start = self.start();
        if let Some((memory, total)) = self
            .memory
            .as_ref()
            .and_then(|memory| Some((memory, memory.total?)))
        {
            let states = memory_states(memory, total);
            let used = states[0].1;
            let points = states
                .iter()
                .map(|(state, bytes)| {
                    int(
                        strings(&[("system.memory.state", state)]),
                        saturating(*bytes),
                        start,
                        now,
                    )
                })
                .collect();
            metrics.push(updown("system.memory.usage", "By", points));
            metrics.push(updown(
                "system.memory.limit",
                "By",
                vec![int(Vec::new(), saturating(total), start, now)],
            ));
            if total > 0 {
                metrics.push(gauge(
                    "system.memory.utilization",
                    "1",
                    vec![double(
                        strings(&[("system.memory.state", "used")]),
                        used as f64 / total as f64,
                        0,
                        now,
                    )],
                ));
            }
            if let (Some(_), Some(available)) = (memory.cached, memory.available) {
                metrics.push(updown(
                    "system.memory.linux.available",
                    "By",
                    vec![int(Vec::new(), saturating(available), start, now)],
                ));
            }
        }
        if let Some(swap) = &self.swap {
            metrics.push(updown(
                "system.paging.usage",
                "By",
                vec![
                    int(
                        strings(&[("system.paging.state", "used")]),
                        saturating(swap.used),
                        start,
                        now,
                    ),
                    int(
                        strings(&[("system.paging.state", "free")]),
                        saturating(swap.free),
                        start,
                        now,
                    ),
                ],
            ));
            if swap.total > 0 {
                metrics.push(gauge(
                    "system.paging.utilization",
                    "1",
                    vec![double(
                        strings(&[("system.paging.state", "used")]),
                        swap.used as f64 / swap.total as f64,
                        0,
                        now,
                    )],
                ));
            }
        }
    }

    /// Each filesystem's usage by state, its size and utilization. `free` is
    /// what an unprivileged user may still write; `reserved` is the rest of
    /// the free blocks, kept for root.
    fn filesystem_metrics(&self, now: u64, metrics: &mut Vec<Metric>) {
        if self.filesystems.is_empty() {
            return;
        }
        let start = self.start();
        let (mut usage, mut limit, mut utilization) = (Vec::new(), Vec::new(), Vec::new());
        for fs in &self.filesystems {
            let attributes = strings(&[
                ("system.device.name", fs.device.as_str()),
                ("system.filesystem.mountpoint", fs.mount_point.as_str()),
                ("system.filesystem.type", fs.kind.as_str()),
                (
                    "system.filesystem.mode",
                    if fs.read_only { "ro" } else { "rw" },
                ),
            ]);
            let states = [
                ("used", fs.used),
                ("free", fs.available),
                ("reserved", fs.free.saturating_sub(fs.available)),
            ];
            for (state, bytes) in states {
                let mut attributes = attributes.clone();
                attributes.push(string("system.filesystem.state", state));
                usage.push(int(attributes, saturating(bytes), start, now));
            }
            limit.push(int(attributes.clone(), saturating(fs.total), start, now));
            utilization.push(double(attributes, fs.used as f64 / fs.total as f64, 0, now));
        }
        metrics.push(updown("system.filesystem.usage", "By", usage));
        metrics.push(updown("system.filesystem.limit", "By", limit));
        metrics.push(gauge("system.filesystem.utilization", "1", utilization));
    }

    fn network_metrics(&self, now: u64, metrics: &mut Vec<Metric>) {
        if self.interfaces.is_empty() {
            return;
        }
        let start = self.start();
        let (mut io, mut packets, mut errors, mut dropped) =
            (Vec::new(), Vec::new(), Vec::new(), Vec::new());
        for interface in &self.interfaces {
            let point = |direction: &str, value: u64| {
                int(
                    strings(&[
                        ("network.interface.name", interface.name.as_str()),
                        ("network.io.direction", direction),
                    ]),
                    saturating(value),
                    start,
                    now,
                )
            };
            io.push(point("receive", interface.rx_bytes));
            io.push(point("transmit", interface.tx_bytes));
            packets.push(point("receive", interface.rx_packets));
            packets.push(point("transmit", interface.tx_packets));
            errors.push(point("receive", interface.rx_errors));
            errors.push(point("transmit", interface.tx_errors));
            dropped.push(point("receive", interface.rx_dropped));
            if let Some(tx_dropped) = interface.tx_dropped {
                dropped.push(point("transmit", tx_dropped));
            }
        }
        metrics.push(counter("system.network.io", "By", io));
        metrics.push(counter("system.network.packet.count", "{packet}", packets));
        metrics.push(counter("system.network.errors", "{error}", errors));
        metrics.push(counter(
            "system.network.packet.dropped",
            "{packet}",
            dropped,
        ));
    }
}

/// Memory by `system.memory.state`, `used` first. The states add up to
/// `total`, as the conventions ask. Linux: used, free, cached and buffers as
/// `free(1)` counts them. macOS has no buffers, and its inactive pages, which
/// the kernel reclaims first, are the cache; used is the rest (active, wired,
/// compressed and speculative pages).
fn memory_states(memory: &Memory, total: u64) -> Vec<(&'static str, u64)> {
    let free = memory.free.unwrap_or(0);
    match memory.cached {
        Some(cached) => {
            let buffers = memory.buffers.unwrap_or(0);
            let used = memory
                .used
                .unwrap_or_else(|| total.saturating_sub(free + cached + buffers));
            vec![
                ("used", used),
                ("free", free),
                ("cached", cached),
                ("buffers", buffers),
            ]
        }
        None => {
            let inactive = memory.inactive.unwrap_or(0);
            vec![
                ("used", total.saturating_sub(free + inactive)),
                ("free", free),
                ("cached", inactive),
            ]
        }
    }
}

/// Each logical CPU's share of time per mode since `before`: the change in
/// that mode's seconds over the change in all of them. A CPU missing from
/// `before`, or whose counters went back (a wrap or a reset), is left out.
fn cpu_utilization<'a>(
    now: &'a [CpuTime],
    before: &BTreeMap<(i64, String), f64>,
) -> Vec<(i64, &'a str, f64)> {
    let mut by_cpu: BTreeMap<i64, Vec<(&str, f64)>> = BTreeMap::new();
    let mut broken = std::collections::BTreeSet::new();
    for time in now {
        match before.get(&(time.cpu, time.mode.clone())) {
            Some(previous) if time.seconds >= *previous => by_cpu
                .entry(time.cpu)
                .or_default()
                .push((time.mode.as_str(), time.seconds - previous)),
            _ => {
                broken.insert(time.cpu);
            }
        }
    }
    let mut result = Vec::new();
    for (cpu, deltas) in by_cpu {
        let total: f64 = deltas.iter().map(|(_, delta)| delta).sum();
        if broken.contains(&cpu) || total <= 0.0 {
            continue;
        }
        result.extend(
            deltas
                .into_iter()
                .map(|(mode, delta)| (cpu, mode, delta / total)),
        );
    }
    result
}

/// Run `sql` on the sampler's instance and map each row; on failure, log it
/// and return nothing, so one unreadable source leaves the rest of the sample.
fn query<T>(
    conn: &Connection,
    what: &str,
    sql: &str,
    row: impl FnMut(&duckdb::Row<'_>) -> duckdb::Result<T>,
) -> Vec<T> {
    try_query(conn, sql, row).unwrap_or_else(|error| {
        tracing::debug!("host metrics: could not read {what}: {error}");
        Vec::new()
    })
}

fn try_query<T>(
    conn: &Connection,
    sql: &str,
    row: impl FnMut(&duckdb::Row<'_>) -> duckdb::Result<T>,
) -> duckdb::Result<Vec<T>> {
    let mut statement = conn.prepare(sql)?;
    let rows = statement.query_map([], row)?;
    rows.collect()
}

/// One launchd job as `launchctl print <domain>` lists it under `services`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
struct Job {
    /// The running process, or `None` when the job is not running.
    pid: Option<u32>,
    /// How it last exited, if it has.
    last_exit: Exit,
}

/// How a job's process last exited: launchctl shows one of the three.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
struct Exit {
    code: Option<i64>,
    signal: Option<i64>,
    /// launchd's own reason, such as `pe` (killed for memory pressure).
    reason: Option<String>,
}

/// The jobs of a launchd domain, by label, from the launchd extension. The
/// domain is `gui/<uid>` or `user/<uid>`, built from a number; the extension
/// validates it again before running launchctl.
#[cfg(target_os = "macos")]
fn read_jobs(conn: &Connection, domain: &str) -> duckdb::Result<BTreeMap<String, Job>> {
    let rows = try_query(
        conn,
        &format!(
            "SELECT label, pid, last_exit_code, last_exit_signal, last_exit_reason \
             FROM launchd_jobs('{domain}')"
        ),
        |row| {
            let pid: Option<i64> = row.get(1)?;
            Ok((
                row.get::<_, String>(0)?,
                Job {
                    pid: pid
                        .and_then(|pid| u32::try_from(pid).ok())
                        .filter(|pid| *pid != 0),
                    last_exit: Exit {
                        code: row.get(2)?,
                        signal: row.get(3)?,
                        reason: row.get(4)?,
                    },
                },
            ))
        },
    )?;
    Ok(rows.into_iter().collect())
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
    last_exit: Option<&'a Exit>,
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
impl Change<'_> {
    fn record(&self, domain: &str, now: u64) -> LogRecord {
        let mut attributes = strings(&[
            ("sigiro.launchd.domain", domain),
            ("sigiro.launchd.job.label", self.label),
            ("sigiro.launchd.job.change", self.kind),
        ]);
        if let Some(pid) = self.pid {
            attributes.push(integer("process.pid", i64::from(pid)));
        }
        if let Some(pid) = self.previous_pid {
            attributes.push(integer("sigiro.launchd.job.previous_pid", i64::from(pid)));
        }
        if let Some(exit) = self.last_exit {
            if let Some(code) = exit.code {
                attributes.push(integer("sigiro.launchd.job.last_exit.code", code));
            }
            if let Some(signal) = exit.signal {
                attributes.push(integer("sigiro.launchd.job.last_exit.signal", signal));
            }
            if let Some(reason) = &exit.reason {
                attributes.push(string("sigiro.launchd.job.last_exit.reason", reason));
            }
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
            event_name: "sigiro.launchd.job.change".into(),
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
                last_exit: Some(&job.last_exit),
            })
        })
        .collect()
}

/// The host as a resource, with the conventions' values: `os.type` is
/// `darwin`, not Rust's `macos`, and `host.arch` is `amd64` or `arm64`.
fn host_resource() -> Resource {
    let mut attributes = vec![string("service.name", SERVICE_NAME)];
    if let Some(name) = host_name() {
        attributes.push(string("host.name", &name));
    }
    attributes.push(string("host.arch", host_arch(std::env::consts::ARCH)));
    attributes.push(string("os.type", os_type(std::env::consts::OS)));
    let (name, version, description) = os_release();
    for (key, value) in [
        ("os.name", name),
        ("os.version", version),
        ("os.description", description),
    ] {
        if let Some(value) = value {
            attributes.push(string(key, &value));
        }
    }
    Resource {
        attributes,
        ..Default::default()
    }
}

/// Rust's `std::env::consts::ARCH` as a `host.arch` value.
fn host_arch(arch: &str) -> &str {
    match arch {
        "x86_64" => "amd64",
        "aarch64" => "arm64",
        "arm" => "arm32",
        "powerpc" => "ppc32",
        "powerpc64" => "ppc64",
        other => other,
    }
}

/// Rust's `std::env::consts::OS` as an `os.type` value.
fn os_type(os: &str) -> &str {
    match os {
        "macos" => "darwin",
        "illumos" | "solaris" => "solaris",
        other => other,
    }
}

fn host_name() -> Option<String> {
    let mut buffer = [0u8; 256];
    // SAFETY: the buffer is valid for its whole length, which is passed;
    // gethostname writes at most that many bytes.
    let status = unsafe { libc::gethostname(buffer.as_mut_ptr().cast(), buffer.len()) };
    if status != 0 {
        return None;
    }
    let end = buffer
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(buffer.len());
    let name = String::from_utf8_lossy(&buffer[..end]).into_owned();
    (!name.is_empty()).then_some(name)
}

/// `os.name`, `os.version` and `os.description`.
#[cfg(target_os = "macos")]
fn os_release() -> (Option<String>, Option<String>, Option<String>) {
    let mut buffer = [0u8; 64];
    let mut size = buffer.len();
    // SAFETY: the name is a NUL-terminated C string, the buffer is valid for
    // `size` bytes, and sysctlbyname writes at most `size` bytes and updates it.
    let status = unsafe {
        libc::sysctlbyname(
            c"kern.osproductversion".as_ptr(),
            buffer.as_mut_ptr().cast(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    let version = (status == 0)
        .then(|| {
            let end = buffer[..size]
                .iter()
                .position(|byte| *byte == 0)
                .unwrap_or(size);
            String::from_utf8_lossy(&buffer[..end]).into_owned()
        })
        .filter(|version| !version.is_empty());
    let description = version.as_ref().map(|version| format!("macOS {version}"));
    (Some("macOS".to_string()), version, description)
}

/// `os.name`, `os.version` and `os.description`, from `/etc/os-release`.
#[cfg(not(target_os = "macos"))]
fn os_release() -> (Option<String>, Option<String>, Option<String>) {
    let text = std::fs::read_to_string("/etc/os-release").unwrap_or_default();
    parse_os_release(&text)
}

#[cfg_attr(target_os = "macos", allow(dead_code))]
fn parse_os_release(text: &str) -> (Option<String>, Option<String>, Option<String>) {
    let field = |key: &str| {
        text.lines()
            .find_map(|line| line.strip_prefix(key)?.strip_prefix('='))
            .map(|value| value.trim().trim_matches('"').to_string())
            .filter(|value| !value.is_empty())
    };
    (field("NAME"), field("VERSION_ID"), field("PRETTY_NAME"))
}

fn scope() -> InstrumentationScope {
    InstrumentationScope {
        name: "sigiro.host_metrics".into(),
        version: env!("CARGO_PKG_VERSION").into(),
        ..Default::default()
    }
}

fn metrics_export(resource: &Resource, metrics: Vec<Metric>) -> ExportMetricsServiceRequest {
    ExportMetricsServiceRequest {
        resource_metrics: vec![ResourceMetrics {
            resource: Some(resource.clone()),
            scope_metrics: vec![ScopeMetrics {
                scope: Some(scope()),
                metrics,
                ..Default::default()
            }],
            ..Default::default()
        }],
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

fn sum(name: &str, unit: &str, data_points: Vec<NumberDataPoint>, is_monotonic: bool) -> Metric {
    Metric {
        name: name.into(),
        unit: unit.into(),
        data: Some(metric::Data::Sum(Sum {
            data_points,
            aggregation_temporality: AggregationTemporality::Cumulative as i32,
            is_monotonic,
        })),
        ..Default::default()
    }
}

/// A cumulative, non-monotonic sum: an amount that goes up and down.
fn updown(name: &str, unit: &str, data_points: Vec<NumberDataPoint>) -> Metric {
    sum(name, unit, data_points, false)
}

/// A cumulative, monotonic sum: an amount that only grows.
fn counter(name: &str, unit: &str, data_points: Vec<NumberDataPoint>) -> Metric {
    sum(name, unit, data_points, true)
}

fn double(attributes: Vec<KeyValue>, value: f64, start: u64, now: u64) -> NumberDataPoint {
    point(
        attributes,
        number_data_point::Value::AsDouble(value),
        start,
        now,
    )
}

fn int(attributes: Vec<KeyValue>, value: i64, start: u64, now: u64) -> NumberDataPoint {
    point(
        attributes,
        number_data_point::Value::AsInt(value),
        start,
        now,
    )
}

fn point(
    attributes: Vec<KeyValue>,
    value: number_data_point::Value,
    start: u64,
    now: u64,
) -> NumberDataPoint {
    NumberDataPoint {
        attributes,
        start_time_unix_nano: start,
        time_unix_nano: now,
        value: Some(value),
        ..Default::default()
    }
}

fn strings(pairs: &[(&str, &str)]) -> Vec<KeyValue> {
    pairs
        .iter()
        .map(|(key, value)| string(key, value))
        .collect()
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

fn integer(key: &str, value: i64) -> KeyValue {
    KeyValue {
        key: key.into(),
        value: Some(AnyValue {
            value: Some(any_value::Value::IntValue(value)),
        }),
        ..Default::default()
    }
}

/// A count as an OTLP integer; no host has 8 EiB or 2^63 packets.
fn saturating(value: u64) -> i64 {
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

    fn job(pid: u32) -> Job {
        Job {
            pid: Some(pid),
            last_exit: Exit::default(),
        }
    }

    fn cpu(cpu: i64, mode: &str, seconds: f64) -> CpuTime {
        CpuTime {
            cpu,
            mode: mode.into(),
            seconds,
        }
    }

    /// A reading with every part, as Linux would give it.
    fn linux_reading() -> Reading {
        Reading {
            boot: Some((1_000_000_000, 3600.0)),
            cpu: vec![
                cpu(0, "idle", 90.0),
                cpu(0, "user", 10.0),
                cpu(1, "idle", 50.0),
                cpu(1, "user", 50.0),
            ],
            load: Some([1.0, 0.5, 0.25]),
            memory: Some(Memory {
                total: Some(1000),
                available: Some(600),
                used: Some(300),
                free: Some(200),
                inactive: Some(100),
                cached: Some(400),
                buffers: Some(100),
            }),
            swap: Some(Swap {
                total: 100,
                used: 25,
                free: 75,
            }),
            processes: vec![
                (None, 3),
                (Some("running".into()), 2),
                (Some("sleeping".into()), 40),
            ],
            filesystems: vec![Filesystem {
                mount_point: "/".into(),
                device: "/dev/sda1".into(),
                kind: "ext4".into(),
                read_only: false,
                total: 1000,
                used: 400,
                free: 600,
                available: 550,
            }],
            interfaces: vec![Interface {
                name: "eth0".into(),
                rx_bytes: 10,
                tx_bytes: 20,
                tx_dropped: Some(1),
                ..Default::default()
            }],
        }
    }

    fn by_name(metrics: &[Metric]) -> BTreeMap<&str, &Metric> {
        metrics
            .iter()
            .map(|metric| (metric.name.as_str(), metric))
            .collect()
    }

    fn points(metric: &Metric) -> &[NumberDataPoint] {
        match metric.data.as_ref() {
            Some(metric::Data::Gauge(gauge)) => &gauge.data_points,
            Some(metric::Data::Sum(sum)) => &sum.data_points,
            _ => &[],
        }
    }

    fn value(point: &NumberDataPoint) -> f64 {
        match point.value {
            Some(number_data_point::Value::AsInt(value)) => value as f64,
            Some(number_data_point::Value::AsDouble(value)) => value,
            None => f64::NAN,
        }
    }

    /// A CPU whose idle time went back (a counter wrap) and a CPU that is new
    /// since the last sample are both left out.
    #[test]
    fn utilization_is_each_mode_s_share_of_a_cpu_s_time_since_the_last_sample() {
        let before = BTreeMap::from([
            ((0, "idle".to_string()), 80.0),
            ((0, "user".to_string()), 0.0),
            ((1, "idle".to_string()), 60.0),
            ((1, "user".to_string()), 40.0),
        ]);
        let now = [
            cpu(0, "idle", 90.0),
            cpu(0, "user", 10.0),
            cpu(1, "idle", 50.0),
            cpu(1, "user", 50.0),
            cpu(2, "idle", 1.0),
        ];
        assert_eq!(
            cpu_utilization(&now, &before),
            [(0, "idle", 0.5), (0, "user", 0.5)]
        );
        assert!(cpu_utilization(&now, &BTreeMap::new()).is_empty());
    }

    #[test]
    fn memory_states_add_up_to_the_total_on_both_platforms() {
        let linux = linux_reading().memory.unwrap();
        let mac = Memory {
            cached: None,
            buffers: None,
            ..linux.clone()
        };
        for memory in [linux, mac] {
            let states = memory_states(&memory, 1000);
            assert_eq!(states[0].0, "used");
            assert_eq!(
                states.iter().map(|(_, bytes)| bytes).sum::<u64>(),
                1000,
                "{states:?}"
            );
        }
    }

    #[test]
    fn filesystem_usage_states_add_up_to_its_size() {
        let metrics = linux_reading().metrics(&BTreeMap::new(), 2);
        let usage = by_name(&metrics)["system.filesystem.usage"];
        assert_eq!(points(usage).iter().map(value).sum::<f64>(), 1000.0);
    }

    /// Every metric and attribute is in the semantic conventions, current, with
    /// their unit, instrument and value type, except sigiro's own `sigiro.*`
    /// names and the load average, which only the Collector names.
    #[test]
    fn the_metrics_follow_the_semantic_conventions() {
        let registry = &*crate::otel_semconv::REGISTRY;
        let before = linux_reading().cpu_seconds();
        let mut reading = linux_reading();
        for time in &mut reading.cpu {
            time.seconds += 10.0;
        }
        let mut metrics = reading.metrics(&before, 2);
        metrics.push(updown(
            "sigiro.launchd.job.count",
            "{job}",
            vec![int(
                strings(&[("sigiro.launchd.domain", "gui/501")]),
                1,
                1,
                2,
            )],
        ));
        let mut checked = std::collections::BTreeSet::new();
        let check_attribute = |kv: &KeyValue, checked: &mut std::collections::BTreeSet<String>| {
            if kv.key.starts_with("sigiro.") {
                return;
            }
            let entry = registry
                .find("attribute", &kv.key)
                .unwrap_or_else(|| panic!("attribute {} is not in the conventions", kv.key));
            assert_eq!(entry.deprecated, None, "attribute {} is deprecated", kv.key);
            let kind = match kv.value.as_ref().and_then(|value| value.value.as_ref()) {
                Some(any_value::Value::StringValue(_)) => "string",
                Some(any_value::Value::IntValue(_)) => "int",
                other => panic!("attribute {} has value {other:?}", kv.key),
            };
            assert_eq!(
                entry.value_type.as_deref(),
                Some(kind),
                "attribute {}",
                kv.key
            );
            checked.insert(kv.key.clone());
        };
        for metric in &metrics {
            for point in points(metric) {
                for kv in &point.attributes {
                    check_attribute(kv, &mut checked);
                }
            }
            if metric.name.starts_with("sigiro.")
                || metric.name.starts_with("system.cpu.load_average.")
            {
                continue;
            }
            let entry = registry
                .find("metric", &metric.name)
                .unwrap_or_else(|| panic!("metric {} is not in the conventions", metric.name));
            assert_eq!(
                entry.deprecated, None,
                "metric {} is deprecated",
                metric.name
            );
            assert_eq!(
                entry.unit.as_deref(),
                Some(metric.unit.as_str()),
                "unit of {}",
                metric.name
            );
            let instrument = match metric.data.as_ref() {
                Some(metric::Data::Gauge(_)) => "gauge",
                Some(metric::Data::Sum(sum)) if sum.is_monotonic => "counter",
                Some(metric::Data::Sum(_)) => "updowncounter",
                other => panic!("metric {} is {other:?}", metric.name),
            };
            assert_eq!(
                entry.instrument.as_deref(),
                Some(instrument),
                "instrument of {}",
                metric.name
            );
        }
        for kv in &host_resource().attributes {
            check_attribute(kv, &mut checked);
        }
        assert!(checked.contains("cpu.logical_number") && checked.contains("os.type"));
        let names: Vec<_> = metrics.iter().map(|metric| metric.name.as_str()).collect();
        for expected in [
            "system.cpu.time",
            "system.cpu.utilization",
            "system.memory.usage",
            "system.memory.linux.available",
            "system.paging.utilization",
            "system.filesystem.utilization",
            "system.network.packet.dropped",
            "system.process.count",
            "system.uptime",
        ] {
            assert!(
                names.contains(&expected),
                "{expected} missing from {names:?}"
            );
        }
    }

    #[test]
    fn the_resource_uses_the_conventions_values() {
        assert_eq!(os_type("macos"), "darwin");
        assert_eq!(os_type("linux"), "linux");
        assert_eq!(host_arch("x86_64"), "amd64");
        assert_eq!(host_arch("aarch64"), "arm64");
        let release = "NAME=\"Ubuntu\"\nVERSION_ID=\"24.04\"\nPRETTY_NAME=\"Ubuntu 24.04.1 LTS\"\nID=ubuntu\n";
        assert_eq!(
            parse_os_release(release),
            (
                Some("Ubuntu".into()),
                Some("24.04".into()),
                Some("Ubuntu 24.04.1 LTS".into())
            )
        );
    }

    #[test]
    fn a_domain_s_first_sample_lists_its_running_jobs() {
        let jobs = BTreeMap::from([
            ("running".to_string(), job(7)),
            ("idle".to_string(), Job::default()),
        ]);
        let kinds: Vec<_> = changes(None, &jobs)
            .iter()
            .map(|change| (change.label, change.kind))
            .collect();
        assert_eq!(kinds, [("running", "seen")]);
    }

    #[test]
    fn only_jobs_that_started_stopped_or_restarted_change() {
        let killed = Exit {
            signal: Some(9),
            ..Exit::default()
        };
        let before = BTreeMap::from([
            ("kept".to_string(), job(1)),
            ("restarted".to_string(), job(2)),
            ("stopped".to_string(), job(3)),
            ("idle".to_string(), Job::default()),
        ]);
        let after = BTreeMap::from([
            ("kept".to_string(), job(1)),
            ("restarted".to_string(), job(20)),
            (
                "stopped".to_string(),
                Job {
                    pid: None,
                    last_exit: killed.clone(),
                },
            ),
            ("idle".to_string(), Job::default()),
            ("new".to_string(), job(4)),
        ]);
        let none = Exit::default();
        assert_eq!(
            changes(Some(&before), &after),
            [
                Change {
                    label: "new",
                    kind: "started",
                    pid: Some(4),
                    previous_pid: None,
                    last_exit: Some(&none),
                },
                Change {
                    label: "restarted",
                    kind: "restarted",
                    pid: Some(20),
                    previous_pid: Some(2),
                    last_exit: Some(&none),
                },
                Change {
                    label: "stopped",
                    kind: "stopped",
                    pid: None,
                    previous_pid: Some(3),
                    last_exit: Some(&killed),
                },
            ]
        );
    }

    #[test]
    fn a_change_is_a_log_record_sigiro_stores() {
        let exit = Exit {
            signal: Some(15),
            ..Exit::default()
        };
        let change = Change {
            label: "com.apple.container.apiserver",
            kind: "restarted",
            pid: Some(7),
            previous_pid: Some(6),
            last_exit: Some(&exit),
        };
        let record = change.record("gui/501", 1);
        assert_eq!(record.event_name, "sigiro.launchd.job.change");
        assert!(
            record
                .attributes
                .iter()
                .any(|kv| kv.key == "sigiro.launchd.job.last_exit.signal")
        );
        let request = ExportLogsServiceRequest {
            resource_logs: vec![ResourceLogs {
                resource: Some(host_resource()),
                scope_logs: vec![ScopeLogs {
                    scope: Some(scope()),
                    log_records: vec![record],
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

    /// The extensions are linked and read this machine, and two samples make
    /// an export sigiro stores, with utilization from the second.
    #[test]
    fn a_host_sample_is_a_metrics_export_sigiro_stores() {
        let mut sampler = Sampler::new().expect("the host extensions load");
        let first = Reading::read(&sampler.conn);
        assert!(first.boot.is_some() && first.load.is_some() && first.memory.is_some());
        assert!(
            !first.cpu.is_empty() && !first.processes.is_empty() && !first.filesystems.is_empty()
        );
        sampler.cpu = first.cpu_seconds();
        std::thread::sleep(Duration::from_millis(200));
        let reading = Reading::read(&sampler.conn);
        let metrics = metrics_export(
            &sampler.resource,
            reading.metrics(&sampler.cpu, unix_nanos(SystemTime::now())),
        );
        let names: Vec<&str> = metrics.resource_metrics[0].scope_metrics[0]
            .metrics
            .iter()
            .map(|metric| metric.name.as_str())
            .collect();
        for expected in [
            "system.cpu.time",
            "system.memory.usage",
            "system.filesystem.usage",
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

    /// The sampler's instance reads no files, and its settings cannot change.
    #[test]
    fn the_sampler_s_instance_is_locked_down() {
        let sampler = Sampler::new().expect("the host extensions load");
        for sql in [
            "SELECT * FROM read_text('/etc/hosts')",
            "SET disabled_filesystems = ''",
            "SET autoload_known_extensions = true",
        ] {
            assert!(sampler.conn.execute_batch(sql).is_err(), "{sql} ran");
        }
    }
}
