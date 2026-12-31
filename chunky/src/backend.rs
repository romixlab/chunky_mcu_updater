//! What the delta layer needs from a boot backend.
//!
//! The delta layer stages an image into DFU and does not care how the device switches to it. With two slots the
//! backend is embassy-boot swap (`chunky_swap`), hardware bank swap (`chunky_bank`) or the RP2350 boot ROM. With one
//! slot it is [`crate::in_place`], the only one that keeps the progress of a plan.

use crate::plan::PLAN_HEADER_LEN;
use crate::progress::{Checkpoint, Found};

/// Where the device stands between two updates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BootState {
    /// The running image is confirmed. An update may be staged.
    Confirmed,
    /// The last update did not confirm and was reverted. An update may be staged.
    Reverted,
    /// An update is staged and waits for the reboot.
    Staged,
    /// The running image is on its trial boot: it must confirm, or the next reset reverts it.
    Trial,
    /// In place: the slot holds no valid image, and the updater waits for a plan or runs one.
    Updating,
}

impl BootState {
    /// True when an update may be written: not while DFU holds the image to switch or revert to.
    pub fn may_stage(self) -> bool {
        matches!(self, BootState::Confirmed | BootState::Reverted | BootState::Updating)
    }
}

/// The application's handle on the boot backend.
pub trait BootBackend {
    /// Backend error.
    type Error;

    /// Where the device stands.
    fn boot_state(&mut self) -> Result<BootState, Self::Error>;

    /// The image in DFU is complete and verified: switch to it at the next reset.
    fn mark_staged(&mut self) -> Result<(), Self::Error>;

    /// The running image works: keep it. Writes only on the trial image; does nothing in any other state.
    fn confirm(&mut self) -> Result<(), Self::Error>;

    /// Withdraws a staged image before the switch to it has started: the running image stays after the next
    /// reset, and DFU may be written again. Does nothing in any other state.
    fn unstage(&mut self) -> Result<(), Self::Error>;

    /// In place: how far the plan with this header got before a reset. Writes nothing. With two slots the hash list
    /// is the only progress record, and this and the methods below do nothing.
    fn find_progress(&mut self, _header: &[u8; PLAN_HEADER_LEN]) -> Result<Found, Self::Error> {
        Ok(Found::Nothing)
    }

    /// In place: the first step of this plan since the reset is about to run, so the slot no longer holds a valid
    /// image. `found` is what [`find_progress`](Self::find_progress) said of it.
    fn start_progress(&mut self, _header: &[u8; PLAN_HEADER_LEN], _found: Found) -> Result<(), Self::Error> {
        Ok(())
    }

    /// In place: every step of the plan up to the end of this erase block has run.
    fn block_done(&mut self, _header: &[u8; PLAN_HEADER_LEN], _done: &Checkpoint) -> Result<(), Self::Error> {
        Ok(())
    }

    /// In place: the plan ran and did not give the image it announced. Its progress must not be used again.
    fn drop_progress(&mut self) -> Result<(), Self::Error> {
        Ok(())
    }
}
