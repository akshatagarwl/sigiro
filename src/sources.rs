//! Telemetry sources: OpenTelemetry receivers running inside `sigiro serve`.
//!
//! sigiro embeds the [OTAP dataflow engine], the OpenTelemetry project's Rust
//! pipeline engine, as a library. `SIGIRO_SOURCES` names an engine
//! configuration (`otel_dataflow/v1` YAML, the engine's own format): its
//! receivers (`syslog_cef`, `prometheus`, and on Linux `filelog` and
//! `journald`) feed pipelines that end in sigiro's exporter,
//! `urn:sigiro:exporter:store`, which stores every batch through the same
//! path as an OTLP/HTTP request:
//!
//! ```yaml
//! nodes:
//!   syslog:
//!     type: receiver:syslog_cef
//!     config: { protocol: { udp: { listening_addr: "127.0.0.1:5140" } } }
//!   store:
//!     type: urn:sigiro:exporter:store
//!     config: { project: default }
//! connections:
//!   - { from: syslog, to: store }
//! ```
//!
//! The engine runs on its own threads with its own single-threaded runtimes.
//! The exporter encodes each batch as an OTLP export request and hands it
//! over a bounded channel to a task on sigiro's runtime, which stores it and
//! answers. The exporter acks the batch only once it is stored and nacks it
//! otherwise, so the engine's retry and durable-buffer processors see real
//! outcomes, and a slow writer slows the receivers instead of queueing
//! without bound.
//!
//! Importing `otel_arrow_dfe_core_nodes` links its receivers, whose
//! factories register with the engine through `linkme`.
//!
//! sigiro adds one controller extension of its own to the configuration,
//! which shuts every pipeline down when sigiro stops, before the writers
//! drain. The engine never handles signals itself.
//!
//! The configuration file decides which files the receivers read and which
//! ports they open, as the user running sigiro, so it is read only from a
//! file owned by that user and not writable by group or others. Nothing
//! reachable over HTTP, MCP or the dashboard can change it: sigiro turns off
//! the engine's admin HTTP server (unauthenticated, able to stop and
//! reconfigure pipelines) whatever the file says.
//!
//! [OTAP dataflow engine]: https://github.com/open-telemetry/otel-arrow/tree/main/rust/otap-dataflow

use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use async_trait::async_trait;
use axum::body::Bytes;
use camino::{Utf8Path, Utf8PathBuf};
use futures::StreamExt as _;
use futures::stream::FuturesUnordered;
use linkme::distributed_slice;
use otel_arrow_dfe_config::SignalType;
use otel_arrow_dfe_config::engine::{HttpAdminSettings, OtelDataflowSpec};
use otel_arrow_dfe_config::extension::ExtensionUserConfig;
use otel_arrow_dfe_config::node::NodeUserConfig;
use otel_arrow_dfe_controller::{Controller, ControllerExtensionRegistry, ControllerRunOptions};
use otel_arrow_dfe_engine::config::ExporterConfig;
use otel_arrow_dfe_engine::context::PipelineContext;
use otel_arrow_dfe_engine::control::{AckMsg, NackMsg, NodeControlMsg};
use otel_arrow_dfe_engine::error::{Error as EngineError, ExporterErrorKind};
use otel_arrow_dfe_engine::exporter::ExporterWrapper;
use otel_arrow_dfe_engine::local::exporter::{EffectHandler, Exporter};
use otel_arrow_dfe_engine::message::{ExporterInbox, Message};
use otel_arrow_dfe_engine::node::NodeId;
use otel_arrow_dfe_engine::terminal_state::TerminalState;
use otel_arrow_dfe_engine::wiring_contract::WiringContract;
use otel_arrow_dfe_engine::{ConsumerEffectHandlerExtension, ExporterFactory};
use otel_arrow_dfe_otap::OTAP_EXPORTER_FACTORIES;
use otel_arrow_dfe_otap::OTAP_PIPELINE_FACTORY;
use otel_arrow_dfe_otap::pdata::{OtapPdata, PdataEffectHandlerExtension};
use otel_arrow_dfe_pdata_codec::{EncodePolicy, PdataEncoding};
use serde::Deserialize;
use tokio::sync::{mpsc, oneshot, watch};

