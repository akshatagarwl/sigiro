//! The telemetry pipelines sigiro will run in its embedded OTAP dataflow
//! engine.
//!
//! [`harden`] is the only way to get a [`HardenedSpec`], and sigiro starts
//! the engine only from one. It parses an [`OwnerOnlyFile`] and refuses:
//!
//! - any exporter other than the ones the [`Policy`] names, so a pipeline
//!   cannot send what sigiro collects (agent sessions included) to anyone
//!   else. The engine's own observability pipeline, which carries its
//!   internal logs and metrics rather than collected data, has a separate
//!   list (by default it writes logs to stderr and drops metrics);
//! - any extension, at controller or pipeline level: the OpAMP extension
//!   would let a remote server reconfigure pipelines;
//! - a receiver whose listening address (a config key ending in `addr` or
//!   `address`) reaches beyond this machine and the tailnet.
//!
//! It also turns the engine's admin HTTP server off: it has no
//! authentication and can stop and reconfigure pipelines.

use std::net::SocketAddr;
use std::sync::Arc;

use otel_arrow_dfe_config::engine::{HttpAdminSettings, OtelDataflowSpec};
use otel_arrow_dfe_config::extension::ExtensionUserConfig;
use otel_arrow_dfe_config::node::{NodeKind, NodeUserConfig};
use serde_json::Value;

use crate::Refusal;
use crate::file::OwnerOnlyFile;

/// What [`harden`] allows.
#[derive(Clone, Copy, Debug)]
pub struct Policy<'a> {
    /// The exporter types pipelines may use; every other exporter is refused.
    pub exporters: &'a [&'a str],
    /// The exporter types the engine's observability pipeline may use.
    pub observability_exporters: &'a [&'a str],
    /// Refuse receivers whose configured address is not local. Only a debug
    /// build turns this off, so the check of the running process
    /// ([`crate::listeners`]) can be seen refusing a wide listener.
    pub check_listen_addresses: bool,
}

/// An engine configuration that passed [`harden`].
#[derive(Debug)]
pub struct HardenedSpec(OtelDataflowSpec);

impl HardenedSpec {
    /// Add a controller extension sigiro itself provides. `harden` refused
    /// every extension the file named, so this is the only way one gets in.
    pub fn add_controller_extension(&mut self, id: &'static str, extension: ExtensionUserConfig) {
        let extensions = &mut self.0.engine.controller.extensions;
        *extensions = std::mem::take(extensions)
            .into_iter()
            .chain([(id.into(), Arc::new(extension))])
            .collect();
    }

    pub fn into_spec(self) -> OtelDataflowSpec {
        self.0
    }
}

/// Parse `file` as an engine configuration and apply `policy`.
pub fn harden(file: &OwnerOnlyFile, policy: &Policy<'_>) -> Result<HardenedSpec, Refusal> {
    #[expect(
        clippy::disallowed_methods,
        reason = "the one place sigiro parses an engine configuration"
    )]
    let parsed = OtelDataflowSpec::from_yaml(file.contents());
    let mut spec = parsed.map_err(|error| Refusal::InvalidConfig {
        path: file.path().to_path_buf(),
        reason: error.to_string(),
    })?;

    no_extensions(spec.engine.controller.extensions.clone())?;
    no_extensions(spec.engine.observability.pipeline.extensions.clone())?;
    for (id, node) in spec.engine.observability.pipeline.nodes.clone() {
        let name = format!("observability/{id}");
        check_node(&name, &node, policy.observability_exporters, policy)?;
    }
    for (group_id, group) in &spec.groups {
        for (pipeline_id, pipeline) in &group.pipelines {
            if let Some((id, extension)) = pipeline.extension_iter().next() {
                return Err(extension_refusal(id, extension));
            }
            for (id, node) in pipeline.node_iter() {
                let name = format!("{group_id}/{pipeline_id}/{id}");
                check_node(&name, node, policy.exporters, policy)?;
            }
        }
    }

    spec.engine.http_admin = Some(HttpAdminSettings {
        enabled: false,
        ..HttpAdminSettings::default()
    });
    Ok(HardenedSpec(spec))
}

fn no_extensions<I, K>(extensions: I) -> Result<(), Refusal>
where
    I: IntoIterator<Item = (K, Arc<ExtensionUserConfig>)>,
    K: std::fmt::Display,
{
    match extensions.into_iter().next() {
        Some((id, extension)) => Err(extension_refusal(id, &extension)),
        None => Ok(()),
    }
}

fn extension_refusal(id: impl std::fmt::Display, extension: &ExtensionUserConfig) -> Refusal {
    Refusal::ExtensionNotAllowed {
        id: id.to_string(),
        urn: extension.r#type.as_str().to_string(),
    }
}

fn check_node(
    name: &str,
    node: &NodeUserConfig,
    exporters: &[&str],
    policy: &Policy<'_>,
) -> Result<(), Refusal> {
    let urn = node.r#type.as_str();
    match node.r#type.kind() {
        NodeKind::Exporter if !exporters.contains(&urn) => Err(Refusal::ExporterNotAllowed {
            node: name.to_string(),
            urn: urn.to_string(),
            allowed: exporters.join(", "),
        }),
        NodeKind::Receiver if policy.check_listen_addresses => check_addresses(name, &node.config),
        _ => Ok(()),
    }
}

/// Check every string under a key ending in `addr` or `address`, at any depth.
fn check_addresses(node: &str, config: &Value) -> Result<(), Refusal> {
    match config {
        Value::Object(map) => map.iter().try_for_each(|(key, value)| match value {
            Value::String(address) if key.ends_with("addr") || key.ends_with("address") => {
                check_address(&format!("receiver {node} {key}"), address)
            }
            other => check_addresses(node, other),
        }),
        Value::Array(items) => items
            .iter()
            .try_for_each(|item| check_addresses(node, item)),
        _ => Ok(()),
    }
}

fn check_address(what: &str, address: &str) -> Result<(), Refusal> {
    if let Ok(address) = address.parse::<SocketAddr>() {
        return crate::net::local_listener(what, address);
    }
    match address.rsplit_once(':') {
        Some(("localhost", port)) if port.parse::<u16>().is_ok() => Ok(()),
        _ => Err(Refusal::NotLocal {
            what: what.to_string(),
            address: format!("{address} (name an IP address)"),
        }),
    }
}
