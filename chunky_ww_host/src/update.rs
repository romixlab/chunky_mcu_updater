//! A whole update of a chunky node: what the node is, what it holds, the plan, the steps, the image check, the
//! reboot into the trial and the device's own confirm. A node of one slot takes the way of [`crate::in_place`].

use std::future::Future;
use std::time::Duration;

use chunky::ChunkHash;
use chunky::chips::PRESETS;
use chunky::descriptor::{DESCRIPTOR_LEN, ImageDescriptor, Scheme};
use chunky::geometry::FlashGeometry;
use chunky::manifest::{ChunkState as ManifestChunk, manifest_header, slot_digest};
use chunky::plan::PLAN_HEADER_LEN;
use chunky_server::image::read_descriptor_unverified;
use chunky_server::{
    ImageBuildError, ImageMeta, Manifest, Plan, PlanStats, PlanningError, Policy, Signer, build_image,
};
use wire_weaver::prelude::MaxLen;
use wire_weaver_client::CommonReply;
use wire_weaver_client::{CallError, DynClient, Error as ClientError};
use ww_dfu::{
    BootState, BootTarget, ChunkState, Error, LastResult, MAX_CHUNKS_PAGE, NodeInfoOwned, Profile, Seal, Slot,
    StageLimits, Target,
};

use ww_si::{Fixed, Index};

use crate::bulk::push_bulk;
use crate::client::Dfu;
use crate::in_place::flash_in_place;
use crate::plan_store::PlanStore;
use crate::push::{self, Counts, Start, Stopped, calls};
use crate::timing::Timeouts;
use crate::transfer::Transfer;
use crate::two_slots::stage_two_slots;

/// Why an update did not end with the new image running.
#[derive(Debug, thiserror::Error)]
pub enum UpdateError {
    /// The link failed (not a timeout the host retries).
    #[error("link: {0}")]
    Link(#[from] ClientError),
    /// The device does not implement a `ww_dfu` trait the update needs.
    #[error("the device does not implement {0}")]
    Unimplemented(String),
    /// The device refused a call for good.
    #[error("the device refused {call}: {error:?}")]
    Refused {
        /// What was called.
        call: &'static str,
        /// What the device answered.
        error: Error,
    },
    /// The device, or a hub in front of it, refused a call with a common error (`InUse`, `Busy`, ..).
    #[error("the device refused {call}: {error}")]
    Common {
        /// What was called.
        call: &'static str,
        /// What the device or the hub answered.
        error: CommonReply,
    },
    /// The device does not receive updates in its app: its updater is something else (a boot ROM).
    #[error(
        "the device's app does not receive updates (Profile::{profile:?}, no Stage): reboot it into its updater (a boot ROM: `ww dfu stm32 flash`, `ww dfu rp flash`)"
    )]
    NoStage {
        /// How the device switches images.
        profile: Profile,
    },
    /// No chip preset has the device's flash geometry: pass the geometry.
    #[error("no chip preset has geometry {0:#010x}: give the device's FlashGeometry")]
    UnknownGeometry(u32),
    /// The image is not for this device.
    #[error("the image is not for this device: {0}")]
    WrongImage(String),
    /// The image does not fit.
    #[error("{0}")]
    Build(#[from] ImageBuildError),
    /// No plan could be made.
    #[error("planning: {0}")]
    Planning(#[from] PlanningError),
    /// The plan was made again too often: the device keeps disagreeing with its own manifest.
    #[error("planned {0} times, the device still refuses a step")]
    Replans(u32),
    /// Too many replies were lost.
    #[error("{0} replies lost in a row")]
    Lost(u32),
    /// The device did not come back after a reset or a lost link.
    #[error("connecting again: {0}")]
    Reconnect(String),
    /// The device did not reach the state the host waited for.
    #[error("waited {waited:?} for {what}, the device is {state:?}")]
    Timeout {
        /// What the host waited for.
        what: &'static str,
        /// For how long.
        waited: Duration,
        /// The state at the end.
        state: BootState,
    },
    /// The update of a device with one slot stopped half way. The device does not run its application until an update
    /// finishes; it keeps its place, and so does the host with [`Options::plans`].
    #[error(
        "{0}. The device now waits in its bootloader and does not run its application. Run the same command again: it goes on from where it stopped"
    )]
    Waiting(Box<UpdateError>),
    /// The update of a device with two slots stopped before the new image was complete. What the second slot has of it
    /// stays there for the next update.
    #[error("{0}. The device still runs its old image. Run the same command again: it sends only what is missing")]
    StillOld(Box<UpdateError>),
    /// A device with two slots was lost after it was asked to check the new image, and its answer is not known.
    #[error(
        "{0}. The device was checking the new image: it still runs the old one, or has started the new one after a reset. Run the same command again, or look at its status"
    )]
    MayBeStaged(Box<UpdateError>),
    /// The device came back with an image that is neither the old nor the new one: somebody else updates it.
    #[error(
        "the device came back with another image than the old or the new one: it runs {}, {state:?}",
        .version.map_or("no valid image".to_string(), |v| format!("version {v}"))
    )]
    OtherImage {
        /// The version it runs.
        version: Option<u32>,
        /// Its boot state. `Staged`: the other image is the one that is staged.
        state: BootState,
    },
}

