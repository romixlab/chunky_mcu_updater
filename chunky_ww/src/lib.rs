//! chunky on WireWeaver: the device side of `ww_dfu`. A/B applied live is scenario `2C-APP-STEP`, one step per call,
//! and `2C-APP-BULK`, the plan in one stream; one slot written in place by its updater is `1L-UPD-STEP` and
//! `1L-UPD-BULK`.
//!
//! [`ChunkyNode`] answers the methods of `ww_dfu`'s `UpdateNode`, `BootControl`, `Inventory`, `Stage` and
//! `StageBulk` with the chunky core underneath: the manifest for `Inventory`, the apply engine ([`Applier`]) for
//! `Stage` and `StageBulk`, a [`BootBackend`] (`chunky_swap`, `chunky_bank`) for the boot state. Each method takes the
//! request's fields and returns the `ww_dfu` reply, so the firmware's generated handlers only forward. The
//! `Stage::event` stream and `StageBulk::plan_ack` are what the node returns or queues ([`ChunkyNode::segment`],
//! [`ChunkyNode::next_event`]); the firmware sends them. What it leaves to the firmware: `BootControl::reboot` (the
//! reset, or the entry into a boot ROM), the `plan` sink's credit, and when to confirm.
//!
//! The node is the application's only handle on DFU and on the boot backend: it caches the boot state and
//! changes it only through its own methods.
//!
//! # What crosses the link and what the node makes of it
//!
//! Everything a host sends is untrusted (SECURITY.md, "the WireWeaver input path"). The plan header is the bytes of
//! the protocol spec and goes to [`Applier::begin`] as it is. The steps come as typed calls and are handed to the
//! engine as [`StepOp`]s, under the same rules as an encoded plan; a WRITE comes in pieces of at most
//! [`Limits::max_piece`] bytes, which the node puts together into one chunk before the engine sees it.
//!
//! - **Lost replies.** A step resent under an index the node has already run is answered `Ok` without touching
//!   flash, when it is one of the last [`RESEND_WINDOW`] steps, exactly the same step, and its chunk still has
//!   the step's hash ([`Applier::apply_at`], APPLY-2). A piece resent with the bytes it had is answered `Ok`.
//!   A resent `finish` answers the staged state again.
//! - **Resume.** `begin` with byte for byte the header of the open session resumes it: the answer says from which
//!   step to go on, and a WRITE half put together is dropped (it is sent again from offset 0). Another header
//!   while a session is open is [`Error::Busy`].
//! - **Bulk.** `StageBulk::begin_bulk` opens the same session; the body then comes as [`PlanSegment`]s, each at the
//!   offset where the last one ended, and [`StepStream`] frames it into steps for the engine: one step is buffered
//!   at most, and a step is refused from its head (a WRITE that is not one chunk, a step past the step count or
//!   the body length). A segment at another offset answers [`BulkStatus::Gap`] once, and nothing is written; a
//!   segment past `total_len`, a piece larger than [`Limits::max_piece`] or a refused step fails the session
//!   ([`BulkStatus::Failed`], and [`ChunkyNode::finish`] answers the same error). `begin_bulk` with the session's
//!   header resumes it at the step boundary: `resume_byte` is the first byte of the step that was in flight.
//!   `begin` and `begin_bulk` take over each other's session at a step boundary; a step call during a bulk session
//!   is [`Error::Busy`].
//! - **Reset.** A session lives in RAM: after a reset or a power cut it is gone, and the host reads the manifest
//!   again and plans what is left (SPEC §9.1). The flash is the progress record.
//!
//! # In place
//!
//! With a geometry of one slot (`FlashGeometry::in_place`) the node is the updater: it reports `Role::Bootloader`
//! and `Profile::InPlace`, and starts without a valid image, with `NodeInfo::app` `None` and
//! `BootState::Updating`. `active` and `dfu` are then two handles on the same slot, and the backend is
//! `chunky::in_place::InPlaceUpdater`. What differs:
//!
//! - The slot is no longer a valid image from the first ERASE on, and the node says so.
//! - `begin` and `begin_bulk` find a plan that a power cut interrupted in the progress record and answer `resumed`
//!   with the step or the body byte to go on from, always an ERASE. The host needs no manifest for that, only the
//!   plan it had. Any other header starts a new record, and the host has read the manifest for it as usual.
//! - `finish` answers `Confirmed`: the image verified and is bootable. There is no trial, and `revert` is
//!   [`Error::Unsupported`], like everything asked of `Slot::Inactive`.
//!
//! # Errors
//!
//! [`ApplyError`]s map onto `ww_dfu`'s [`Error`]; one has no variant there and is
//! `Error::Custom(`[`CUSTOM_NOT_BLANK`]`)`.
#![no_std]
#![forbid(unsafe_code)]
#![warn(missing_docs)]