use crate::inserter::MsgRouter;

use otel_arrow_dfe_core_nodes as _;

/// The type of sigiro's exporter node in an engine configuration.
pub const STORE_EXPORTER_URN: &str = "urn:sigiro:exporter:store";

/// The type and id of the controller extension sigiro adds to stop the engine.
const STOP_EXTENSION_URN: &str = "urn:sigiro:extension:stop";
const STOP_EXTENSION_ID: &str = "sigiro_stop";

/// Batches waiting to be stored, across all exporter nodes. A full queue
/// makes the exporters wait, which slows the receivers.
const QUEUE: usize = 64;

/// Seconds each pipeline gets to drain when sigiro stops.
const STOP_TIMEOUT_SECS: u64 = 10;

/// One encoded export waiting to be stored, and where to send the outcome.
struct Export {
    project: String,
    signal: SignalType,
    body: Bytes,
    stored: oneshot::Sender<Result<()>>,
}

/// The queue from the exporters to the store task. The engine creates
/// exporters from static factories, which cannot capture state, so the
/// running instance puts its queue here before the engine starts and takes it
/// back once the engine has stopped, which closes the queue.
static QUEUE_TX: Mutex<Option<mpsc::Sender<Export>>> = Mutex::new(None);

fn queue_slot() -> std::sync::MutexGuard<'static, Option<mpsc::Sender<Export>>> {
    QUEUE_TX
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Running sources. Dropping it does not stop them; call [`Sources::stop`].
pub struct Sources {
    stop: watch::Sender<bool>,
    engine: std::thread::JoinHandle<Result<()>>,
    store: tokio::task::JoinHandle<()>,
}

/// The path `SIGIRO_SOURCES` names, or `None` when it is unset.
pub fn configured() -> Result<Option<Utf8PathBuf>> {
    match crate::config::SOURCES.value() {
        Ok(path) if path.trim().is_empty() => Ok(None),
        Ok(path) => Ok(Some(Utf8PathBuf::from(path))),
        Err(_) => Ok(None),
    }
}

/// Start the pipelines in `config`, storing what they receive through
/// `router`. Fails before anything starts if the file is unsafe or invalid.
pub fn start(router: Arc<MsgRouter>, config: &Utf8Path) -> Result<Sources> {
    check_permissions(config)?;
    let mut spec = OtelDataflowSpec::from_file(config.as_std_path())
        .map_err(|error| anyhow::anyhow!("{config}: {error}"))?;
    add_stop_extension(&mut spec)?;
    spec.engine.http_admin = Some(HttpAdminSettings {
        enabled: false,
        ..HttpAdminSettings::default()
    });

    let (stop, stop_rx) = watch::channel(false);
    let mut extensions = ControllerExtensionRegistry::default();
    extensions.register(
        STOP_EXTENSION_URN.into(),
        move |context| {
            let mut stop_rx = stop_rx.clone();
            let control_plane = Arc::clone(&context.control_plane);
            Ok(Box::new(move |cancelled| {
                Box::pin(async move {
                    tokio::select! {
                        _ = stop_rx.wait_for(|stop| *stop) => {
                            control_plane
                                .shutdown_all(STOP_TIMEOUT_SECS)
                                .map_err(|error| format!("stopping sources: {error:?}"))?;
                        }
                        () = cancelled.cancelled() => {}
                    }
                    Ok(())
                })
            }))
        },
        |_| Ok(()),
    );

    let controller = Controller::new(&OTAP_PIPELINE_FACTORY);
    controller
        .validate_engine_components(&spec)
        .map_err(|error| anyhow::anyhow!("{config}: {error}"))?;

    let (queue_tx, queue_rx) = mpsc::channel(QUEUE);
    {
        let mut slot = queue_slot();
        anyhow::ensure!(slot.is_none(), "telemetry sources are already running");
        *slot = Some(queue_tx);
    }
    let store = tokio::spawn(store(router, queue_rx));

    let options = ControllerRunOptions {
        extensions,
        ..ControllerRunOptions::default()
    };
    let engine = std::thread::Builder::new()
        .name("sigiro-sources".into())
        .spawn(move || {
            controller
                .run_till_shutdown_with_options(spec, options)
                .map_err(|error| anyhow::anyhow!("telemetry sources failed: {error}"))
        })
        .context("failed to start the telemetry sources thread")?;
    tracing::info!("telemetry sources: running the pipelines in {config}");
    Ok(Sources {
        stop,
        engine,
        store,
    })
}