impl UpdateError {
    /// The link failed or lost too much: the same update may go on over a new connection.
    pub(crate) fn is_link_lost(&self) -> bool {
        matches!(
            self,
            UpdateError::Link(
                ClientError::Timeout
                    | ClientError::Disconnected
                    | ClientError::EventLoopNotRunning
                    | ClientError::RxDispatcherNotRunning
            ) | UpdateError::Lost(_)
        )
    }

    pub(crate) fn call(call: &'static str) -> impl Fn(CallError<Error>) -> UpdateError {
        move |e| match e {
            CallError::Device(error) => UpdateError::Refused { call, error },
            CallError::Common(error) => UpdateError::Common { call, error },
            CallError::Unimplemented { resource } => UpdateError::Unimplemented(resource.to_string()),
            CallError::Client(e) => UpdateError::Link(e),
        }
    }
}

impl From<Stopped> for UpdateError {
    fn from(stopped: Stopped) -> Self {
        let call = "a step";
        match stopped {
            Stopped::Replan(error) | Stopped::Device(error) => UpdateError::Refused { call, error },
            Stopped::NotKept => UpdateError::Refused {
                call: "a kept plan",
                error: Error::NoSession,
            },
            Stopped::Common(error) => UpdateError::Common { call, error },
            Stopped::Lost(n) => UpdateError::Lost(n),
            Stopped::Client(e) => UpdateError::Link(e),
            Stopped::Unimplemented => UpdateError::Unimplemented("ww_dfu::Stage".into()),
        }
    }
}