use chunky::descriptor::{Expect, ImageDescriptor, ImageError, Scheme, Trust, verify_image};
use chunky::ecc::EccError;
use chunky::geometry::FlashGeometry;
use chunky::manifest::read_slot_digest;
use chunky::plan::PLAN_HEADER_LEN;
use chunky::{Applied, Applier, ApplyError, BootBackend, ChunkHash, RESEND_WINDOW, StepOp, StepStream};
use embedded_storage::nor_flash::{NorFlash, ReadNorFlash};
use wire_weaver::prelude::MaxLen;
/// The `ww_dfu` crate this one serves, for the firmware's handlers.
pub use ww_dfu;
#[cfg(doc)]
use ww_dfu::PlanSegment;
use ww_dfu::{
    BootState, BulkStatus, ChunkState, Error, GeometryId, ImageInfo, ImageVersion, LastResult, MAX_CHUNKS_PAGE,
    MAX_PIECE_LEN, MAX_PRODUCT_LEN, NodeInfo, Offers, Outcome, PlanAck, ProductId, Profile, Progress, Role, Seal,
    SecurityCounter, Session, Slot, SlotLayout, SlotSwitch, StageEvent, StageLimits, Target,
};
/// The counted units of `ww_dfu`'s typed numbers (`Index<Step>`, `Bytes`), for the firmware's handlers.
pub use ww_si;
use ww_si::{Bytes, Count, Fixed, Index};

/// `Error::Custom` code: the chunk a COPY or WRITE goes to is not blank (programmed, or torn by a cut). Nothing was
/// written. The host planned against a manifest that is no longer true: it reads the manifest again and plans
/// again (the planner then erases the block).
pub const CUSTOM_NOT_BLANK: u32 = 1;

/// Events [`ChunkyNode::next_event`] holds before the oldest is dropped. Progress events of one kind replace each
/// other, so four hold a session's outcome with the progress before it.
pub const EVENTS_MAX: usize = 4;

/// What the node tells a host about receiving steps; the rest of [`StageLimits`] follows from chunky.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// Largest WRITE piece, at most [`MAX_PIECE_LEN`] and at most a chunk: what the firmware's receive buffer holds.
    pub max_piece: u32,
    /// Step calls a host may have outstanding, `1` to [`RESEND_WINDOW`]. `1` on a part that stalls while it
    /// erases its own bank (STM32H72x: a 128 KB sector stalls the CPU for seconds; the host's timeout of an ERASE
    /// step must cover the part's worst sector erase).
    pub in_flight: u8,
    /// The firmware answers other requests while it writes flash. False on a single bank part.
    pub writes_in_background: bool,
}

/// What the node is: fixed for one boot.
#[derive(Clone, Copy, Debug)]
pub struct NodeConfig<'a> {
    /// The flash layout.
    pub geometry: &'a FlashGeometry,
    /// What images this device accepts.
    pub trust: Trust,
    /// This device's product.
    pub product_id: u32,
    /// Product name for `NodeInfo::product`, at most [`MAX_PRODUCT_LEN`] bytes.
    pub product: &'a str,
    /// The version floor as the firmware read it at start (`chunky::floor::read_floor` on FLOOR): only the
    /// bootloader raises it, at a reset.
    pub floor: u32,
    /// How steps may be sent.
    pub limits: Limits,
}

/// Why a [`ChunkyNode`] was not made.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConfigError {
    /// The buffer is shorter than [`buf_len`].
    Buffer,
    /// [`Limits::max_piece`] is zero or larger than [`MAX_PIECE_LEN`] or a chunk.
    MaxPiece,
    /// [`Limits::in_flight`] is zero or larger than [`RESEND_WINDOW`].
    InFlight,
    /// The product name is longer than [`MAX_PRODUCT_LEN`].
    Product,
    /// ACTIVE does not verify (the bootloader verified it before it jumped, so the flash changed or failed). Not
    /// returned in place while the backend says that the slot holds no valid image.
    Running(ImageError),
    /// The boot backend failed.
    Backend,
    /// The flash given for ACTIVE or DFU is shorter than the slot, the descriptor at its end included.
    Slot,
}

/// A WRITE being put together from its pieces.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Piece {
    index: u32,
    dst: u16,
    hash: [u8; 8],
    filled: u32,
}

/// Bytes of the buffer [`ChunkyNode::new`] takes for `geometry`: a chunk of scratch and the longest step.
pub const fn buf_len(geometry: &FlashGeometry) -> usize {
    geometry.chunk as usize + StepStream::buf_len(geometry)
}

/// The bulk session: when to acknowledge.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Bulk {
    /// Bytes of the body, as `begin_bulk` announced and the header says.
    total: u32,
    /// Acknowledge at least every so many bytes; `0` only at the end.
    ack_every: u32,
    /// Where the last `Receiving` acknowledgement was.
    last_ack: u32,
    /// A `Gap` was answered and no segment continued since: the next ones are not answered again.
    gap_acked: bool,
}

/// Events for `Stage::event`, oldest first.
#[derive(Clone, Copy, Debug)]
struct Events {
    queue: [Option<StageEvent>; EVENTS_MAX],
}

impl Events {
    const fn new() -> Self {
        Self {
            queue: [None; EVENTS_MAX],
        }
    }

    fn push(&mut self, event: StageEvent) {
        let progress = |e: &StageEvent| match e {
            StageEvent::Hashing { .. } => Some(0),
            StageEvent::Applying { .. } => Some(1),
            StageEvent::Verifying { .. } => Some(2),
            StageEvent::Finished(_) | StageEvent::Failed(_) => None,
        };
        let len = self.queue.iter().take_while(|e| e.is_some()).count();
        if let Some(last) = len.checked_sub(1).and_then(|i| self.queue[i].as_mut())
            && progress(last).is_some()
            && progress(last) == progress(&event)
        {
            *last = event;
            return;
        }
        if len == EVENTS_MAX {
            self.queue.rotate_left(1);
            self.queue[EVENTS_MAX - 1] = Some(event);
        } else {
            self.queue[len] = Some(event);
        }
    }