impl Sources {
    /// Drain and stop every pipeline, then the store task. Call before the
    /// writers stop, so the last batches are stored.
    ///
    /// The exporters stop with the engine, so taking the queue's last sender
    /// afterwards closes it, and the store task ends once it is empty.
    pub async fn stop(self) -> Result<()> {
        if self.stop.send(true).is_err() {
            tracing::debug!("telemetry sources were already stopping");
        }
        let engine = self.engine;
        let result = tokio::task::spawn_blocking(move || engine.join())
            .await
            .context("telemetry sources thread did not stop");
        queue_slot().take();
        let result = result?.map_err(|_| anyhow::anyhow!("telemetry sources thread panicked"))?;
        self.store
            .await
            .context("telemetry sources store task failed")?;
        result
    }
}

/// Store each export and report the outcome to the exporter that sent it.
/// Exports are stored concurrently, so the writer commits those that arrive
/// together as one; each exporter's `max_in_flight` bounds how many there are.
async fn store(router: Arc<MsgRouter>, mut queue: mpsc::Receiver<Export>) {
    let mut storing = tokio::task::JoinSet::new();
    while let Some(export) = queue.recv().await {
        storing.spawn(store_one(Arc::clone(&router), export));
        while storing.try_join_next().is_some() {}
    }
    while storing.join_next().await.is_some() {}
}

async fn store_one(router: Arc<MsgRouter>, export: Export) {
    let project = export.project.as_str();
    let outcome = match export.signal {
        SignalType::Logs => crate::ingest::ingest_logs_proto(&router, project, export.body).await,
        SignalType::Metrics => {
            crate::ingest::ingest_metrics_proto(&router, project, export.body).await
        }
        SignalType::Traces => crate::ingest::ingest_traces_proto(&router, project, export.body)
            .await
            .map(|_| ()),
    };
    if export.stored.send(outcome).is_err() {
        tracing::debug!("telemetry source exporter stopped before its batch was stored");
    }
}

/// Refuse a configuration another user could have written or could change.
fn check_permissions(config: &Utf8Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let metadata = std::fs::metadata(config)
            .with_context(|| format!("cannot read SIGIRO_SOURCES {config}"))?;
        // SAFETY: geteuid has no preconditions and cannot fail.
        let uid = unsafe { libc::geteuid() };
        anyhow::ensure!(
            metadata.uid() == uid,
            "SIGIRO_SOURCES {config} must belong to the user running sigiro"
        );
        anyhow::ensure!(
            metadata.mode() & 0o022 == 0,
            "SIGIRO_SOURCES {config} must not be writable by group or others (chmod 600)"
        );
    }
    Ok(())
}

/// Add sigiro's stop extension, refusing a configuration that already uses its id.
fn add_stop_extension(spec: &mut OtelDataflowSpec) -> Result<()> {
    let extensions = &mut spec.engine.controller.extensions;
    anyhow::ensure!(
        !extensions.contains_key(STOP_EXTENSION_ID),
        "the controller extension id {STOP_EXTENSION_ID:?} is reserved for sigiro"
    );
    let stop = ExtensionUserConfig {
        r#type: STOP_EXTENSION_URN.into(),
        description: Some("Stops the pipelines when sigiro stops".into()),
        config: serde_json::Value::Null,
    };
    *extensions = std::mem::take(extensions)
        .into_iter()
        .chain([(STOP_EXTENSION_ID.into(), Arc::new(stop))])
        .collect();
    Ok(())
}