/// What happened, for a progress bar and a log. Nothing in here is needed to drive the update.
#[derive(Clone, Debug)]
pub enum Event<'a> {
    /// The node, as `UpdateNode::node` reports it.
    Node(&'a NodeInfoOwned),
    /// Chunk states read, of every slot.
    Inventory {
        /// Read so far.
        done: u32,
        /// Of.
        total: u32,
    },
    /// ACTIVE's manifest was known by its digest: only DFU was read.
    KnownActive,
    /// A plan was made.
    Planned {
        /// What it costs.
        stats: &'a PlanStats,
        /// Its steps.
        steps: u32,
        /// How many times it was made (1 the first time).
        attempt: u32,
    },
    /// The node had an unfinished session for this plan.
    Resumed {
        /// The step it goes on from.
        from: u32,
    },
    /// Steps sent, by the bytes of the plan they move.
    Sent {
        /// Bytes acknowledged.
        done: u64,
        /// Of.
        total: u64,
    },
    /// The node needs a new plan: it answered this.
    Replanning(Error),
    /// The node hashes the image and checks its seal.
    Verifying,
    /// The image is staged.
    Staged,
    /// The device was asked to reboot into the trial.
    Rebooting,
    /// The device is back, running this.
    Back(&'a NodeInfoOwned),
    /// The host waits for the device's own confirm.
    WaitingForConfirm,
    /// One slot: the application was asked to reboot into the updater.
    EnteringUpdater,
    /// The link was lost, the host connects again and goes on: with [`Event::Resumed`], with a new plan
    /// ([`Event::Planned`]), or with [`Event::Back`] or [`Event::Staged`] when the device needs nothing more.
    LinkLost,
    /// One slot: the new image is in and checked, the device was asked to start it.
    Starting,
}

/// How the host updates.
#[derive(Clone, Debug, Default)]
pub struct Options {
    /// The device's layout, when no chip preset has its geometry id.
    pub geometry: Option<FlashGeometry>,
    /// The planner's choices.
    pub policy: Policy,
    /// Waiting times; by default from the geometry ([`Timeouts::for_geometry`]).
    pub timeouts: Option<Timeouts>,
    /// Steps outstanding at most, below the node's own `StageLimits::in_flight`.
    pub in_flight: Option<u8>,
    /// Times the host plans again before it gives up (default 3).
    pub max_replans: Option<u32>,
    /// Lost replies in a row before it gives up (default 8). As many lost links in a row, none of which left less to
    /// send than before, end the update too.
    pub max_lost: Option<u32>,
    /// Time the host spends without the device in one update, all lost links together, before it gives up. By default
    /// 10 minutes for a device of two slots and no limit for one of one slot, which has no application to run
    /// meanwhile. One search takes [`Timeouts::reboot`] at most.
    pub max_offline: Option<Duration>,
    /// How the plan travels.
    pub delivery: Delivery,
    /// Where the plan of an update in place is kept, for a host process that goes on after this one stopped. `None`:
    /// the plan lives as long as the call.
    pub plans: Option<PlanStore>,
}

impl Options {
    pub(crate) fn max_replans(&self) -> u32 {
        self.max_replans.unwrap_or(3)
    }

    pub(crate) fn max_lost(&self) -> u32 {
        self.max_lost.unwrap_or(8)
    }
}

/// How the host sends to one node ([`Node::sending`]).
#[derive(Clone, Copy, Debug)]
pub(crate) struct Sending {
    /// The plan goes in one stream.
    bulk: bool,
    in_flight: u8,
    max_piece: usize,
    pub(crate) max_lost: u32,
}

/// How the plan travels to the node.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Delivery {
    /// The plan in one stream when the node offers `StageBulk` and the link's round trip is [`BULK_RTT`] or more,
    /// else steps.
    #[default]
    Auto,
    /// One call per step (`Stage`), up to `in_flight` outstanding.
    Steps,
    /// The plan in one stream (`StageBulk`); steps when the node does not offer it.
    Bulk,
}

/// A link whose round trip takes this long gets the plan in one stream ([`Delivery::Auto`]): a step per round
/// trip, even `in_flight` of them, would leave it idle most of the time (LoRa, LTE-M, CAN through a gateway).
pub const BULK_RTT: Duration = Duration::from_millis(20);

/// The layout of a node with this geometry id, from the chip presets.
pub fn preset_geometry(id: u32) -> Option<&'static FlashGeometry> {
    PRESETS.iter().map(|(_, g)| *g).find(|g| g.id() == id)
}

/// The scheme a node checks seals with, as chunky names it.
pub fn scheme(seal: Seal) -> Scheme {
    match seal {
        Seal::Unsigned => Scheme::Unsigned,
        Seal::Ed25519 => Scheme::Ed25519,
    }
}

/// What a sealed image is for, checked against the node before anything is sent: product, geometry, seal scheme
/// and length. The node checks it all again (and the seal); this only saves a session that cannot succeed.
pub fn check_image(
    image: &[u8],
    node: &NodeInfoOwned,
    geometry: &FlashGeometry,
) -> Result<ImageDescriptor, UpdateError> {
    let wrong = |what: String| UpdateError::WrongImage(what);
    if image.len() != geometry.active.len as usize {
        return Err(wrong(format!(
            "{} bytes, ACTIVE is {} (seal the payload for this layout)",
            image.len(),
            geometry.active.len
        )));
    }
    let raw: &[u8; DESCRIPTOR_LEN] = image.last_chunk().expect("as long as ACTIVE");
    let info = read_descriptor_unverified(raw).map_err(|e| wrong(format!("no chunky descriptor: {e:?}")))?;
    if info.geometry_id != node.geometry.0 {
        return Err(wrong(format!(
            "geometry {:#010x}, the device has {:#010x}",
            info.geometry_id, node.geometry.0
        )));
    }
    let node_product = node_product(node);
    if node_product != 0 && info.product_id != node_product {
        return Err(wrong(format!(
            "product {}, the device is product {node_product}",
            info.product_id
        )));
    }
    if info.scheme != scheme(node.seal) {
        return Err(wrong(format!(
            "sealed {:?}, the device checks {:?}",
            info.scheme,
            scheme(node.seal)
        )));
    }
    Ok(info)
}