    fn pop(&mut self) -> Option<StageEvent> {
        let first = self.queue[0].take();
        self.queue.rotate_left(1);
        first
    }
}

/// The device side of `ww_dfu` on chunky. See the [crate docs](crate).
///
/// `A` is ACTIVE (read only: `chunky::ReadOnly`), `D` the image-sized part of DFU (`Part::prefix` of the image
/// length), `B` the application's handle on the boot backend.
pub struct ChunkyNode<'a, A, D, B> {
    config: NodeConfig<'a>,
    active: A,
    dfu: D,
    backend: B,
    /// One chunk of scratch for the engine and the manifest.
    scratch: &'a mut [u8],
    /// [`StepStream::buf_len`]: the WRITE being put together from pieces (its first chunk), or the step in flight
    /// of a bulk session.
    step: &'a mut [u8],
    /// The image in ACTIVE; `None` only in place, while the slot holds no valid one.
    running: Option<ImageDescriptor>,
    /// The highest security counter of an image this node saw in ACTIVE. In place it outlives the image.
    counter: u32,
    boot_state: chunky::BootState,
    /// `revert` was called on the trial image: `confirm` is refused from then on.
    reverting: bool,
    last_result: LastResult,
    active_digest: Option<[u8; 8]>,
    /// The open session.
    session: Option<Applier<'a>>,
    /// The WRITE of the open session being put together.
    piece: Option<Piece>,
    /// The last session finished and staged its image: `finish` may come again.
    finished: bool,
    /// The open session is a bulk one.
    bulk: Option<Bulk>,
    /// The body of a bulk session, framed into steps.
    stream: StepStream,
    /// The last bulk session failed: where it stopped and why. Segments and `finish` answer it until a new `begin`.
    failed: Option<(u32, Error)>,
    events: Events,
}

