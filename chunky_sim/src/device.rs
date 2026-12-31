//! A whole simulated device: bootloader, application update client, and the flash under both. Each method is
//! one thing the real device does; a test strings them together and cuts power in between.
//!
//! The device is generic over its boot backend: [`Swap`] (embassy-boot, the default), [`Bank`] (hardware bank
//! swap) or [`InPlace`] (one slot, written by the updater). Everything above the backend (manifest, plan, apply) is
//! the same code for all; in place "the application" of the methods here is the updater.

use std::cell::RefCell;
use std::fmt::Debug;
use std::marker::PhantomData;

use chunky::descriptor::{ImageDescriptor, Trust};
use chunky::floor::read_floor;
use chunky::geometry::{BackendKind, FlashGeometry, Region};
use chunky::in_place::{self, InPlaceUpdater};
use chunky::manifest::{ManifestError, write_manifest};
use chunky::plan::PLAN_HEADER_LEN;
use chunky::progress::record_len;
use chunky::{Applier, ApplyError, BootBackend, BootState, Part, ReadOnly};
use chunky_bank::{BankMap, BankParts, BankSwitch, BankUpdater};
use chunky_swap::{MAX_WRITE_SIZE, SwapUpdater};
use chunky_ww::{ChunkyNode, ConfigError, Limits, NodeConfig};

use crate::flash::{FlashModel, SimError, SimFlash};

/// A boot backend the simulated device can be built on.
pub trait Backend<M: FlashModel>: Sized + 'static {
    /// What the bootloader decides.
    type Outcome: Debug;
    /// How the bootloader fails.
    type Fault: Debug;
    /// How the application's handle fails.
    type UpdaterError: Debug + PartialEq;
    /// The application's handle on the backend.
    type Updater<'a>: BootBackend<Error = Self::UpdaterError>;

    /// A layout for model `M` with an image of `blocks` erase units.
    fn layout(chunk: u32, blocks: u32) -> FlashGeometry;

    /// The flash of a new device with that layout.
    fn flash(geometry: &FlashGeometry) -> SimFlash<M>;

    /// Where STATE and FLOOR are addressed right now.
    fn state_and_floor(device: &Device<M, Self>) -> (Region, Region);

    /// One reset: the bootloader runs until it jumps or gives up.
    fn boot(device: &Device<M, Self>) -> Result<Self::Outcome, Self::Fault>;

    /// The image the bootloader jumps to and its state, or `None` when it does not jump.
    fn running(outcome: &Self::Outcome) -> Option<(ImageDescriptor, BootState)>;

    /// The application's handle. `word` is scratch of one write unit.
    fn updater<'a>(device: &'a Device<M, Self>, word: &'a mut [u8]) -> Self::Updater<'a>;
}

/// The embassy-boot swap backend (`chunky_swap`).
#[derive(Clone, Copy, Debug)]
pub struct Swap;

/// The hardware bank swap backend (`chunky_bank`).
#[derive(Clone, Copy, Debug)]
pub struct Bank;

/// One slot that the updater writes in place (`chunky::in_place`).
#[derive(Clone, Copy, Debug)]
pub struct InPlace;

/// An in-place layout for model `M`: STATE with the progress record, then the slot of `blocks` erase units. No FLOOR.
pub fn in_place_layout<M: FlashModel>(chunk: u32, blocks: u32) -> FlashGeometry {
    let erase = M::ERASE_SIZE as u32;
    let write = M::WRITE_SIZE as u32;
    let state_len = record_len(blocks, write).div_ceil(erase as u64) as u32 * erase;
    let slot = Region {
        offset: state_len,
        len: blocks * erase,
    };
    let geometry = FlashGeometry {
        family: M::FAMILY,
        backend: BackendKind::InPlace,
        chunk,
        erase,
        write,
        state: Region {
            offset: 0,
            len: state_len,
        },
        floor: Region { offset: 0, len: 0 },
        active: slot,
        dfu: slot,
    };
    geometry
        .validate()
        .unwrap_or_else(|e| panic!("in-place layout for {}: {e:?}", M::NAME));
    geometry
}