/// What to seal a payload with for a node: the node's product and scheme unless given, and refused when given and
/// different.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SealFor {
    /// Product id; the node's by default.
    pub product_id: Option<u32>,
    /// Release version; the running version + 1 by default.
    pub version: Option<u32>,
    /// Anti-rollback counter; the node's floor by default (never below it).
    pub security_counter: Option<u32>,
}

/// Seals `payload` for the node: the image a plan can be made of. `signer` must be of the node's scheme.
pub fn seal_for_node(
    payload: &[u8],
    node: &NodeInfoOwned,
    geometry: &FlashGeometry,
    meta: SealFor,
    signer: &Signer,
) -> Result<Vec<u8>, UpdateError> {
    let wrong = |what: String| UpdateError::WrongImage(what);
    let want = scheme(node.seal);
    if signer.trust().scheme() != want {
        return Err(wrong(format!(
            "the device checks {want:?} seals, the key given seals {:?}",
            signer.trust().scheme()
        )));
    }
    let node_product = node_product(node);
    let product_id = match meta.product_id {
        Some(p) if node_product != 0 && p != node_product => {
            return Err(wrong(format!(
                "product {p} given, the device is product {node_product}"
            )));
        }
        Some(p) => p,
        None => node_product,
    };
    let running_version = node.app.map_or(0, |app| app.version.0);
    let meta = ImageMeta {
        product_id,
        version: meta.version.unwrap_or(running_version.wrapping_add(1)),
        security_counter: meta.security_counter.unwrap_or(node.security_floor.0),
    };
    Ok(build_image(payload, geometry, &meta, signer)?)
}

/// How an update ended.
#[derive(Clone, Debug)]
pub struct Report {
    /// The node at the end.
    pub node: NodeInfoOwned,
    /// What the plan cost.
    pub stats: PlanStats,
    /// Plans made (1 without a replan).
    pub plans: u32,
    /// Step calls.
    pub counts: Counts,
}

impl Report {
    /// The node's own account of the update.
    pub fn last_result(&self) -> LastResult {
        self.node.last_result
    }
}

/// Reconnects to the same device after it reset or its link was lost: by serial number on USB, by unique id on a CAN
/// bus (its node id may differ in the bootloader), by address on a network, by path in process. The device may take a
/// while; `timeout` is how long the host waits in all.
pub trait Reconnect {
    /// The device, connected again.
    ///
    /// `into` is what it was asked to run. A bootloader may take a host that connects early for a call to stay, so
    /// for [`BootTarget::App`] the host connects once the application is there, where the link can tell.
    fn reconnect(&mut self, into: BootTarget, timeout: Duration) -> impl Future<Output = Result<DynClient, String>>;
}

/// The first call's timeout before the layout is known: an STM32H7 sector erase and the link.
const BOOT_CALL_UNKNOWN: Duration = Duration::from_secs(6);

/// A read that changes nothing on the node (`node`, `limits`, `chunks`) is asked again this often when its reply is
/// lost, on a link that loses some.
const READ_ATTEMPTS: u32 = 4;

/// An error that may be a lost request or reply.
trait Lost {
    fn lost(&self) -> bool;
}

impl Lost for ClientError {
    fn lost(&self) -> bool {
        matches!(self, ClientError::Timeout)
    }
}

impl<E> Lost for CallError<E> {
    fn lost(&self) -> bool {
        matches!(self, CallError::Client(ClientError::Timeout))
    }
}

/// `call` again while its reply is lost, [`READ_ATTEMPTS`] times at most: for calls that change nothing.
async fn read<T, E: Lost, F: Future<Output = Result<T, E>>>(mut call: impl FnMut() -> F) -> Result<T, E> {
    let mut attempt = 1;
    loop {
        match call().await {
            Err(e) if e.lost() && attempt < READ_ATTEMPTS => attempt += 1,
            done => return done,
        }
    }
}