impl<'a, A, D, B> ChunkyNode<'a, A, D, B>
where
    A: ReadNorFlash,
    A::Error: EccError,
    D: NorFlash,
    D::Error: EccError,
    B: BootBackend,
{
    /// The node for this boot. Reads the boot state and verifies ACTIVE to learn the running image (milliseconds on
    /// a fast part), unless the backend says that there is none (in place). `buf` is at least [`buf_len`] bytes.
    pub fn new(
        config: NodeConfig<'a>,
        mut active: A,
        dfu: D,
        mut backend: B,
        buf: &'a mut [u8],
    ) -> Result<Self, ConfigError> {
        let geometry = config.geometry;
        let chunk = geometry.chunk as usize;
        if buf.len() < buf_len(geometry) {
            return Err(ConfigError::Buffer);
        }
        let limits = config.limits;
        if limits.max_piece == 0 || limits.max_piece as usize > usize::from(MAX_PIECE_LEN.get()).min(chunk) {
            return Err(ConfigError::MaxPiece);
        }
        if limits.in_flight == 0 || limits.in_flight as usize > RESEND_WINDOW {
            return Err(ConfigError::InFlight);
        }
        if config.product.len() > usize::from(MAX_PRODUCT_LEN.get()) {
            return Err(ConfigError::Product);
        }
        if active.capacity().min(dfu.capacity()) < geometry.active.len as usize {
            return Err(ConfigError::Slot);
        }
        let (scratch, step) = buf.split_at_mut(chunk);
        let expect = Expect {
            product_id: config.product_id,
            geometry_id: geometry.id(),
            image_len: geometry.image_len(),
            floor: 0,
        };
        let boot_state = backend.boot_state().map_err(|_| ConfigError::Backend)?;
        let running = match boot_state {
            chunky::BootState::Updating => None,
            _ => Some(verify_image(&mut active, &config.trust, &expect, scratch).map_err(ConfigError::Running)?),
        };
        let last_result = match boot_state {
            chunky::BootState::Reverted => LastResult {
                outcome: Outcome::Reverted,
                version: None,
            },
            chunky::BootState::Updating => LastResult {
                outcome: Outcome::Recovery,
                version: None,
            },
            _ => LastResult {
                outcome: Outcome::Nothing,
                version: None,
            },
        };
        Ok(Self {
            config,
            active,
            dfu,
            backend,
            scratch,
            step,
            running,
            counter: running.map_or(0, |image| image.security_counter),
            boot_state,
            reverting: false,
            last_result,
            active_digest: None,
            session: None,
            piece: None,
            finished: false,
            bulk: None,
            stream: StepStream::new(),
            failed: None,
            events: Events::new(),
        })
    }

    /// The image that runs, as verified at start. In place the image in the slot, `None` while it is not valid.
    pub fn running(&self) -> Option<&ImageDescriptor> {
        self.running.as_ref()
    }

    /// The lowest security counter a plan's image may have: the floor, or the running image's counter once it
    /// is confirmed (the bootloader raises the floor to it only at the next reset). In place the counter of an
    /// image that was valid in this boot still counts after its first erase; after a reset only the floor is left.
    pub fn effective_floor(&self) -> u32 {
        match self.boot_state {
            chunky::BootState::Confirmed | chunky::BootState::Reverted | chunky::BootState::Updating => {
                self.config.floor.max(self.counter)
            }
            chunky::BootState::Staged | chunky::BootState::Trial => self.config.floor,
        }
    }

    // UpdateNode

    /// `UpdateNode::node`. No flash access: the boot state is the one this node last saw, the manifest digest the
    /// one `Inventory::manifest_digest` computed for ACTIVE, if it did.
    pub fn node(&self) -> NodeInfo<'a> {
        NodeInfo {
            role: if self.in_place() { Role::Bootloader } else { Role::App },
            profile: match self.config.geometry.backend {
                chunky::BackendKind::InPlace => Profile::InPlace,
                chunky::BackendKind::Swap => Profile::AB(SlotSwitch::Copy),
                _ => Profile::AB(SlotSwitch::Remap),
            },
            product: MaxLen::new(self.config.product).expect("checked in new"),
            geometry: GeometryId(self.config.geometry.id()),
            seal: match self.config.trust.scheme() {
                Scheme::Unsigned => Seal::Unsigned,
                Scheme::Ed25519 => Seal::Ed25519,
            },
            app: self.running.map(|image| ImageInfo {
                product: ProductId(image.product_id),
                version: ImageVersion(image.version),
                security_counter: SecurityCounter(image.security_counter),
            }),
            security_floor: SecurityCounter(self.effective_floor()),
            manifest_digest: self.active_digest,
            boot_state: ww_state(self.boot_state),
            last_result: self.last_result,
            offers: Offers {
                boot_control: true,
                inventory: true,
                stage: true,
                stage_bulk: true,
            },
        }
    }

    // BootControl

    /// `BootControl::boot_state`, read from the backend.
    pub fn boot_state(&mut self) -> Result<BootState, Error> {
        self.refresh()?;
        Ok(ww_state(self.boot_state))
    }

    /// `BootControl::confirm`: the running image works. Also what the firmware calls after its own self-test.
    /// Refused with `WrongState(Trial)` after `revert` in this boot.
    pub fn confirm(&mut self) -> Result<(), Error> {
        if self.reverting {
            return Err(Error::WrongState(BootState::Trial));
        }
        self.refresh()?;
        if self.boot_state != chunky::BootState::Trial {
            return Ok(());
        }
        self.backend.confirm().map_err(|_| Error::Flash)?;
        self.refresh()?;
        if self.boot_state == chunky::BootState::Confirmed {
            self.last_result = LastResult {
                outcome: Outcome::Confirmed,
                version: self.running.map(|image| ImageVersion(image.version)),
            };
        }
        Ok(())
    }

    /// `BootControl::revert`. On the trial image: it is not confirmed from now on, so the next reset reverts it.
    /// With an image staged: the image is withdrawn, the running one stays. In place there is nothing to go back to:
    /// [`Error::Unsupported`].
    pub fn revert(&mut self) -> Result<(), Error> {
        if self.in_place() {
            return Err(Error::Unsupported);
        }
        self.refresh()?;
        match self.boot_state {
            chunky::BootState::Trial => {
                self.reverting = true;
                Ok(())
            }
            chunky::BootState::Staged => {
                self.backend.unstage().map_err(|_| Error::Flash)?;
                self.end_session();
                self.finished = false;
                self.refresh()
            }
            state => Err(Error::WrongState(ww_state(state))),
        }
    }

    // Inventory

    /// `Inventory::layout`: both slots have the image's layout. In place there is no `Slot::Inactive`.
    pub fn layout(&self, slot: Slot) -> Result<SlotLayout, Error> {
        self.has(slot)?;
        let geometry = self.config.geometry;
        Ok(SlotLayout {
            chunk_size: Fixed::new(geometry.chunk),
            chunks: Fixed::new(geometry.chunks() as u16),
            erase_size: Fixed::new(geometry.erase),
            erase_blocks: Fixed::new(geometry.blocks() as u16),
        })
    }

    /// `Inventory::manifest_digest` (`chunky::manifest::slot_digest`): hashes the whole slot; ACTIVE's is kept and
    /// shows in `node` from then on.
    pub fn manifest_digest(&mut self, slot: Slot) -> Result<[u8; 8], Error> {
        self.has(slot)?;
        let geometry = self.config.geometry;
        let scheme = self.config.trust.scheme();
        match slot {
            Slot::Active => {
                if let Some(digest) = self.active_digest {
                    return Ok(digest);
                }
                let digest =
                    read_slot_digest(geometry, scheme, &mut self.active, self.scratch).map_err(|_| Error::Flash)?;
                self.active_digest = Some(digest);
                self.hashed();
                Ok(digest)
            }
            Slot::Inactive => {
                let digest =
                    read_slot_digest(geometry, scheme, &mut self.dfu, self.scratch).map_err(|_| Error::Flash)?;
                self.hashed();
                Ok(digest)
            }
        }
    }

    /// `Inventory::chunks`: the states of up to `count` chunks from `first` into `out`; returns how many. Fewer
    /// come back at the end of the slot, past [`MAX_CHUNKS_PAGE`] or past `out`'s length (the firmware sizes `out`
    /// to what its reply buffer holds).
    pub fn chunks(&mut self, slot: Slot, first: u16, count: u16, out: &mut [ChunkState]) -> Result<usize, Error> {
        self.has(slot)?;
        let geometry = self.config.geometry;
        let chunks = geometry.chunks();
        if first as u32 >= chunks {
            return Err(Error::OutOfRange);
        }
        let n = (count as usize)
            .min(MAX_CHUNKS_PAGE)
            .min(out.len())
            .min((chunks - first as u32) as usize);
        for (i, entry) in out[..n].iter_mut().enumerate() {
            let at = (first as u32 + i as u32) * geometry.chunk;
            let state = match slot {
                Slot::Active => chunky::ChunkState::read(&mut self.active, at, self.scratch).map_err(|_| ()),
                Slot::Inactive => chunky::ChunkState::read(&mut self.dfu, at, self.scratch).map_err(|_| ()),
            };
            *entry = match state.map_err(|()| Error::Flash)? {
                chunky::ChunkState::Hash(hash) => ChunkState::Hash(hash.0),
                chunky::ChunkState::Blank => ChunkState::Blank,
                chunky::ChunkState::Unreadable => ChunkState::Unreadable,
            };
        }
        Ok(n)
    }

    // Stage

    /// `Stage::limits`.
    pub fn limits(&self) -> StageLimits {
        let limits = self.config.limits;
        // no `expect` on the `Result`: the text of its error takes 30 KB of flash, `f64` formatting included
        let Ok(in_flight) = Fixed::try_new(limits.in_flight) else {
            unreachable!("Node::new checked it is not zero")
        };
        StageLimits {
            max_piece: u16::try_from(limits.max_piece)
                .ok()
                .and_then(|n| Fixed::try_new(n).ok())
                .expect("Node::new checked 1..=MAX_PIECE_LEN"),
            in_flight,
            live: true,
            stored: false,
            plan_area: None.into(),
            writes_in_background: limits.writes_in_background,
        }
    }

    /// `Stage::begin`: checks the header and the target's descriptor (nothing is written), or resumes the open
    /// session when `header` is byte for byte its header (a bulk one included: it goes on step by step). In place
    /// also a session that a reset ended, from the progress record.
    pub fn begin(&mut self, target: Target, header: &[u8]) -> Result<Session, Error> {
        let resumed = self.open(target, header)?;
        self.bulk = None;
        let applier = self.session.as_ref().ok_or(Error::NoSession)?;
        Ok(Session {
            steps: Fixed::new(applier.step_count()),
            resumed,
            resume_step: Index::new(applier.steps_done()),
            resume_byte: Index::new(0),
        })
    }

    /// `StageBulk::begin_bulk`: [`begin`](Self::begin)'s checks, and `total_len` must be the header's body length.
    /// The header of the open session resumes it (a step session included) at the step boundary: the answer's
    /// `resume_byte` is the body offset of the step that was in flight. `ack_every` is in bytes, `0` for only at
    /// the end.
    pub fn begin_bulk(
        &mut self,
        target: Target,
        header: &[u8],
        total_len: u32,
        ack_every: u32,
    ) -> Result<Session, Error> {
        let resumed = self.open(target, header)?;
        let applier = self.session.as_ref().ok_or(Error::NoSession)?;
        if applier.body_len() != total_len {
            if !resumed {
                self.abort();
            }
            return Err(Error::BadHeader);
        }
        let (steps, done, at) = (applier.step_count(), applier.steps_done(), applier.body_done());
        self.bulk = Some(Bulk {
            total: total_len,
            ack_every,
            last_ack: at,
            gap_acked: false,
        });
        Ok(Session {
            steps: Fixed::new(steps),
            resumed,
            resume_step: Index::new(done),
            resume_byte: Index::new(at),
        })
    }

    /// `StageBulk::plan`: `data` is the body of the plan from byte `offset` on. Runs every step the bytes complete,
    /// and returns the acknowledgement to send on `plan_ack`, when one is due: at the end of the body, on a gap,
    /// every `ack_every` bytes, or when the session fails. The firmware frees the segment's credit when this
    /// returns.
    pub fn segment(&mut self, offset: u32, data: &[u8]) -> Option<PlanAck> {
        if let Some((have, e)) = self.failed {
            return Some(ack(have, BulkStatus::Failed(e)));
        }
        let (Some(applier), Some(bulk)) = (&mut self.session, &mut self.bulk) else {
            return Some(ack(0, BulkStatus::Failed(Error::NoSession)));
        };
        let have = applier.body_done() + self.stream.held();
        if offset != have {
            if bulk.gap_acked {
                return None;
            }
            bulk.gap_acked = true;
            return Some(ack(have, BulkStatus::Gap));
        }
        bulk.gap_acked = false;
        if data.len() > self.config.limits.max_piece as usize {
            return Some(self.fail(have, Error::PieceTooBig));
        }
        if data.len() as u64 > (bulk.total - have) as u64 {
            return Some(self.fail(have, Error::OutOfRange));
        }
        if let Err(e) = self.keep_progress() {
            return Some(self.fail(have, e));
        }
        let applier = self.session.as_mut()?;
        let before = applier.steps_done();
        let pushed = self
            .stream
            .push(applier, data, self.step, &mut self.active, &mut self.dfu, self.scratch);
        let (done, steps, at) = (applier.steps_done(), applier.step_count(), applier.body_done());
        let kept = self.keep_progress();
        if done != before {
            self.events.push(StageEvent::Applying {
                done: Count::new(done),
                total: Count::new(steps),
            });
        }
        if let Err(e) = pushed {
            let e = self.refused(e);
            return Some(self.fail(at, e));
        }
        if let Err(e) = kept {
            return Some(self.fail(at, e));
        }
        let have = at + self.stream.held();
        let bulk = self.bulk.as_mut()?;
        if have == bulk.total {
            return Some(if done == steps {
                ack(have, BulkStatus::Complete)
            } else if self.stream.held() != 0 {
                self.fail(at, Error::OutOfRange)
            } else {
                self.fail(at, Error::Incomplete)
            });
        }
        if bulk.ack_every != 0 && have - bulk.last_ack >= bulk.ack_every {
            bulk.last_ack = have;
            return Some(ack(have, BulkStatus::Receiving));
        }
        None
    }

    /// The next event for `Stage::event`, oldest first; the firmware sends them after each call. At most
    /// [`EVENTS_MAX`] are held: progress replaces progress of its kind, and the oldest is dropped.
    pub fn next_event(&mut self) -> Option<StageEvent> {
        self.events.pop()
    }

    /// `Stage::erase`: step `index` erases erase block `block` of DFU.
    pub fn erase(&mut self, index: u32, block: u16) -> Result<(), Error> {
        self.step(index, StepOp::Erase { block })
    }

    /// `Stage::copy`: step `index` programs chunk `dst` of DFU with chunk `src` of ACTIVE, which must have `hash`.
    pub fn copy(&mut self, index: u32, dst: u16, src: u16, hash: [u8; 8]) -> Result<(), Error> {
        self.step(
            index,
            StepOp::Copy {
                dst,
                src,
                hash: ChunkHash(hash),
            },
        )
    }

    /// `Stage::write`: a piece of step `index`, which programs chunk `dst` with a chunk that hashes to `hash`.
    /// The pieces come in order; the step runs when the chunk is complete.
    pub fn write(&mut self, index: u32, dst: u16, hash: [u8; 8], offset: u32, data: &[u8]) -> Result<(), Error> {
        let geometry = self.config.geometry;
        let chunk = geometry.chunk;
        if data.len() > self.config.limits.max_piece as usize {
            return Err(Error::PieceTooBig);
        }
        if self.bulk.is_some() {
            return Err(Error::Busy);
        }
        let Some(applier) = &mut self.session else {
            return Err(Error::NoSession);
        };
        let piece = &mut self.piece;
        let done = applier.steps_done();
        if index >= applier.step_count() || dst as u32 >= geometry.chunks() {
            return Err(Error::OutOfRange);
        }
        let end = offset as u64 + data.len() as u64;
        if end > chunk as u64 {
            return Err(Error::OutOfRange);
        }
        if index > done {
            return Err(Error::OutOfOrder(Index::new(done)));
        }
        if index < done {
            // A piece of a step that ran: the same step, and these bytes are in its chunk.
            let op = StepOp::Write {
                dst,
                data: &[],
                hash: ChunkHash(hash),
            };
            let applied = applier.apply_at(index, op, &mut self.active, &mut self.dfu, self.scratch);
            match applied {
                Ok(Applied::Repeat) => {}
                Ok(Applied::Done) => unreachable!("a step behind the next one is never run"),
                Err(e) => return Err(map_error(e, self.boot_state)),
            }
            let at = dst as u32 * chunk + offset;
            let same = &mut self.scratch[..data.len()];
            self.dfu.read(at, same).map_err(|_| Error::Flash)?;
            return if same == data { Ok(()) } else { Err(Error::StepMismatch) };
        }

        // A piece before the end of what is in is a resend (also from offset 0: a host that starts the chunk over
        // sends the same bytes); after it, a gap.
        let mut current = match *piece {
            Some(p) if (p.dst, p.hash) != (dst, hash) => return Err(Error::StepMismatch),
            Some(p) => p,
            None => Piece {
                index,
                dst,
                hash,
                filled: 0,
            },
        };
        let range = offset as usize..end as usize;
        if offset < current.filled {
            // Resent: the bytes must be the ones already in.
            return if end <= current.filled as u64 && self.step[range] == *data {
                Ok(())
            } else {
                Err(Error::StepMismatch)
            };
        }
        if offset > current.filled {
            return Err(Error::OutOfOrder(Index::new(done)));
        }
        self.step[range].copy_from_slice(data);
        current.filled = end as u32;
        if current.filled < chunk {
            *piece = Some(current);
            return Ok(());
        }
        *piece = None;
        let op = StepOp::Write {
            dst,
            data: &self.step[..chunk as usize],
            hash: ChunkHash(hash),
        };
        let applied = applier.apply_at(index, op, &mut self.active, &mut self.dfu, self.scratch);
        self.applied(applied)
    }

    /// `Stage::progress`. A bulk session's `plan_offset` is the body offset it has received up to.
    pub fn progress(&self) -> Result<Progress, Error> {
        let Some(applier) = &self.session else {
            return Err(Error::NoSession);
        };
        let next_step = applier.steps_done();
        Ok(Progress {
            steps: Fixed::new(applier.step_count()),
            next_step: Index::new(next_step),
            chunk_offset: Index::new(self.piece.filter(|p| p.index == next_step).map_or(0, |p| p.filled)),
            plan_offset: Index::new(match self.bulk {
                Some(_) => applier.body_done() + self.stream.held(),
                None => 0,
            }),
        })
    }

    /// `Stage::finish`: verifies the whole image against the descriptor the plan announced and stages it; in place
    /// it is bootable from then on, and the answer is `Confirmed`. A failed verification ends the session (DFU does
    /// not hold the image; the host plans again). After a failed bulk session it answers the session's error.
    pub fn finish(&mut self) -> Result<BootState, Error> {
        if let Some((_, e)) = self.failed {
            return Err(e);
        }
        match &self.session {
            None if self.finished => {
                self.refresh()?;
                return match self.boot_state {
                    chunky::BootState::Staged => Ok(BootState::Staged),
                    chunky::BootState::Confirmed if self.in_place() => Ok(BootState::Confirmed),
                    _ => Err(Error::NoSession),
                };
            }
            None => return Err(Error::NoSession),
            Some(applier) if applier.steps_done() < applier.step_count() => return Err(Error::Incomplete),
            Some(_) => {}
        }
        let Some(applier) = self.session.take() else {
            return Err(Error::NoSession);
        };
        self.end_session();
        let version = applier.descriptor().version;
        let image_len = self.config.geometry.image_len();
        let result = match applier.finish(&mut self.dfu, &mut self.backend, self.scratch) {
            Ok(image) => {
                self.finished = true;
                if self.in_place() {
                    self.running = Some(image);
                    self.counter = self.counter.max(image.security_counter);
                    self.last_result = LastResult {
                        outcome: Outcome::Confirmed,
                        version: Some(ImageVersion(version)),
                    };
                }
                self.events.push(StageEvent::Verifying {
                    done: Bytes::new(image_len),
                    total: Bytes::new(image_len),
                });
                self.refresh().map(|()| ww_state(self.boot_state))
            }
            Err(e) => {
                self.last_result = LastResult {
                    outcome: Outcome::Rejected,
                    version: Some(ImageVersion(version)),
                };
                Err(match e {
                    ApplyError::Image(_) | ApplyError::WrongImage | ApplyError::BodyLength => Error::VerifyFailed,
                    e => map_error(e, self.boot_state),
                })
            }
        };
        self.events.push(match result {
            Ok(state) => StageEvent::Finished(state),
            Err(e) => StageEvent::Failed(e),
        });
        result
    }

    /// `Stage::abort`: drops the session, and a failed bulk session's error. What was written to DFU stays.
    pub fn abort(&mut self) {
        if let Some(applier) = self.session.take() {
            self.last_result = LastResult {
                outcome: Outcome::Rejected,
                version: Some(ImageVersion(applier.descriptor().version)),
            };
        }
        self.end_session();
        self.failed = None;
        self.finished = false;
    }

    /// Opens a session for `header`, or finds the open one with that header: true when it was open. Either way
    /// the session is at a step boundary, in step mode, afterwards.
    fn open(&mut self, target: Target, header: &[u8]) -> Result<bool, Error> {
        if target != Target::Live {
            return Err(Error::Unsupported);
        }
        if let Some(applier) = &self.session {
            if !applier.is_plan(header) {
                return Err(Error::Busy);
            }
            self.piece = None;
            self.stream.clear();
            return Ok(true);
        }
        let header: &[u8; PLAN_HEADER_LEN] = header.try_into().map_err(|_| Error::BadHeader)?;
        self.refresh()?;
        let applier = Applier::begin(
            self.config.geometry,
            header,
            &self.config.trust,
            self.config.product_id,
            self.effective_floor(),
            &mut self.backend,
        );
        let applier = match applier {
            Ok(applier) => applier,
            Err(e) => {
                self.last_result = LastResult {
                    outcome: Outcome::Rejected,
                    version: None,
                };
                return Err(self.error(e));
            }
        };
        self.end_session();
        let resumed = applier.resumed();
        self.session = Some(applier);
        self.failed = None;
        self.finished = false;
        Ok(resumed)
    }

    /// One slot, and this node is its updater.
    fn in_place(&self) -> bool {
        self.config.geometry.in_place()
    }

    /// In place there is no inactive slot to ask about.
    fn has(&self, slot: Slot) -> Result<(), Error> {
        match slot {
            Slot::Inactive if self.in_place() => Err(Error::Unsupported),
            _ => Ok(()),
        }
    }

    /// In place: the open session writes the slot. Brings the progress record up to date and forgets the image that
    /// was in the slot. With two slots it does nothing.
    fn keep_progress(&mut self) -> Result<(), Error> {
        if !self.in_place() {
            return Ok(());
        }
        let Some(applier) = &mut self.session else {
            return Ok(());
        };
        applier
            .keep_progress(&mut self.backend)
            .map_err(|e| map_error(e, self.boot_state))?;
        self.running = None;
        self.active_digest = None;
        self.refresh()
    }

    /// Drops what a session holds besides its engine.
    fn end_session(&mut self) {
        self.piece = None;
        self.bulk = None;
        self.stream.clear();
    }

    /// Ends the bulk session with `e`, stopped at body offset `have`; the acknowledgement that says so.
    fn fail(&mut self, have: u32, e: Error) -> PlanAck {
        if let Some(applier) = self.session.take() {
            self.last_result = LastResult {
                outcome: Outcome::Rejected,
                version: Some(ImageVersion(applier.descriptor().version)),
            };
        }
        self.end_session();
        self.failed = Some((have, e));
        self.events.push(StageEvent::Failed(e));
        ack(have, BulkStatus::Failed(e))
    }

    fn step(&mut self, index: u32, op: StepOp<'_>) -> Result<(), Error> {
        if self.bulk.is_some() {
            return Err(Error::Busy);
        }
        let Some(applier) = &mut self.session else {
            return Err(Error::NoSession);
        };
        if index >= applier.step_count() {
            return Err(Error::OutOfRange);
        }
        if self.piece.is_some_and(|p| p.index == index) {
            return Err(Error::StepMismatch);
        }
        // In place an ERASE is the first step of every plan: the record starts before it runs.
        if index == applier.steps_done() && matches!(op, StepOp::Erase { .. }) {
            self.keep_progress()?;
        }
        let Some(applier) = &mut self.session else {
            return Err(Error::NoSession);
        };
        let applied = applier.apply_at(index, op, &mut self.active, &mut self.dfu, self.scratch);
        self.applied(applied)
    }

    /// The answer to a step call, and its `Applying` event.
    fn applied(&mut self, applied: Result<Applied, ApplyError>) -> Result<(), Error> {
        match applied {
            Ok(Applied::Done) => {
                if let Some(applier) = &self.session {
                    self.events.push(StageEvent::Applying {
                        done: Count::new(applier.steps_done()),
                        total: Count::new(applier.step_count()),
                    });
                }
                self.keep_progress()
            }
            Ok(Applied::Repeat) => Ok(()),
            Err(e) => Err(self.refused(e)),
        }
    }

    /// The answer to a refused step. In place a plan that breaks the rules also loses its progress record.
    fn refused(&mut self, e: ApplyError) -> Error {
        let dropped = match &mut self.session {
            Some(applier) => applier.step_refused(&e, &mut self.backend),
            None => Ok(()),
        };
        map_error(dropped.err().unwrap_or(e), self.boot_state)
    }

    /// The `Hashing` event of a slot hashed whole.
    fn hashed(&mut self) {
        let chunks = self.config.geometry.chunks() as u16;
        self.events.push(StageEvent::Hashing {
            done: Count::new(chunks),
            total: Count::new(chunks),
        });
    }

    fn refresh(&mut self) -> Result<(), Error> {
        self.boot_state = self.backend.boot_state().map_err(|_| Error::Flash)?;
        Ok(())
    }

    fn error(&self, e: ApplyError) -> Error {
        map_error(e, self.boot_state)
    }
}