/// A swap-backend layout for model `M`: STATE, FLOOR, ACTIVE of `blocks` erase units, DFU one unit longer.
pub fn layout<M: FlashModel>(chunk: u32, blocks: u32) -> FlashGeometry {
    let erase = M::ERASE_SIZE as u32;
    let write = M::WRITE_SIZE as u32;
    let state_len = ((2 + 4 * blocks) * write).div_ceil(erase) * erase;
    let geometry = FlashGeometry {
        family: M::FAMILY,
        backend: BackendKind::Swap,
        chunk,
        erase,
        write,
        state: Region {
            offset: 0,
            len: state_len,
        },
        floor: Region {
            offset: state_len,
            len: erase,
        },
        active: Region {
            offset: state_len + erase,
            len: blocks * erase,
        },
        dfu: Region {
            offset: state_len + erase + blocks * erase,
            len: (blocks + 1) * erase,
        },
    };
    geometry
        .validate()
        .unwrap_or_else(|e| panic!("layout for {}: {e:?}", M::NAME));
    geometry
}

/// A bank-swap layout for model `M`: two banks of a bootloader erase unit, an image of `blocks` erase units and
/// one more unit, STATE in the first bank and FLOOR in the second.
pub fn bank_layout<M: FlashModel>(chunk: u32, blocks: u32) -> FlashGeometry {
    let erase = M::ERASE_SIZE as u32;
    let bank = (blocks + 2) * erase;
    let geometry = FlashGeometry {
        family: M::FAMILY,
        backend: BackendKind::Bank,
        chunk,
        erase,
        write: M::WRITE_SIZE as u32,
        state: Region {
            offset: (blocks + 1) * erase,
            len: erase,
        },
        floor: Region {
            offset: bank + (blocks + 1) * erase,
            len: erase,
        },
        active: Region {
            offset: erase,
            len: blocks * erase,
        },
        dfu: Region {
            offset: bank + erase,
            len: blocks * erase,
        },
    };
    geometry
        .validate()
        .unwrap_or_else(|e| panic!("bank layout for {}: {e:?}", M::NAME));
    geometry
}

/// The SWAP_BANK option bit of a simulated flash.
pub struct SimSwitch<'a, M>(pub &'a RefCell<SimFlash<M>>);

impl<M: FlashModel> BankSwitch for SimSwitch<'_, M> {
    type Error = SimError;

    fn swapped(&mut self) -> Result<bool, SimError> {
        Ok(self.0.borrow().swapped())
    }

    fn set_swapped(&mut self, swapped: bool) -> Result<(), SimError> {
        self.0.borrow_mut().program_swap(swapped)
    }
}

impl<M: FlashModel> Backend<M> for Swap {
    type Outcome = chunky_swap::BootOutcome;
    type Fault = chunky_swap::BootFault;
    type UpdaterError = chunky_swap::BootFault;
    type Updater<'a> = SwapUpdater<'a, Part<'a, SimFlash<M>>>;

    fn layout(chunk: u32, blocks: u32) -> FlashGeometry {
        layout::<M>(chunk, blocks)
    }

    fn flash(geometry: &FlashGeometry) -> SimFlash<M> {
        let size = [geometry.state, geometry.floor, geometry.active, geometry.dfu]
            .iter()
            .map(|region| region.end() as usize)
            .max()
            .expect("four regions");
        SimFlash::new(size)
    }

    fn state_and_floor(device: &Device<M, Self>) -> (Region, Region) {
        (device.geometry.state, device.geometry.floor)
    }

