//! What the served app needs of a simulated device, whatever its flash and boot backend: the API root of a test is
//! implemented for one type, the devices differ.

use chunky::BootBackend;
use chunky::ecc::EccError;
use chunky_sim::{Backend, Device, FlashModel};
use chunky_ww::ChunkyNode;
use embedded_storage::nor_flash::{NorFlash, ReadNorFlash};
use ww_dfu::{
    BootState, ChunkState, Error, NodeInfo, PlanAck, Progress, Session, Slot, SlotLayout, StageEvent, StageLimits,
    Target,
};

/// The flash of a simulated device, as faults and checks reach for it.
pub trait SimFlashPort {
    /// Writes and erases so far.
    fn ops(&self) -> u64;
    /// A power cut has hit.
    fn is_dead(&self) -> bool;
    /// Puts `data` at `offset`, as a programmer on the debug port would.
    fn load(&self, offset: usize, data: &[u8]);
}

impl<M: FlashModel, B: Backend<M>> SimFlashPort for Device<M, B> {
    fn ops(&self) -> u64 {
        self.flash.borrow().ops()
    }

    fn is_dead(&self) -> bool {
        self.flash.borrow().is_dead()
    }

    fn load(&self, offset: usize, data: &[u8]) {
        self.flash.borrow_mut().load(offset, data);
    }
}

/// The calls of `chunky_ww`'s node.
pub trait DfuNode {
    fn node(&self) -> NodeInfo<'static>;
    fn boot_state(&mut self) -> Result<BootState, Error>;
    fn confirm(&mut self) -> Result<(), Error>;
    fn revert(&mut self) -> Result<(), Error>;
    fn layout(&self, slot: Slot) -> Result<SlotLayout, Error>;
    fn manifest_digest(&mut self, slot: Slot) -> Result<[u8; 8], Error>;
    fn chunks(&mut self, slot: Slot, first: u16, count: u16, out: &mut [ChunkState]) -> Result<usize, Error>;
    fn limits(&self) -> StageLimits;
    fn next_event(&mut self) -> Option<StageEvent>;
    fn begin(&mut self, target: Target, header: &[u8]) -> Result<Session, Error>;
    fn begin_bulk(&mut self, target: Target, header: &[u8], total_len: u32, ack_every: u32) -> Result<Session, Error>;
    fn segment(&mut self, offset: u32, data: &[u8]) -> Option<PlanAck>;
    fn erase(&mut self, index: u32, block: u16) -> Result<(), Error>;
    fn copy(&mut self, index: u32, dst: u16, src: u16, hash: [u8; 8]) -> Result<(), Error>;
    fn write(&mut self, index: u32, dst: u16, hash: [u8; 8], offset: u32, data: &[u8]) -> Result<(), Error>;
    fn progress(&self) -> Result<Progress, Error>;
    fn finish(&mut self) -> Result<BootState, Error>;
    fn abort(&mut self);
}

impl<A, D, B> DfuNode for ChunkyNode<'static, A, D, B>
where
    A: ReadNorFlash,
    A::Error: EccError,
    D: NorFlash,
    D::Error: EccError,
    B: BootBackend,
{
    fn node(&self) -> NodeInfo<'static> {
        ChunkyNode::node(self)
    }

    fn boot_state(&mut self) -> Result<BootState, Error> {
        ChunkyNode::boot_state(self)
    }

    fn confirm(&mut self) -> Result<(), Error> {
        ChunkyNode::confirm(self)
    }

    fn revert(&mut self) -> Result<(), Error> {
        ChunkyNode::revert(self)
    }

    fn layout(&self, slot: Slot) -> Result<SlotLayout, Error> {
        ChunkyNode::layout(self, slot)
    }

    fn manifest_digest(&mut self, slot: Slot) -> Result<[u8; 8], Error> {
        ChunkyNode::manifest_digest(self, slot)
    }

    fn chunks(&mut self, slot: Slot, first: u16, count: u16, out: &mut [ChunkState]) -> Result<usize, Error> {
        ChunkyNode::chunks(self, slot, first, count, out)
    }

    fn limits(&self) -> StageLimits {
        ChunkyNode::limits(self)
    }

    fn next_event(&mut self) -> Option<StageEvent> {
        ChunkyNode::next_event(self)
    }

    fn begin(&mut self, target: Target, header: &[u8]) -> Result<Session, Error> {
        ChunkyNode::begin(self, target, header)
    }

    fn begin_bulk(&mut self, target: Target, header: &[u8], total_len: u32, ack_every: u32) -> Result<Session, Error> {
        ChunkyNode::begin_bulk(self, target, header, total_len, ack_every)
    }

    fn segment(&mut self, offset: u32, data: &[u8]) -> Option<PlanAck> {
        ChunkyNode::segment(self, offset, data)
    }

    fn erase(&mut self, index: u32, block: u16) -> Result<(), Error> {
        ChunkyNode::erase(self, index, block)
    }

    fn copy(&mut self, index: u32, dst: u16, src: u16, hash: [u8; 8]) -> Result<(), Error> {
        ChunkyNode::copy(self, index, dst, src, hash)
    }

    fn write(&mut self, index: u32, dst: u16, hash: [u8; 8], offset: u32, data: &[u8]) -> Result<(), Error> {
        ChunkyNode::write(self, index, dst, hash, offset, data)
    }

    fn progress(&self) -> Result<Progress, Error> {
        ChunkyNode::progress(self)
    }

    fn finish(&mut self) -> Result<BootState, Error> {
        ChunkyNode::finish(self)
    }

    fn abort(&mut self) {
        ChunkyNode::abort(self);
    }
}