/// Configuration of a `urn:sigiro:exporter:store` node.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoreConfig {
    /// The project to store into.
    #[serde(default = "default_project")]
    project: String,
    /// Batches this node keeps in flight to the writer before it stops taking
    /// more from its pipeline.
    #[serde(default = "default_max_in_flight")]
    max_in_flight: usize,
}

fn default_project() -> String {
    "default".to_string()
}

const fn default_max_in_flight() -> usize {
    16
}

fn parse_store_config(config: &serde_json::Value) -> Result<StoreConfig, String> {
    let config = if config.is_null() {
        serde_json::json!({})
    } else {
        config.clone()
    };
    let config: StoreConfig = serde_json::from_value(config).map_err(|error| error.to_string())?;
    if config.max_in_flight == 0 {
        return Err("max_in_flight must be at least 1".to_string());
    }
    Ok(config)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(extensions: &str) -> OtelDataflowSpec {
        let yaml = format!(
            "version: otel_dataflow/v1\nengine: {{{extensions}}}\ngroups:\n  default:\n    pipelines:\n      p:\n        nodes:\n          s:\n            type: receiver:syslog_cef\n            config: {{ protocol: {{ udp: {{ listening_addr: '127.0.0.1:0' }} }} }}\n          store:\n            type: {STORE_EXPORTER_URN}\n        connections:\n          - {{ from: s, to: store }}\n"
        );
        OtelDataflowSpec::from_yaml(&yaml).expect("valid spec")
    }

    #[test]
    fn store_config_defaults_to_the_default_project() {
        let config = parse_store_config(&serde_json::Value::Null).unwrap();
        assert_eq!(config.project, "default");
        let config = parse_store_config(&serde_json::json!({"project": "edge"})).unwrap();
        assert_eq!(config.project, "edge");
    }

    #[test]
    fn store_config_refuses_unknown_keys() {
        let error = parse_store_config(&serde_json::json!({"projetc": "edge"})).unwrap_err();
        assert!(error.contains("projetc"), "{error}");
        let error = parse_store_config(&serde_json::json!({"max_in_flight": 0})).unwrap_err();
        assert!(error.contains("at least 1"), "{error}");
    }

    #[test]
    fn the_stop_extension_is_added_once() {
        let mut spec = spec("");
        add_stop_extension(&mut spec).unwrap();
        let stop = spec
            .engine
            .controller
            .extensions
            .get(STOP_EXTENSION_ID)
            .unwrap();
        assert_eq!(stop.r#type.as_str(), STOP_EXTENSION_URN);
        let error = add_stop_extension(&mut spec).unwrap_err();
        assert!(error.to_string().contains("reserved"), "{error}");
    }

    #[test]
    fn the_engine_accepts_the_store_exporter() {
        let mut spec = spec("");
        add_stop_extension(&mut spec).unwrap();
        Controller::new(&OTAP_PIPELINE_FACTORY)
            .validate_engine_components(&spec)
            .expect("syslog into the store exporter is a valid pipeline");
    }

    #[cfg(unix)]
    #[test]
    fn configs_others_can_write_are_refused() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = Utf8PathBuf::from_path_buf(dir.path().join("sources.yaml")).unwrap();
        std::fs::write(&path, "").unwrap();
        for (mode, ok) in [(0o600, true), (0o644, true), (0o620, false), (0o602, false)] {
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
            assert_eq!(check_permissions(&path).is_ok(), ok, "mode {mode:o}");
        }
    }
}

/// sigiro's exporter: stores every batch it receives. It keeps up to
/// `max_in_flight` batches handed to the store task and not yet stored, so
/// the writer commits them together, and waits for room in the queue, so a
/// writer that falls behind slows the receivers.
struct StoreExporter {
    config: StoreConfig,
}