    fn boot(device: &Device<M, Self>) -> Result<Self::Outcome, Self::Fault> {
        device.flash.borrow_mut().reset();
        let config = chunky_swap::BootConfig {
            geometry: &device.geometry,
            trust: device.trust,
            product_id: device.product_id,
        };
        let mut buf = vec![0; device.geometry.chunk as usize];
        chunky_swap::boot(
            &config,
            device.part(device.geometry.active),
            device.part(device.geometry.dfu),
            device.part(device.geometry.state),
            device.part(device.geometry.floor),
            &mut buf,
        )
    }

    fn running(outcome: &Self::Outcome) -> Option<(ImageDescriptor, BootState)> {
        match *outcome {
            chunky_swap::BootOutcome::Run { image, state, .. } => Some((image, state)),
            chunky_swap::BootOutcome::Recovery { .. } => None,
        }
    }

    fn updater<'a>(device: &'a Device<M, Self>, word: &'a mut [u8]) -> Self::Updater<'a> {
        SwapUpdater::new(device.part(device.geometry.state), word)
    }
}

impl<M: FlashModel> Backend<M> for Bank {
    type Outcome = chunky_bank::BootOutcome;
    type Fault = chunky_bank::BootFault;
    type UpdaterError = chunky_bank::UpdaterError;
    type Updater<'a> = BankUpdater<Part<'a, SimFlash<M>>>;

    fn layout(chunk: u32, blocks: u32) -> FlashGeometry {
        bank_layout::<M>(chunk, blocks)
    }

    /// Two banks, the same bootloader at the start of each.
    fn flash(geometry: &FlashGeometry) -> SimFlash<M> {
        let bank = geometry.bank_len() as usize;
        let mut flash = SimFlash::with_banks(bank);
        let map = BankMap::new(geometry, false);
        let loader: Vec<u8> = (0..map.loader.len).map(|i| (i * 31 + 7) as u8).collect();
        flash.load(map.loader.offset as usize, &loader);
        flash.load(map.other_loader.offset as usize, &loader);
        flash
    }

    fn state_and_floor(device: &Device<M, Self>) -> (Region, Region) {
        let map = device.bank_map();
        (map.state, map.floor)
    }

    /// The bootloader runs, and runs again after every reset it asks for.
    fn boot(device: &Device<M, Self>) -> Result<Self::Outcome, Self::Fault> {
        for _ in 0..4 {
            match device.boot_once()? {
                chunky_bank::BootOutcome::Reset => {}
                outcome => return Ok(outcome),
            }
        }
        panic!("the bootloader keeps resetting");
    }

    fn running(outcome: &Self::Outcome) -> Option<(ImageDescriptor, BootState)> {
        match *outcome {
            chunky_bank::BootOutcome::Run { image, state, .. } => Some((image, state)),
            chunky_bank::BootOutcome::Reset | chunky_bank::BootOutcome::Recovery { .. } => None,
        }
    }

    fn updater<'a>(device: &'a Device<M, Self>, _word: &'a mut [u8]) -> Self::Updater<'a> {
        BankUpdater::new(device.part(device.bank_map().state))
    }
}

impl<M: FlashModel> Backend<M> for InPlace {
    type Outcome = in_place::BootOutcome;
    type Fault = in_place::BootFault;
    type UpdaterError = chunky::PartError<SimError>;
    type Updater<'a> = InPlaceUpdater<Part<'a, SimFlash<M>>>;

    fn layout(chunk: u32, blocks: u32) -> FlashGeometry {
        in_place_layout::<M>(chunk, blocks)
    }

    fn flash(geometry: &FlashGeometry) -> SimFlash<M> {
        SimFlash::new(geometry.state.end().max(geometry.active.end()) as usize)
    }

    fn state_and_floor(device: &Device<M, Self>) -> (Region, Region) {
        (device.geometry.state, device.geometry.floor)
    }

    fn boot(device: &Device<M, Self>) -> Result<Self::Outcome, Self::Fault> {
        device.flash.borrow_mut().reset();
        device.slot_check()
    }

    fn running(outcome: &Self::Outcome) -> Option<(ImageDescriptor, BootState)> {
        match *outcome {
            in_place::BootOutcome::Run { image } => Some((image, BootState::Confirmed)),
            in_place::BootOutcome::Update { .. } => None,
        }
    }

