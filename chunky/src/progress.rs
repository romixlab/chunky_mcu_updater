//! The progress record of an update in place (SPEC §9.3): where to go on after a power cut.
//!
//! In place the slot is not bootable from the first erase until the last program, so the updater keeps in flash
//! which plan it was running and which erase blocks are finished. After a cut it answers the host in one message
//! with the step to go on from. That step is always the ERASE of the block that was in flight: a cut program
//! leaves a chunk that is neither blank nor right, and only an erase makes it programmable again.
//!
//! # Layout
//!
//! The record fills the STATE partition of an in-place geometry:
//!
//! | Bytes | Content |
//! |---|---|
//! | 145, padded with `0xFF` to a write unit | the plan header, byte for byte |
//! | 8 per erase block, padded with `0xFF` to a write unit | the flag of that block, written once |
//!
//! A flag says that every step up to and including its block has run: `u16` ERASE steps and `u16` WRITE steps since
//! the start of the plan, then the first 4 bytes of a SHA-256 over the header, the block's index and the two counts.
//! The counts give the next step's index and its offset in the plan body, because a plan in place has no COPY.
//!
//! # What a torn record does
//!
//! Nothing in the record is believed because it is there:
//!
//! - A header that faults on ECC, is torn or belongs to another plan is no record. The host then reads the hash list
//!   and plans again, which always works.
//! - A flag that faults or fails its check is skipped, and the nearest valid one before it counts. A block is then
//!   done once more, which costs time only.
//! - A plan that the engine refuses, or that ends in another image than it announced, loses its record
//!   (`Applier::step_refused`, `Applier::finish`): the header does not cover the steps, so a second plan to the same
//!   image could meet the record of the first.
//! - A flag that is not blank is never written again: the flag of a later block says the same and more.
//!
//! The partition is erased once per plan, before the first step of a new plan, and the header is overwritten with
//! zeros first, so an erase that is cut short cannot leave a record that looks whole.

use embedded_storage::nor_flash::NorFlash;
use sha2::{Digest, Sha256};

use crate::ecc::{EccError, ReadFault, try_read};
use crate::hash::is_blank;
use crate::plan::PLAN_HEADER_LEN;

/// Bytes of a flag before padding.
pub const FLAG_LEN: usize = 8;

/// Largest write unit the record handles (STM32H7: 32 bytes).
pub const WRITE_SIZE_MAX: usize = 32;

/// Buffer for the padded header.
const HEADER_BUF_LEN: usize = PLAN_HEADER_LEN.next_multiple_of(WRITE_SIZE_MAX);

/// Bytes the header takes in flash with write units of `write` bytes.
const fn header_len(write: u32) -> u32 {
    (PLAN_HEADER_LEN as u32).next_multiple_of(write)
}

/// Bytes one flag takes in flash with write units of `write` bytes.
const fn flag_len(write: u32) -> u32 {
    (FLAG_LEN as u32).next_multiple_of(write)
}

/// Bytes the record of a slot of `blocks` erase blocks takes with write units of `write` bytes.
pub const fn record_len(blocks: u32, write: u32) -> u64 {
    header_len(write) as u64 + blocks as u64 * flag_len(write) as u64
}

/// The last finished erase block of a plan, and the steps run up to its end.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Checkpoint {
    /// Erase block of the slot.
    pub block: u16,
    /// ERASE steps run since the start of the plan.
    pub erases: u16,
    /// WRITE steps run since the start of the plan.
    pub writes: u16,
}

impl Checkpoint {
    fn encode(&self, header: &[u8; PLAN_HEADER_LEN]) -> [u8; FLAG_LEN] {
        let [e0, e1] = self.erases.to_le_bytes();
        let [w0, w1] = self.writes.to_le_bytes();
        let mut sha = Sha256::new();
        sha.update(header);
        sha.update(self.block.to_le_bytes());
        sha.update([e0, e1, w0, w1]);
        let check = sha.finalize();
        [e0, e1, w0, w1, check[0], check[1], check[2], check[3]]
    }

    fn decode(header: &[u8; PLAN_HEADER_LEN], block: u16, flag: &[u8; FLAG_LEN]) -> Option<Self> {
        let checkpoint = Self {
            block,
            erases: u16::from_le_bytes([flag[0], flag[1]]),
            writes: u16::from_le_bytes([flag[2], flag[3]]),
        };
        (checkpoint.encode(header) == *flag).then_some(checkpoint)
    }
}

/// What the record says about a plan.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Found {
    /// Nothing: there is no readable record of this plan.
    Nothing,
    /// The plan was started and no block of it is known to be finished.
    Started,
    /// The plan was started and is finished up to here.
    UpTo(Checkpoint),
}

/// The progress record in its partition.
#[derive(Clone, Debug)]
pub struct Record<F> {
    flash: F,
}

