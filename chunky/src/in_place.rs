//! The boot backend for one image slot that an updater rewrites in place (SPEC §8.3, BOOT-6).
//!
//! There is one question at a reset: does the slot hold a verified image or not. If it does, it runs. If not, the
//! device stays in the updater, which is the bootloader itself or a golden image at its own address, and waits for a
//! plan. There is no trial boot and nothing to revert to: the old image is gone with the first erase.
//!
//! - [`boot`] is the bootloader's decision.
//! - [`InPlaceUpdater`] is the updater's [`BootBackend`]. It keeps the progress record ([`crate::progress`]).
//!
//! A device without a FLOOR partition has no stored version floor. While the slot is invalid, nothing on the device
//! remembers which version it ran, so an older release signed with the trusted key is accepted (SECURITY.md).

use embedded_storage::nor_flash::{NorFlash, ReadNorFlash};

use crate::backend::{BootBackend, BootState};
use crate::descriptor::{Expect, ImageDescriptor, ImageError, Trust, verify_image};
use crate::ecc::EccError;
use crate::floor::{FloorError, raise_floor, read_floor};
use crate::geometry::FlashGeometry;
use crate::plan::PLAN_HEADER_LEN;
use crate::progress::{Checkpoint, Found, Record};

/// What the bootloader needs to know about the device.
#[derive(Clone, Copy, Debug)]
pub struct BootConfig<'a> {
    /// The flash layout.
    pub geometry: &'a FlashGeometry,
    /// What images this device accepts.
    pub trust: Trust,
    /// This device's product.
    pub product_id: u32,
}

/// What the bootloader decided.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BootOutcome {
    /// Jump to the slot: it holds this verified image.
    Run {
        /// The image in the slot.
        image: ImageDescriptor,
    },
    /// The slot holds no valid image: stay in the updater. Never jump to the slot.
    Update {
        /// Why the slot is refused.
        reason: ImageError,
    },
}

/// The flash failed (or, in the simulator, power was cut). Nothing can be decided: reset and try again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BootFault;

/// The bootloader's whole decision. Call it once per reset.
///
/// `slot` is the image slot, `floor` the FLOOR partition (empty where the layout has none), `buf` scratch of one
/// chunk. A verified image raises the floor to its security counter: without a trial boot, valid is confirmed.
///
/// # Panics
///
/// When `buf` is shorter than a chunk.
pub fn boot<A, C>(config: &BootConfig, slot: &mut A, floor: &mut C, buf: &mut [u8]) -> Result<BootOutcome, BootFault>
where
    A: ReadNorFlash,
    A::Error: EccError,
    C: NorFlash,
    C::Error: EccError,
{
    let geometry = config.geometry;
    let buf = &mut buf[..geometry.chunk as usize];
    let Ok(floor_now) = read_floor(floor, C::WRITE_SIZE, buf) else {
        return Err(BootFault);
    };
    let expect = Expect {
        product_id: config.product_id,
        geometry_id: geometry.id(),
        image_len: geometry.image_len(),
        floor: floor_now,
    };
    let image = match verify_image(slot, &config.trust, &expect, buf) {
        Ok(image) => image,
        Err(ImageError::Flash) => return Err(BootFault),
        Err(reason) => return Ok(BootOutcome::Update { reason }),
    };
    if image.security_counter > floor_now {
        match raise_floor(floor, image.security_counter, buf) {
            // No FLOOR partition, or a counter beyond it: it cannot be recorded, and the image stays bootable.
            Ok(_) | Err(FloorError::Exhausted) => {}
            Err(FloorError::Flash(_)) => return Err(BootFault),
        }
    }
    Ok(BootOutcome::Run { image })
}

/// The updater's handle on the slot's state: is there a valid image, and how far is the update.
#[derive(Clone, Debug)]
pub struct InPlaceUpdater<S> {
    record: Record<S>,
    image_valid: bool,
}

impl<S> InPlaceUpdater<S>
where
    S: NorFlash,
    S::Error: EccError,
{
    /// `state` is the STATE partition. `image_valid` is whether the slot holds a verified image right now: true
    /// after [`BootOutcome::Run`], false after [`BootOutcome::Update`].
    pub fn new(state: S, image_valid: bool) -> Self {
        Self {
            record: Record::new(state),
            image_valid,
        }
    }
}

impl<S> BootBackend for InPlaceUpdater<S>
where
    S: NorFlash,
    S::Error: EccError,
{
    type Error = S::Error;

    fn boot_state(&mut self) -> Result<BootState, S::Error> {
        Ok(if self.image_valid {
            BootState::Confirmed
        } else {
            BootState::Updating
        })
    }

    /// The slot holds the verified image. That it verifies is what makes it bootable; the record has done its work.
    fn mark_staged(&mut self) -> Result<(), S::Error> {
        self.record.void()?;
        self.image_valid = true;
        Ok(())
    }

    /// Nothing to do: there is no trial boot.
    fn confirm(&mut self) -> Result<(), S::Error> {
        Ok(())
    }

    /// Nothing to do: nothing is ever staged.
    fn unstage(&mut self) -> Result<(), S::Error> {
        Ok(())
    }

    fn find_progress(&mut self, header: &[u8; PLAN_HEADER_LEN]) -> Result<Found, S::Error> {
        self.record.find(header)
    }

    fn start_progress(&mut self, header: &[u8; PLAN_HEADER_LEN], found: Found) -> Result<(), S::Error> {
        self.image_valid = false;
        match found {
            Found::Nothing => self.record.start(header),
            Found::Started | Found::UpTo(_) => Ok(()),
        }
    }

    fn block_done(&mut self, header: &[u8; PLAN_HEADER_LEN], done: &Checkpoint) -> Result<(), S::Error> {
        self.record.finish_block(header, done)
    }

    fn drop_progress(&mut self) -> Result<(), S::Error> {
        self.record.void()
    }
}