    /// The updater knows from the boot decision whether the slot is valid; here the decision is made again.
    fn updater<'a>(device: &'a Device<M, Self>, _word: &'a mut [u8]) -> Self::Updater<'a> {
        let valid = matches!(device.slot_check(), Ok(in_place::BootOutcome::Run { .. }));
        InPlaceUpdater::new(device.part(device.geometry.state), valid)
    }
}

impl<M: FlashModel> Device<M, InPlace> {
    /// The bootloader's decision about the slot as it is now.
    fn slot_check(&self) -> Result<in_place::BootOutcome, in_place::BootFault> {
        let config = in_place::BootConfig {
            geometry: &self.geometry,
            trust: self.trust,
            product_id: self.product_id,
        };
        let mut buf = vec![0; self.geometry.chunk as usize];
        in_place::boot(
            &config,
            &mut ReadOnly::new(self.part(self.geometry.active)),
            &mut self.part(self.geometry.floor),
            &mut buf,
        )
    }
}

impl<M: FlashModel> Device<M, Bank> {
    /// Where the partitions are addressed right now.
    pub fn bank_map(&self) -> BankMap {
        BankMap::new(&self.geometry, self.flash.borrow().swapped())
    }

    /// One reset and one run of the bootloader, which may end in [`chunky_bank::BootOutcome::Reset`].
    pub fn boot_once(&self) -> Result<chunky_bank::BootOutcome, chunky_bank::BootFault> {
        self.flash.borrow_mut().reset();
        let config = chunky_bank::BootConfig {
            geometry: &self.geometry,
            trust: self.trust,
            product_id: self.product_id,
        };
        let map = self.bank_map();
        let mut buf = vec![0; self.geometry.chunk as usize];
        chunky_bank::boot(
            &config,
            BankParts {
                active: ReadOnly::new(self.part(map.active)),
                dfu: ReadOnly::new(self.part(map.dfu)),
                state: self.part(map.state),
                floor: self.part(map.floor),
                loader: ReadOnly::new(self.part(map.loader)),
                other_loader: ReadOnly::new(self.part(map.other_loader)),
            },
            &mut SimSwitch(&self.flash),
            &mut buf,
        )
    }
}

/// The application's `ww_dfu` node on a simulated device ([`Device::node`]).
pub type SimNode<'a, M, B> =
    ChunkyNode<'a, ReadOnly<Part<'a, SimFlash<M>>>, Part<'a, SimFlash<M>>, <B as Backend<M>>::Updater<'a>>;

/// Why [`Device::node`] made no node.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NodeError {
    /// The floor did not read (power was cut).
    Floor,
    /// `ChunkyNode::new` refused.
    Config(ConfigError),
}

/// The product name the simulated nodes report.
pub const SIM_PRODUCT: &str = "chunky-sim";

/// The simulated device.
pub struct Device<M: FlashModel, B = Swap> {
    /// The flash. Tests reach in to arm power cuts, inject faults and inspect.
    pub flash: RefCell<SimFlash<M>>,
    /// The layout.
    pub geometry: FlashGeometry,
    /// What the device's bootloader and application trust.
    pub trust: Trust,
    /// The device's product.
    pub product_id: u32,
    backend: PhantomData<B>,
}

impl<M: FlashModel, B: Backend<M>> Device<M, B> {
    /// A device with erased flash.
    pub fn new(geometry: FlashGeometry, trust: Trust, product_id: u32) -> Self {
        Self {
            flash: RefCell::new(B::flash(&geometry)),
            geometry,
            trust,
            product_id,
            backend: PhantomData,
        }
    }

    /// Factory programming: `image` goes into ACTIVE through the debug port.
    pub fn install(&self, image: &[u8]) {
        assert_eq!(image.len(), self.geometry.active.len as usize);
        self.flash
            .borrow_mut()
            .load(self.geometry.active.offset as usize, image);
    }