/// A node's `ww_dfu` traits with what the host learnt of it.
pub struct Node {
    /// The trait clients.
    pub dfu: Dfu,
    /// The node as it last reported.
    pub info: NodeInfoOwned,
    /// Its layout.
    pub geometry: FlashGeometry,
    /// Waiting times.
    pub timeouts: Timeouts,
}

impl Node {
    /// Reads `UpdateNode::node` and finds the layout (`geometry`, else the chip preset with the node's geometry id).
    pub async fn open(
        device: &DynClient,
        geometry: Option<FlashGeometry>,
        timeouts: Option<Timeouts>,
    ) -> Result<Self, UpdateError> {
        let dfu = Dfu::new(device);
        // the first request after a reboot may meet the trial's confirm erasing STATE
        let first = timeouts.map_or(BOOT_CALL_UNKNOWN, |t| t.boot_call());
        let info = read(|| dfu.node.node().with_timeout(first).call())
            .await
            .map_err(UpdateError::Link)?;
        let geometry = match geometry {
            Some(g) if g.id() != info.geometry.0 => {
                return Err(UpdateError::WrongImage(format!(
                    "the geometry given is {:#010x}, the device has {:#010x}",
                    g.id(),
                    info.geometry.0
                )));
            }
            Some(g) => g,
            None => *preset_geometry(info.geometry.0).ok_or(UpdateError::UnknownGeometry(info.geometry.0))?,
        };
        let timeouts = timeouts.unwrap_or_else(|| Timeouts::for_geometry(&geometry));
        Ok(Self {
            dfu,
            info,
            geometry,
            timeouts,
        })
    }

    /// `UpdateNode::node` again.
    pub async fn refresh(&mut self) -> Result<&NodeInfoOwned, UpdateError> {
        let timeout = self.timeouts.boot_call();
        self.info = read(|| self.dfu.node.node().with_timeout(timeout).call())
            .await
            .map_err(UpdateError::Link)?;
        Ok(&self.info)
    }

    /// `BootControl::boot_state`. A lost reply is asked again; a device that reset fails with
    /// `Link(Disconnected)`.
    pub async fn boot_state(&mut self) -> Result<BootState, UpdateError> {
        let timeout = self.timeouts.boot_call();
        let boot = &self.dfu.boot;
        read(|| async move {
            // On a link that went down (the device reset) a call waits for a reconnect instead of timing out
            // (wire_weaver CLT-36): the host's own deadline, for the poll that notices the reset.
            match tokio::time::timeout(2 * timeout, boot.boot_state().with_timeout(timeout).call()).await {
                Ok(state) => state,
                Err(_) => Err(ClientError::Disconnected),
            }
        })
        .await
        .map_err(UpdateError::Link)
    }

    /// `BootControl::confirm`: keep the running image.
    pub async fn confirm(&mut self) -> Result<(), UpdateError> {
        self.dfu
            .boot
            .confirm()
            .with_timeout(self.timeouts.boot_call())
            .call()
            .await
            .map_err(UpdateError::call("BootControl::confirm"))
    }

    /// `BootControl::revert`: give up the trial image (the previous one runs after the next reset), or withdraw a
    /// staged one.
    pub async fn revert(&mut self) -> Result<(), UpdateError> {
        self.dfu
            .boot
            .revert()
            .with_timeout(self.timeouts.boot_call())
            .call()
            .await
            .map_err(UpdateError::call("BootControl::revert"))
    }

    /// `BootControl::reboot`. A reply lost to the reset itself counts as done.
    pub async fn reboot(&mut self, into: BootTarget) -> Result<(), UpdateError> {
        match self
            .dfu
            .boot
            .reboot(into)
            .with_timeout(self.timeouts.boot_call())
            .call()
            .await
        {
            Ok(()) | Err(CallError::Client(ClientError::Timeout | ClientError::Disconnected)) => Ok(()),
            Err(e) => Err(UpdateError::call("BootControl::reboot")(e)),
        }
    }