impl<F> Record<F>
where
    F: NorFlash,
    F::Error: EccError,
{
    /// The record in `flash`, the whole STATE partition.
    pub fn new(flash: F) -> Self {
        const {
            assert!(
                F::WRITE_SIZE <= WRITE_SIZE_MAX,
                "the record handles write units up to 32 bytes"
            )
        };
        Self { flash }
    }

    /// Looks for a record of the plan with this header. Writes nothing.
    pub fn find(&mut self, header: &[u8; PLAN_HEADER_LEN]) -> Result<Found, F::Error> {
        let mut buf = [0; HEADER_BUF_LEN];
        let stored = &mut buf[..header_len(F::WRITE_SIZE as u32) as usize];
        match try_read(&mut self.flash, 0, stored) {
            Ok(()) if stored.starts_with(header) => {}
            Ok(()) | Err(ReadFault::Ecc) => return Ok(Found::Nothing),
            Err(ReadFault::Flash(e)) => return Err(e),
        }
        for block in (0..self.flags()).rev() {
            if let Some(flag) = self.read_flag(block)?
                && let Some(checkpoint) = Checkpoint::decode(header, block, &flag)
            {
                return Ok(Found::UpTo(checkpoint));
            }
        }
        Ok(Found::Started)
    }

    /// Starts the record of a new plan: whatever record is there is gone afterwards. The one erase of a plan.
    pub fn start(&mut self, header: &[u8; PLAN_HEADER_LEN]) -> Result<(), F::Error> {
        self.void()?;
        self.flash.erase(0, self.flash.capacity() as u32)?;
        let mut buf = [0xFF; HEADER_BUF_LEN];
        buf[..PLAN_HEADER_LEN].copy_from_slice(header);
        self.flash.write(0, &buf[..header_len(F::WRITE_SIZE as u32) as usize])
    }

    /// Writes the flag of a finished block, unless something is there already.
    pub fn finish_block(&mut self, header: &[u8; PLAN_HEADER_LEN], done: &Checkpoint) -> Result<(), F::Error> {
        let mut buf = [0; WRITE_SIZE_MAX];
        let flag = &mut buf[..flag_len(F::WRITE_SIZE as u32) as usize];
        let at = Self::flag_at(done.block);
        match try_read(&mut self.flash, at, flag) {
            Ok(()) if is_blank(flag) => {}
            Ok(()) | Err(ReadFault::Ecc) => return Ok(()),
            Err(ReadFault::Flash(e)) => return Err(e),
        }
        flag[..FLAG_LEN].copy_from_slice(&done.encode(header));
        self.flash.write(at, flag)
    }

    /// Makes the record unusable without an erase: zeros over the start of the header.
    pub fn void(&mut self) -> Result<(), F::Error> {
        let mut buf = [0; WRITE_SIZE_MAX];
        let unit = &mut buf[..F::WRITE_SIZE];
        match try_read(&mut self.flash, 0, unit) {
            Ok(()) if unit.iter().all(|&b| b == 0) => return Ok(()),
            Ok(()) | Err(ReadFault::Ecc) => {}
            Err(ReadFault::Flash(e)) => return Err(e),
        }
        // Zeros go over anything on every family. On H7 the word may fault afterwards, which is no record either.
        unit.fill(0);
        self.flash.write(0, unit)
    }

    /// Flags the partition has room for.
    fn flags(&self) -> u16 {
        let write = F::WRITE_SIZE as u32;
        let room = (self.flash.capacity() as u32).saturating_sub(header_len(write));
        u16::try_from(room / flag_len(write)).unwrap_or(u16::MAX)
    }

    fn flag_at(block: u16) -> u32 {
        let write = F::WRITE_SIZE as u32;
        header_len(write) + block as u32 * flag_len(write)
    }

    /// The flag of `block`, `None` when it is blank or faults.
    fn read_flag(&mut self, block: u16) -> Result<Option<[u8; FLAG_LEN]>, F::Error> {
        let mut buf = [0; WRITE_SIZE_MAX];
        let stored = &mut buf[..flag_len(F::WRITE_SIZE as u32) as usize];
        match try_read(&mut self.flash, Self::flag_at(block), stored) {
            Ok(()) if is_blank(stored) => Ok(None),
            Ok(()) => Ok(stored.first_chunk().copied()),
            Err(ReadFault::Ecc) => Ok(None),
            Err(ReadFault::Flash(e)) => Err(e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_record_of_the_b129a_fits_a_page() {
        // 145 bytes of header in 8-byte units, 219 pages of 2 KB.
        assert_eq!(record_len(219, 8), 152 + 219 * 8);
        const { assert!(record_len(219, 8) <= 2048) };
        // One flash word per flag on H7.
        assert_eq!(record_len(3, 32), 160 + 3 * 32);
        assert_eq!(record_len(90, 4), 148 + 90 * 8);
        assert_eq!(record_len(4, 1), 145 + 4 * 8);
    }

    #[test]
    fn a_flag_is_bound_to_its_plan_its_block_and_its_counts() {
        let header = [7; PLAN_HEADER_LEN];
        let done = Checkpoint {
            block: 5,
            erases: 3,
            writes: 4,
        };
        let flag = done.encode(&header);
        assert_eq!(Checkpoint::decode(&header, 5, &flag), Some(done));
        assert_eq!(Checkpoint::decode(&header, 6, &flag), None);
        assert_eq!(Checkpoint::decode(&[8; PLAN_HEADER_LEN], 5, &flag), None);
        for bit in 0..FLAG_LEN * 8 {
            let mut torn = flag;
            torn[bit / 8] ^= 1 << (bit % 8);
            assert_eq!(Checkpoint::decode(&header, 5, &torn), None, "bit {bit}");
        }
        for fill in [0x00, 0xFF] {
            assert_eq!(Checkpoint::decode(&header, 5, &[fill; FLAG_LEN]), None);
        }
    }
}