    /// A handle on one region, with full access: what a bootloader, or a compromised application, has.
    pub fn part(&self, region: Region) -> Part<'_, SimFlash<M>> {
        Part::new(&self.flash, region)
    }

    /// One reset: the bootloader runs and decides.
    pub fn boot(&self) -> Result<B::Outcome, B::Fault> {
        B::boot(self)
    }

    /// One reset, for code that only asks what runs afterwards: the image and its state, `None` when the
    /// bootloader does not jump, an error when it failed (power was cut).
    pub fn boot_running(&self) -> Result<Option<(ImageDescriptor, BootState)>, B::Fault> {
        self.boot().map(|outcome| B::running(&outcome))
    }

    /// The application hashes its flash.
    pub fn manifest(&self) -> Result<Vec<u8>, ManifestError> {
        let mut out = Vec::new();
        let mut buf = vec![0; self.geometry.chunk as usize];
        write_manifest(
            &self.geometry,
            &self.trust,
            &mut ReadOnly::new(self.part(self.geometry.active)),
            &mut ReadOnly::new(self.part(self.geometry.dfu)),
            &mut buf,
            |bytes| out.extend_from_slice(bytes),
        )?;
        Ok(out)
    }

    /// The version floor as the application reads it.
    pub fn floor(&self) -> u32 {
        let mut buf = [0; MAX_WRITE_SIZE];
        let (_, floor) = B::state_and_floor(self);
        read_floor(&mut self.part(floor), M::WRITE_SIZE, &mut buf).expect("the floor reads")
    }

    /// The application applies a plan as it arrives in one stream and, when the image verifies, marks it
    /// staged: steps are framed from their heads, as a receiver of a stream frames them.
    pub fn apply(&self, plan: &[u8]) -> Result<ImageDescriptor, ApplyError> {
        let (header, body) = plan
            .split_first_chunk::<PLAN_HEADER_LEN>()
            .ok_or(ApplyError::Incomplete)?;
        self.apply_with(header, |applier, step| {
            // In place a plan may begin in the middle: the applier knows where.
            let rest = body.get(applier.body_done() as usize..).unwrap_or_default();
            if rest.is_empty() {
                return Ok(false);
            }
            let len = applier.step_len(rest)?.ok_or(ApplyError::Incomplete)?;
            let bytes = rest.get(..len).ok_or(ApplyError::Incomplete)?;
            step(applier, bytes)?;
            Ok(true)
        })
    }

    /// The application applies a plan delivered one step per message (each message one encoded step).
    pub fn apply_steps(&self, header: &[u8; PLAN_HEADER_LEN], steps: &[&[u8]]) -> Result<ImageDescriptor, ApplyError> {
        self.apply_with(header, |applier, step| match steps.get(applier.steps_done() as usize) {
            Some(bytes) => step(applier, bytes).map(|()| true),
            None => Ok(false),
        })
    }

    /// Begins the plan, runs the steps `next` hands over (it returns false when there are no more), finishes.
    fn apply_with(
        &self,
        header: &[u8; PLAN_HEADER_LEN],
        mut next: impl FnMut(
            &mut Applier<'_>,
            &mut dyn FnMut(&mut Applier<'_>, &[u8]) -> Result<(), ApplyError>,
        ) -> Result<bool, ApplyError>,
    ) -> Result<ImageDescriptor, ApplyError> {
        let chunk = self.geometry.chunk as usize;
        let mut buf = vec![0; chunk];
        let mut word = [0; MAX_WRITE_SIZE];
        let mut backend = B::updater(self, &mut word[..M::WRITE_SIZE]);
        // The application's handles: ACTIVE read-only, DFU without the swap's spare page.
        let mut active = ReadOnly::new(self.part(self.geometry.active));
        let mut dfu = self.part(self.geometry.dfu).prefix(self.geometry.active.len);
        let floor = {
            let mut buf = [0; MAX_WRITE_SIZE];
            read_floor(
                &mut ReadOnly::new(self.part(B::state_and_floor(self).1)),
                M::WRITE_SIZE,
                &mut buf,
            )
            .map_err(|_| ApplyError::Flash)?
        };

        let mut applier = Applier::begin(
            &self.geometry,
            header,
            &self.trust,
            self.product_id,
            floor,
            &mut backend,
        )?;
        let mut step = |applier: &mut Applier<'_>, bytes: &[u8]| {
            applier.keep_progress(&mut backend)?;
            applier.step(bytes, &mut active, &mut dfu, &mut buf)?;
            applier.keep_progress(&mut backend)
        };
        let ran = loop {
            match next(&mut applier, &mut step) {
                Ok(true) => {}
                Ok(false) => break Ok(()),
                Err(e) => break Err(e),
            }
        };
        if let Err(e) = ran {
            applier.step_refused(&e, &mut backend)?;
            return Err(e);
        }
        applier.finish(&mut dfu, &mut backend, &mut buf)
    }

    /// In place: where the updater would go on with the plan of `header`, as step index and body offset. `None` when
    /// it has no record of it. Writes nothing.
    pub fn resume_point(&self, header: &[u8; PLAN_HEADER_LEN]) -> Result<Option<(u32, u32)>, ApplyError> {
        let mut word = [0; MAX_WRITE_SIZE];
        let mut backend = B::updater(self, &mut word[..M::WRITE_SIZE]);
        let applier = Applier::begin(&self.geometry, header, &self.trust, self.product_id, 0, &mut backend)?;
        Ok(applier.resumed().then(|| (applier.steps_done(), applier.body_done())))
    }

    /// The application's `ww_dfu` node (`chunky_ww`), as a firmware makes it at start: the floor read once, ACTIVE
    /// read-only, DFU without the swap's spare page. `word` is one write unit, `buf` two chunks.
    pub fn node<'a>(
        &'a self,
        limits: Limits,
        word: &'a mut [u8],
        buf: &'a mut [u8],
    ) -> Result<SimNode<'a, M, B>, NodeError> {
        let floor = {
            let mut buf = [0; MAX_WRITE_SIZE];
            read_floor(
                &mut ReadOnly::new(self.part(B::state_and_floor(self).1)),
                M::WRITE_SIZE,
                &mut buf,
            )
            .map_err(|_| NodeError::Floor)?
        };
        let config = NodeConfig {
            geometry: &self.geometry,
            trust: self.trust,
            product_id: self.product_id,
            product: SIM_PRODUCT,
            floor,
            limits,
        };
        ChunkyNode::new(
            config,
            ReadOnly::new(self.part(self.geometry.active)),
            self.part(self.geometry.dfu).prefix(self.geometry.active.len),
            B::updater(self, word),
            buf,
        )
        .map_err(NodeError::Config)
    }

    /// The application reports where it stands.
    pub fn boot_state(&self) -> Result<BootState, B::UpdaterError> {
        let mut word = [0; MAX_WRITE_SIZE];
        B::updater(self, &mut word[..M::WRITE_SIZE]).boot_state()
    }

    /// The application confirms the running image.
    pub fn confirm(&self) -> Result<(), B::UpdaterError> {
        let mut word = [0; MAX_WRITE_SIZE];
        B::updater(self, &mut word[..M::WRITE_SIZE]).confirm()
    }

    /// What a compromised application can do: ask for a switch without anything having been verified.
    pub fn mark_staged_unchecked(&self) -> Result<(), B::UpdaterError> {
        let mut word = [0; MAX_WRITE_SIZE];
        B::updater(self, &mut word[..M::WRITE_SIZE]).mark_staged()
    }

    /// The raw bytes of a region, whatever the ECC state.
    pub fn dump(&self, region: Region) -> Vec<u8> {
        self.flash.borrow().dump(region.offset as usize, region.len as usize)
    }
}