fn ack(have: u32, status: BulkStatus) -> PlanAck {
    PlanAck {
        have: Index::new(have),
        status,
    }
}

/// chunky's boot state as `ww_dfu` names it.
pub fn ww_state(state: chunky::BootState) -> BootState {
    match state {
        chunky::BootState::Confirmed => BootState::Confirmed,
        chunky::BootState::Reverted => BootState::Reverted,
        chunky::BootState::Staged => BootState::Staged,
        chunky::BootState::Trial => BootState::Trial,
        chunky::BootState::Updating => BootState::Updating,
    }
}

/// An [`ApplyError`] as `ww_dfu` names it; `state` is the boot state for [`Error::WrongState`].
pub fn map_error(e: ApplyError, state: chunky::BootState) -> Error {
    match e {
        ApplyError::NotConfirmed => Error::WrongState(ww_state(state)),
        ApplyError::Plan(_) | ApplyError::TooManySteps => Error::BadHeader,
        ApplyError::GeometryMismatch => Error::WrongGeometry,
        ApplyError::Image(image) => match image {
            ImageError::BadSignature | ImageError::WrongScheme => Error::BadSignature,
            ImageError::GeometryMismatch => Error::WrongGeometry,
            ImageError::RolledBack => Error::BelowFloor,
            ImageError::Unreadable | ImageError::Flash => Error::Flash,
            ImageError::BadMagic
            | ImageError::BadFormat
            | ImageError::Reserved
            | ImageError::WrongProduct
            | ImageError::BadLength
            | ImageError::HashMismatch => Error::BadHeader,
        },
        ApplyError::BodyLength | ApplyError::OutOfOrder | ApplyError::OutOfRange | ApplyError::BadData => {
            Error::OutOfRange
        }
        ApplyError::Ahead { expected } => Error::OutOfOrder(Index::new(expected)),
        ApplyError::NotSameStep => Error::StepMismatch,
        ApplyError::Incomplete => Error::Incomplete,
        ApplyError::DataMismatch => Error::HashMismatch,
        ApplyError::SourceMismatch | ApplyError::SourceUnreadable => Error::SourceMismatch,
        ApplyError::CopyInPlace => Error::SourceMismatch,
        ApplyError::NotBlank | ApplyError::NotErased => Error::Custom(CUSTOM_NOT_BLANK),
        ApplyError::WrongImage => Error::VerifyFailed,
        ApplyError::VerifyFailed | ApplyError::Backend | ApplyError::Flash => Error::Flash,
    }
}
