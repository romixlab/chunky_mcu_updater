//! Finds a node of a CAN bus again after it reset, by its unique id: its node id may differ in the bootloader (BOOT-6).

use std::time::Duration;

use anyhow::{Context, Result};
use chunky_ww_host::Reconnect;
use console::style;
use tokio::sync::broadcast::error::RecvError;
use tokio::time::{Instant, sleep, timeout_at};
use wire_weaver_cli::plugin::Selection;
use wire_weaver_client::can::discovery::{BusDiscovery, DiscoveryConfig, DiscoveryEvent, NodeId, UniqueId, node_info};
use wire_weaver_client::can::{CanBus, CanNodeId};
use wire_weaver_client::hub::Exclusive;
use wire_weaver_client::{ClientConfig, ClientMeta, DynClient};
use ww_chorus_api::Mode;
use ww_dfu::BootTarget;

/// How long a node may take to tell its unique id: its heartbeat comes once a second.
const NODE_INFO_WAIT: Duration = Duration::from_secs(4);

/// From the reboot call to the reset: before that the firmware about to reset still answers.
const RESET_WAIT: Duration = Duration::from_secs(1);

/// Between two tries to connect.
const RETRY: Duration = Duration::from_millis(200);

/// How long an application may take to start: its bootloader checks the image first and listens for a host.
const APPLICATION_WAIT: Duration = Duration::from_secs(8);

/// Between two looks at the node's heartbeat.
const LOOK: Duration = Duration::from_millis(100);

/// Shown to other programs that want the device meanwhile.
const PURPOSE: &str = "ww-chunky flash";

/// Follows one board on a bus.
pub(crate) struct CanReconnect {
    bus: CanBus,
    bus_name: String,
    /// The node the board had last.
    node: CanNodeId,
    /// `None`: the board does not tell it, and is expected under the same node id.
    unique_id: Option<UniqueId>,
    config: ClientConfig,
    meta: ClientMeta,
    /// Runs until the next reset: a bootloader without a node id of its own gets one from it, unless another host on
    /// the bus hands them out.
    discovery: Option<BusDiscovery>,
    /// The hub's claim on the board under a node id other than the selected one.
    claim: Option<Exclusive>,
}

impl CanReconnect {
    /// While the board still answers: reads its unique id. `None` when the selection is no node of a CAN bus.
    pub(crate) async fn new(selection: &Selection, meta: &ClientMeta) -> Result<Option<Self>> {
        let Some((bus_name, node)) = selection.can() else {
            return Ok(None);
        };
        let bus = CanBus::open_shared(bus_name)
            .await
            .with_context(|| format!("opening CAN bus {bus_name}"))?;
        let info = node_info(&bus, wire_id(node), NODE_INFO_WAIT).await;
        if info.is_none() {
            eprintln!(
                "{} node {} does not tell its unique id: it is expected under the same node id after the reset",
                style("note").yellow(),
                node.get()
            );
        }
        Ok(Some(Self {
            bus,
            bus_name: bus_name.to_owned(),
            node,
            unique_id: info.map(|info| info.unique_id),
            // the rest of the command runs on this connection: no clock steering on it (CLT-46)
            config: selection
                .client_config()
                .traits_only()
                .clock_sync(false)
                .client_meta(meta.clone()),
            meta: meta.clone(),
            discovery: None,
            claim: None,
        }))
    }

    /// The node id the board has now.
    async fn find(&mut self, deadline: Instant) -> Result<CanNodeId, String> {
        // a new roster: only what is heard after the reset counts
        self.discovery = None;
        let config = DiscoveryConfig::new().allocator(true);
        let (discovery, mut events) = BusDiscovery::start_with_events(&self.bus, config);
        let discovery = self.discovery.insert(discovery);
        let Some(unique_id) = self.unique_id else {
            return Ok(self.node);
        };
        loop {
            match timeout_at(deadline, events.recv()).await {
                Ok(Ok(DiscoveryEvent::Info { node, info })) if info.unique_id == unique_id => {
                    return node_address(node).ok_or_else(|| format!("the board has node id {node:?}, not one of CAN"));
                }
                // events were missed: ask everybody again
                Ok(Err(RecvError::Lagged(_))) => discovery.roll_call(),
                Ok(Ok(_)) => {}
                Ok(Err(RecvError::Closed)) => return Err(discovery.stop_reason()),
                Err(_) => {
                    return Err(format!(
                        "the board with unique id {} is not heard on CAN bus {}",
                        hex(&unique_id),
                        self.bus_name
                    ));
                }
            }
        }
    }

    /// Waits until the board at `node` tells that it left its bootloader, [`APPLICATION_WAIT`] at most: it takes a
    /// host that connects before that for a call to stay.
    async fn application_started(&self, node: CanNodeId, deadline: Instant) {
        let deadline = deadline.min(Instant::now() + APPLICATION_WAIT);
        while self.is_updating(node) && Instant::now() < deadline {
            sleep(LOOK).await;
        }
    }

    fn is_updating(&self, node: CanNodeId) -> bool {
        let roster = self.discovery.as_ref().map(BusDiscovery::roster).unwrap_or_default();
        roster
            .iter()
            .any(|member| member.node == wire_id(node) && member.heartbeat.mode == Mode::Update)
    }

    /// Takes the hub's exclusive claim on the board under its new node id.
    async fn claim(&mut self, node: CanNodeId) {
        if node == self.node {
            return;
        }
        self.node = node;
        let key = format!("can:{}:{}", self.bus_name, node.get());
        self.claim = match Exclusive::take(&key, &self.meta, PURPOSE).await {
            Ok(claim) => claim,
            Err(e) => {
                eprintln!("{} other programs may use the device: {e:#}", style("note").yellow());
                None
            }
        };
    }
}

impl Reconnect for CanReconnect {
    async fn reconnect(&mut self, into: BootTarget, timeout: Duration) -> Result<DynClient, String> {
        let deadline = Instant::now() + timeout;
        sleep(RESET_WAIT.min(timeout)).await;
        let node = self.find(deadline).await?;
        if into == BootTarget::App {
            self.application_started(node, deadline).await;
        }
        loop {
            let config = self.config.clone().can(self.bus_name.as_str(), node);
            match DynClient::from_config(config).connect().await {
                Ok(device) => {
                    self.claim(node).await;
                    return Ok(device);
                }
                Err(e) if Instant::now() >= deadline => return Err(format!("{e:#}")),
                Err(_) => sleep(RETRY).await,
            }
        }
    }
}

fn wire_id(node: CanNodeId) -> NodeId {
    NodeId(u32::from(node.get()).into())
}

fn node_address(node: NodeId) -> Option<CanNodeId> {
    u8::try_from(node.0.0).ok().and_then(CanNodeId::new)
}

fn hex(id: &UniqueId) -> String {
    id.0.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn node_ids_convert() {
        for id in [1, 16, 63] {
            let node = CanNodeId::new(id).unwrap();
            assert_eq!(node_address(wire_id(node)), Some(node));
        }
        assert_eq!(node_address(NodeId(300.into())), None);
    }
}