#[allow(unsafe_code)]
#[distributed_slice(OTAP_EXPORTER_FACTORIES)]
static STORE_EXPORTER: ExporterFactory<OtapPdata> = ExporterFactory {
    name: STORE_EXPORTER_URN,
    create:
        |_pipeline: PipelineContext,
         node: NodeId,
         node_config: Arc<NodeUserConfig>,
         exporter_config: &ExporterConfig,
         _capabilities: &otel_arrow_dfe_engine::capability::registry::Capabilities| {
            let config = parse_store_config(&node_config.config).map_err(|error| {
                otel_arrow_dfe_config::error::Error::InvalidUserConfig { error }
            })?;
            Ok(ExporterWrapper::local(
                StoreExporter { config },
                node,
                node_config,
                exporter_config,
            ))
        },
    context_declarations: None,
    wiring_contract: WiringContract::UNRESTRICTED,
    validate_config: |config| {
        parse_store_config(config)
            .map(|_| ())
            .map_err(|error| otel_arrow_dfe_config::error::Error::InvalidUserConfig { error })
    },
};

#[async_trait(?Send)]
impl Exporter<OtapPdata> for StoreExporter {
    async fn start(
        self: Box<Self>,
        mut inbox: ExporterInbox<OtapPdata>,
        effect_handler: EffectHandler<OtapPdata>,
    ) -> Result<TerminalState, EngineError> {
        let configuration_error = |error: String| EngineError::ExporterError {
            exporter: effect_handler.exporter_id(),
            kind: ExporterErrorKind::Configuration,
            error,
            source_detail: String::new(),
        };
        let queue = queue_slot()
            .clone()
            .ok_or_else(|| configuration_error("sigiro is not accepting source data".into()))?;
        let plan = effect_handler
            .resolve_encoding_plan(&PdataEncoding::OTLP, EncodePolicy::default())
            .map_err(|error| configuration_error(error.to_string()))?;

        let mut in_flight = FuturesUnordered::new();
        loop {
            let accepting = in_flight.len() < self.config.max_in_flight;
            let message = tokio::select! {
                biased;
                Some((pdata, outcome)) = in_flight.next(), if !in_flight.is_empty() => {
                    settle(&effect_handler, pdata, outcome).await?;
                    continue;
                }
                message = inbox.recv_when(accepting) => message?,
            };
            match message {
                Message::Control(NodeControlMsg::Shutdown { .. }) => {
                    while let Some((pdata, outcome)) = in_flight.next().await {
                        settle(&effect_handler, pdata, outcome).await?;
                    }
                    break;
                }
                Message::PData(pdata) => {
                    let signal = pdata.signal_type();
                    let (context, mut payload) = pdata.into_parts();
                    let body = match effect_handler.encode_owned(&mut payload, &plan).await {
                        Ok(body) => body,
                        Err(error) => {
                            let refused = OtapPdata::new(context, payload);
                            effect_handler
                                .notify_nack(NackMsg::new_permanent(error.to_string(), refused))
                                .await?;
                            continue;
                        }
                    };
                    let (stored, outcome) = oneshot::channel();
                    let export = Export {
                        project: self.config.project.clone(),
                        signal,
                        body,
                        stored,
                    };
                    let queued = queue.send(export).await.is_ok();
                    let pdata = OtapPdata::new(context, payload);
                    in_flight.push(async move {
                        let stopped = || Err(anyhow::anyhow!("sigiro stopped"));
                        let outcome = match queued {
                            true => outcome.await.unwrap_or_else(|_| stopped()),
                            false => stopped(),
                        };
                        (pdata, outcome)
                    });
                }
                _ => {}
            }
        }
        Ok(TerminalState::default())
    }
}

/// Ack a stored batch, or nack one sigiro could not store so the engine can
/// retry it.
async fn settle(
    effect_handler: &EffectHandler<OtapPdata>,
    pdata: OtapPdata,
    outcome: Result<()>,
) -> Result<(), EngineError> {
    match outcome {
        Ok(()) => effect_handler.notify_ack(AckMsg::new(pdata)).await,
        Err(error) => {
            effect_handler
                .notify_nack(NackMsg::new(format!("{error:#}"), pdata))
                .await
        }
    }
}