    /// The chunk states of one slot, page by page.
    pub async fn read_slot(
        &mut self,
        slot: Slot,
        progress: &mut dyn FnMut(u32),
    ) -> Result<Vec<ManifestChunk>, UpdateError> {
        let chunks = self.geometry.chunks() as usize;
        let mut states = Vec::with_capacity(chunks);
        while states.len() < chunks {
            let first = states.len() as u16;
            let count = (chunks - states.len()).min(MAX_CHUNKS_PAGE) as u16;
            let timeout = self.timeouts.call;
            let page = read(|| {
                self.dfu
                    .inventory
                    .chunks(slot, Index::new(first), Fixed::new(count))
                    .with_timeout(timeout)
                    .call()
            })
            .await
            .map_err(UpdateError::call("Inventory::chunks"))?;
            if page.is_empty() {
                return Err(UpdateError::Refused {
                    call: "Inventory::chunks",
                    error: Error::OutOfRange,
                });
            }
            states.extend(page.iter().take(chunks - states.len()).map(|state| match *state {
                ChunkState::Hash(hash) => ManifestChunk::Hash(ChunkHash(hash)),
                ChunkState::Blank => ManifestChunk::Blank,
                ChunkState::Unreadable => ManifestChunk::Unreadable,
            }));
            progress(page.len() as u32);
        }
        Ok(states)
    }

    /// The node's manifest: both slots over `Inventory::chunks`, or only DFU when the node's ACTIVE digest is that
    /// of `known_active` (the chunks of an image the host has, e.g. the release it planned the last update for). A
    /// node of one slot is read once, and the slot is both halves of the manifest.
    pub async fn read_manifest(
        &mut self,
        known_active: Option<&[ManifestChunk]>,
        progress: &mut dyn FnMut(Event<'_>),
    ) -> Result<Manifest, UpdateError> {
        let header = manifest_header(&self.geometry, scheme(self.info.seal));
        let chunks = self.geometry.chunks();
        let known = known_active.filter(|states| {
            self.info
                .manifest_digest
                .is_some_and(|d| d == slot_digest(&header, states.iter().copied()))
        });
        let in_place = self.geometry.in_place();
        let slots = u32::from(known.is_none()) + u32::from(!in_place);
        let total = slots * chunks;
        let mut done = 0;
        let active = match known {
            Some(states) => {
                progress(Event::KnownActive);
                states.to_vec()
            }
            None => {
                self.read_slot(Slot::Active, &mut |n| {
                    done += n;
                    progress(Event::Inventory { done, total });
                })
                .await?
            }
        };
        if in_place {
            return Ok(Manifest {
                header,
                dfu: active.clone(),
                active,
            });
        }
        let dfu = self
            .read_slot(Slot::Inactive, &mut |n| {
                done += n;
                progress(Event::Inventory { done, total });
            })
            .await?;
        Ok(Manifest { header, active, dfu })
    }

    async fn limits(&mut self) -> Result<StageLimits, UpdateError> {
        let timeout = self.timeouts.call;
        read(|| self.dfu.stage.limits().with_timeout(timeout).call())
            .await
            .map_err(UpdateError::Link)
    }

    /// How to send to this node: its limits and the options. One round trip.
    pub(crate) async fn sending(&mut self, options: &Options) -> Result<Sending, UpdateError> {
        let asked = tokio::time::Instant::now();
        let limits = self.limits().await?;
        let rtt = asked.elapsed();
        let bulk = self.info.offers.stage_bulk
            && match options.delivery {
                Delivery::Auto => rtt >= BULK_RTT,
                Delivery::Steps => false,
                Delivery::Bulk => true,
            };
        Ok(Sending {
            bulk,
            in_flight: options
                .in_flight
                .map_or(limits.in_flight.get(), |n| n.min(limits.in_flight.get()))
                .max(1),
            max_piece: usize::from(limits.max_piece.get()).clamp(1, usize::from(ww_dfu::MAX_PIECE_LEN.get())),
            max_lost: options.max_lost(),
        })
    }

    /// Puts `image` (sealed, as long as ACTIVE) into DFU and stages it: plan against what the node holds, send the
    /// steps, verify. Plans again when the node finds its manifest changed under the plan. For a node of two slots:
    /// one of one slot answers `Unsupported`, [`flash_in_place`] updates it. A lost link is an error here:
    /// [`stage_two_slots`] connects again.
    pub async fn stage(
        &mut self,
        image: &[u8],
        options: &Options,
        progress: &mut dyn FnMut(Event<'_>),
    ) -> Result<Report, UpdateError> {
        self.check_two_slots(image)?;
        let mut transfer = Transfer::new(image, self, options)?;
        while !transfer.attempt(self, progress).await? {}
        progress(Event::Staged);
        Ok(transfer.report(self.info.clone()))
    }

    /// Refuses what cannot be staged on this node: it takes no update in its application, has one slot, or `image` is
    /// not for it.
    pub(crate) fn check_two_slots(&self, image: &[u8]) -> Result<(), UpdateError> {
        if !self.info.offers.stage {
            return Err(UpdateError::NoStage {
                profile: self.info.profile,
            });
        }
        if self.geometry.in_place() {
            return Err(UpdateError::Refused {
                call: "staging a second slot",
                error: Error::Unsupported,
            });
        }
        check_image(image, &self.info, &self.geometry).map(|_| ())
    }

    /// `Stage::finish`, through up to `max_lost` lost replies: a resent finish answers the state again.
    pub(crate) async fn finish(&mut self, max_lost: u32) -> Result<BootState, CallError<Error>> {
        let mut lost = 0;
        loop {
            match self.dfu.stage.finish().with_timeout(self.timeouts.finish).call().await {
                Err(CallError::Client(ClientError::Timeout)) if lost < max_lost => lost += 1,
                answer => return answer,
            }
        }
    }

    /// Sends `plan`, in one stream or step by step.
    pub(crate) async fn send_plan(
        &mut self,
        plan: &Plan,
        start: Start,
        sending: &Sending,
        counts: &mut Counts,
        progress: &mut dyn FnMut(Event<'_>),
    ) -> Result<Result<(), Stopped>, UpdateError> {
        let encoded = plan.encode();
        let (header, body) = encoded.split_at(PLAN_HEADER_LEN);
        if !sending.bulk {
            return self.push_steps(plan, header, start, sending, counts, progress).await;
        }
        Ok(push_bulk(
            &self.dfu.bulk,
            &self.dfu.stage,
            header,
            body,
            start,
            sending.max_piece,
            &self.timeouts,
            sending.max_lost,
            counts,
            progress,
        )
        .await)
    }

    /// Sends `plan` one step per call: `Stage::begin` with its header (resuming the node's session of it), then
    /// the calls from the step the node is at.
    async fn push_steps(
        &mut self,
        plan: &Plan,
        header: &[u8],
        start: Start,
        sending: &Sending,
        counts: &mut Counts,
        progress: &mut dyn FnMut(Event<'_>),
    ) -> Result<Result<(), Stopped>, UpdateError> {
        let header = MaxLen::new(header.to_vec()).expect("a plan header fits MAX_HEADER_LEN");
        let session = loop {
            match self
                .dfu
                .stage
                .begin(Target::Live, header.clone())
                .with_timeout(self.timeouts.call)
                .call()
                .await
            {
                Ok(session) => break session,
                // a session of another plan is open (a host that stopped half way): this one replaces it
                Err(CallError::Device(Error::Busy)) => self.abort().await?,
                Err(e) => return Err(UpdateError::call("Stage::begin")(e)),
            }
        };
        if start == Start::Kept && !session.resumed {
            return Ok(Err(Stopped::NotKept));
        }
        let calls = calls(plan, sending.max_piece);
        let start = calls
            .iter()
            .position(|c| c.index() >= session.resume_step.get())
            .unwrap_or(calls.len());
        if session.resumed {
            progress(Event::Resumed {
                from: session.resume_step.get(),
            });
        }
        let total: u64 = calls.iter().map(|c| c.weight()).sum();
        let mut done: u64 = calls[..start].iter().map(|c| c.weight()).sum();
        let mut highest = start;
        progress(Event::Sent { done, total });
        Ok(push::push(
            &mut self.dfu.stage,
            &calls,
            start,
            sending.in_flight as usize,
            &self.timeouts,
            sending.max_lost,
            counts,
            &mut |i| {
                // a resend of a call already counted moves nothing
                if i >= highest {
                    done += calls[highest..=i].iter().map(|c| c.weight()).sum::<u64>();
                    highest = i + 1;
                    progress(Event::Sent { done, total });
                }
            },
        )
        .await)
    }

    pub(crate) async fn abort(&mut self) -> Result<(), UpdateError> {
        self.dfu
            .stage
            .abort()
            .with_timeout(self.timeouts.call)
            .call()
            .await
            .map_err(|e| UpdateError::call("Stage::abort")(CallError::Client(e)))
    }
}

/// Reboots a node with a staged image into its trial and waits until it answers again. Returns the node as it came
/// back: `Trial` running the new version when it booted, or the old image (`Reverted`, `Confirmed`) when the
/// bootloader would not run the new one.
pub async fn reboot_into_trial(
    mut node: Node,
    reconnect: &mut impl Reconnect,
    progress: &mut dyn FnMut(Event<'_>),
) -> Result<(Node, DynClient), UpdateError> {
    progress(Event::Rebooting);
    node.reboot(BootTarget::App).await?;
    let (geometry, timeouts) = (node.geometry, node.timeouts);
    drop(node);
    let device = reconnect
        .reconnect(BootTarget::App, timeouts.reboot)
        .await
        .map_err(UpdateError::Reconnect)?;
    let node = Node::open(&device, Some(geometry), Some(timeouts)).await?;
    progress(Event::Back(&node.info));
    Ok((node, device))
}

/// Waits for the device's own confirm of its trial image (its self-test), polling `BootControl::boot_state`. A
/// device that resets instead (its trial failed) is reconnected and comes back reverted. Returns the node at the
/// end: `Confirmed` with the new version, or `Reverted`.
pub async fn wait_confirmed(
    mut node: Node,
    mut device: DynClient,
    reconnect: &mut impl Reconnect,
    progress: &mut dyn FnMut(Event<'_>),
) -> Result<(Node, DynClient), UpdateError> {
    progress(Event::WaitingForConfirm);
    let timeouts = node.timeouts;
    let deadline = tokio::time::Instant::now() + timeouts.confirm;
    loop {
        let state = match node.boot_state().await {
            Ok(state) => state,
            Err(UpdateError::Link(_)) => {
                // the trial image reset before it confirmed: the bootloader reverts
                let geometry = node.geometry;
                drop(node);
                device = reconnect
                    .reconnect(BootTarget::App, timeouts.reboot)
                    .await
                    .map_err(UpdateError::Reconnect)?;
                node = Node::open(&device, Some(geometry), Some(timeouts)).await?;
                progress(Event::Back(&node.info));
                node.info.boot_state
            }
            Err(e) => return Err(e),
        };
        if state != BootState::Trial {
            node.refresh().await?;
            return Ok((node, device));
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(UpdateError::Timeout {
                what: "the device's confirm",
                waited: timeouts.confirm,
                state,
            });
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

/// The whole update: stage `image` (sealed for the node), reboot into the trial, wait for the device's confirm. A
/// device of one slot is updated by [`flash_in_place`]. A device that resets during the download is found again and the
/// download goes on ([`stage_two_slots`]).
/// The report's node says how it ended: `boot_state` `Confirmed` and `app_version` the new version, or the old
/// image running again (`Reverted`) and `last_result` saying why.
pub async fn flash(
    device: DynClient,
    reconnect: &mut impl Reconnect,
    image: &[u8],
    options: &Options,
    progress: &mut dyn FnMut(Event<'_>),
) -> Result<Report, UpdateError> {
    let node = Node::open(&device, options.geometry, options.timeouts).await?;
    progress(Event::Node(&node.info));
    if node.info.profile == Profile::InPlace {
        return flash_in_place(node, device, reconnect, image, options, progress).await;
    }
    let (node, device, staged) = stage_two_slots(node, device, reconnect, image, options, progress).await?;
    let (node, device) = if node.info.boot_state == BootState::Staged {
        drop(device);
        reboot_into_trial(node, reconnect, progress).await?
    } else {
        // it reset by itself once the image was staged
        (node, device)
    };
    let (node, _device) = if node.info.boot_state == BootState::Trial {
        wait_confirmed(node, device, reconnect, progress).await?
    } else {
        (node, device)
    };
    Ok(Report {
        node: node.info,
        ..staged
    })
}

/// The product of the image the node runs, `0` when it runs none it knows (no product to hold an image to).
fn node_product(node: &NodeInfoOwned) -> u32 {
    node.app.map_or(0, |app| app.product.0)
}
