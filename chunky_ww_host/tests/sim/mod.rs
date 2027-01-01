//! A simulated B135 for the host: `chunky_sim`'s device on the STM32H725IG layout, its app serving `ww_dfu` with
//! `chunky_ww` on `ww_device::Server`, over the simulated USB high speed (512 B packets) of
//! `wire_weaver_client::in_process`. Every reset runs the bootloader (`chunky_swap::boot` on the simulated flash)
//! and starts a new node, as the firmware does; the path stands in for the USB serial number.
//!
//! [`Faults`] make the device misbehave the ways a host must survive: a reply lost, DFU changed under the plan, a
//! trial image that never confirms. [`Lossy`] puts it behind a slow UDP link (`in_process::udp_device`) that loses
//! datagrams both ways, swaps neighbours and can be cut for a while.
//!
//! [`one_slot`] is the other board, one slot written in place by its bootloader, behind the same server.

pub mod one_slot;
mod served;

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chunky::chips::STM32H725IG;
use chunky::descriptor::Trust;
use chunky_sim::{Device, H7, Swap};
use chunky_ww::Limits;
use chunky_ww_host::Reconnect;
use tokio::sync::mpsc;
use wire_weaver::WireWeaverAsyncApiBackend;
use wire_weaver::prelude::*;
use wire_weaver_client::DynClient;
use wire_weaver_client::in_process::{self, TokioClock};
use ww_client_server::StreamSideband;
use ww_device::{DisconnectReason, LinkConfig, SessionKey};
use ww_dfu::{
    AckEvery, BootState, BootTarget, ChunkState, Error, MAX_CHUNKS_PAGE, NodeInfo, Offers, PlanSegment, Progress, Role,
    Session, Slot, SlotLayout, StageLimits, Target,
};
use ww_si::units::{Block, Byte, Chunk, Step};
use ww_si::{Bytes, Count, Index};
use ww_stream::sink::SinkCredit;

use served::{DfuNode, SimFlashPort};

const MAX_MESSAGE: usize = 2048;
/// USB high speed bulk endpoints.
const USB_PACKET: usize = 512;
/// A reset and the USB enumeration after it.
const REENUMERATE: Duration = Duration::from_millis(30);

/// Product id of the simulated device.
pub const PRODUCT: u32 = 0x0B13_5001;

/// What a trial image does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SelfTest {
    /// Confirms itself this long after it started.
    Passes(Duration),
    /// Resets this long after it started, without a confirm (it crashed): the bootloader reverts.
    Crashes(Duration),
}

/// Ways the device misbehaves.
#[derive(Clone, Debug)]
pub struct Faults {
    /// The reply to the first call of this step is lost (the node did the step).
    pub lose_reply_of_step: Option<u32>,
    /// At the first `begin`, this chunk of DFU is programmed behind the host's back (it planned on it being blank).
    pub dirty_dfu_chunk: Option<u16>,
    /// What a trial image does.
    pub self_test: SelfTest,
    /// A lossy UDP link instead of USB.
    pub lossy: Option<Lossy>,
    /// Power is cut at this flash operation, counted from the device's start: the app dies without a reply and
    /// the device starts again.
    pub cut_at_op: Option<u64>,
    /// The device resets, without a reply, after each of these step calls and plan segments, counted together from the
    /// device's start. The node did what it was asked.
    pub reset_at_calls: Vec<u32>,
    /// The device resets at every `begin`, without a reply.
    pub reset_at_begin: bool,
    /// What happens at the first `finish`, which the node has done by then.
    pub at_finish: AtFinish,
    /// The device does not start again after a reset.
    pub stays_off: bool,
    /// Somebody else puts this image into ACTIVE while the device is off after its first reset.
    pub other_image: Option<Vec<u8>>,
}

/// What happens at the first `Stage::finish`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AtFinish {
    /// The reply goes out.
    #[default]
    Answers,
    /// The device resets before the reply.
    Resets,
    /// The lossy link is cut before the reply, until the host connects again.
    LinkCut,
}

impl Default for Faults {
    fn default() -> Self {
        Self {
            lose_reply_of_step: None,
            dirty_dfu_chunk: None,
            self_test: SelfTest::Passes(Duration::from_millis(100)),
            lossy: None,
            cut_at_op: None,
            reset_at_calls: Vec::new(),
            reset_at_begin: false,
            at_finish: AtFinish::Answers,
            stays_off: false,
            other_image: None,
        }
    }
}

/// A slow UDP link that loses and reorders datagrams, from a seed: the same seed loses the same datagrams of the
/// same exchange.
#[derive(Clone, Copy, Debug)]
pub struct Lossy {
    /// Seeds the losses.
    pub seed: u64,
    /// Datagrams lost, per mille, each way.
    pub lose: u32,
    /// Datagrams held back behind the next one, per mille, each way.
    pub swap: u32,
    /// Every datagram from the device waits this long (a slow link).
    pub delay: Duration,
}

/// A boot of the device, as the test sees it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Boot {
    /// Version of the image that runs.
    pub version: u32,
    /// Its state.
    pub state: chunky::BootState,
}

/// A running simulated device on its own thread (the simulator is single threaded, as a firmware is), stopped
/// when dropped.
pub struct SimB135 {
    /// Where the host finds it.
    pub path: String,
    boots: mpsc::UnboundedReceiver<Boot>,
    _stop: mpsc::UnboundedSender<()>,
    link: Arc<LinkState>,
}

/// What the test sees of the device's link and app, shared with the device thread.
#[derive(Debug, Default)]
pub struct LinkState {
    /// The lossy link passes nothing while set.
    pub cut: AtomicBool,
    /// Datagrams the lossy link lost or swapped.
    pub lost: AtomicU32,
    /// `StageBulk::plan` segments the app took.
    pub segments: AtomicU32,
    /// `Stage` step calls the app took.
    pub steps: AtomicU32,
    /// Flash operations at the first plan segment, from the device's start.
    pub first_segment_op: AtomicU64,
    /// Flash operations after the last finish.
    pub finish_op: AtomicU64,
    /// Power cuts that hit.
    pub cuts: AtomicU32,
    /// `Inventory::chunks` calls the app answered: the manifest, page by page.
    pub pages: AtomicU32,
}

impl SimB135 {
    /// A device named `name` (unique per test) whose ACTIVE holds `image`, trusting `trust`, with `limits`.
    pub fn start(name: &str, image: Vec<u8>, trust: Trust, limits: Limits, faults: Faults) -> SimB135 {
        let path = format!("chunky/{name}");
        let faults = Arc::new(Mutex::new(faults));
        let (boots_tx, boots) = mpsc::unbounded_channel();
        let (stop_tx, stop_rx) = mpsc::unbounded_channel();
        let t_path = path.clone();
        let link = Arc::new(LinkState::default());
        let t_link = link.clone();
        std::thread::spawn(move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(device_thread(
                    t_path, image, trust, limits, faults, t_link, boots_tx, stop_rx,
                ))
        });
        SimB135 {
            path,
            boots,
            _stop: stop_tx,
            link,
        }
    }

    /// The link and what the app took.
    pub fn link(&self) -> Arc<LinkState> {
        self.link.clone()
    }

    /// Waits for the next boot.
    pub async fn booted(&mut self) -> Boot {
        tokio::time::timeout(Duration::from_secs(10), self.boots.recv())
            .await
            .expect("the device boots")
            .expect("the device thread runs")
    }

    /// Connects to the device that runs now.
    pub async fn connect(&self) -> DynClient {
        connect(&self.path, Duration::from_secs(5)).await.expect("connects")
    }
}

async fn connect(path: &str, timeout: Duration) -> Result<DynClient, String> {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        match connect_once(path).await {
            Ok(device) => return Ok(device),
            Err(e) if tokio::time::Instant::now() >= deadline => return Err(e),
            Err(_) => tokio::time::sleep(Duration::from_millis(10)).await,
        }
    }
}

async fn connect_once(path: &str) -> Result<DynClient, String> {
    let path = path.to_string();
    DynClient::traits_only(move |c| c.in_process_path(path.clone()))
        .connect()
        .await
        .map_err(|e| format!("{e:#}"))
}

/// Reconnects the host as a real one does on USB: waits until the device has reset and enumerated again, then
/// connects by its serial number (the path). Records what booted. A lossy link that is cut comes back at the first
/// search, and the device behind it did not reset.
pub struct Follow<'a> {
    pub device: &'a mut SimB135,
    pub boots: Vec<Boot>,
}

impl Follow<'_> {
    /// The device after its next reset.
    pub async fn reconnect_now(&mut self) -> DynClient {
        self.reconnect(BootTarget::App, Duration::from_secs(5))
            .await
            .expect("the device comes back")
    }
}

impl Reconnect for Follow<'_> {
    async fn reconnect(&mut self, _into: BootTarget, timeout: Duration) -> Result<DynClient, String> {
        if self.device.link.cut.swap(false, Ordering::Relaxed) {
            return connect(&self.device.path, timeout).await;
        }
        let boot = tokio::time::timeout(timeout, self.device.boots.recv())
            .await
            .map_err(|_| "the device did not come back".to_string())?
            .ok_or("the device thread stopped")?;
        self.boots.push(boot);
        connect(&self.device.path, timeout).await
    }
}

#[allow(clippy::too_many_arguments)] // the device's whole start: what a test sets up and the channels out
async fn device_thread(
    path: String,
    image: Vec<u8>,
    trust: Trust,
    limits: Limits,
    faults: Arc<Mutex<Faults>>,
    link: Arc<LinkState>,
    boots: mpsc::UnboundedSender<Boot>,
    mut stop: mpsc::UnboundedReceiver<()>,
) {
    // a firmware's statics: the node borrows the flash for as long as the device runs
    let device: &'static Device<H7, Swap> = Box::leak(Box::new(Device::new(STM32H725IG, trust, PRODUCT)));
    device.install(&image);
    if let Some(op) = faults.lock().unwrap().cut_at_op {
        let mut flash = device.flash.borrow_mut();
        let now = flash.ops();
        flash.cut_after(op.saturating_sub(now), op);
    }
    loop {
        if device.flash.borrow().is_dead() {
            link.cuts.fetch_add(1, Ordering::Relaxed);
            device.flash.borrow_mut().power_on();
        }
        tokio::time::sleep(REENUMERATE).await;
        let (running, state) = device
            .boot_running()
            .expect("no power cuts here")
            .expect("an image to run");
        _ = boots.send(Boot {
            version: running.version,
            state,
        });
        let word: &'static mut [u8] = Box::leak(vec![0u8; 32].into_boxed_slice());
        let buf: &'static mut [u8] = Box::leak(vec![0u8; chunky_ww::buf_len(&STM32H725IG)].into_boxed_slice());
        let node = device.node(limits, word, buf).expect("a node");
        let app = App::new(Firmware::TwoSlots, device, Box::new(node), &faults, &link);
        if run_app(app, &path, &faults, &link, &mut stop).await == Ended::Stopped {
            return;
        }
        let (stays_off, other_image) = {
            let mut faults = faults.lock().unwrap();
            (faults.stays_off, faults.other_image.take())
        };
        if stays_off {
            _ = stop.recv().await;
            return;
        }
        if let Some(image) = other_image {
            device.install(&image);
        }
    }
}

/// Which firmware answers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Firmware {
    /// The application of a device with two slots, which updates itself.
    TwoSlots,
    /// The application of a device with one slot: it only reboots into its updater.
    Application,
    /// The updater of a device with one slot.
    Updater,
}

/// How a run of a firmware ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Ended {
    /// The test is over.
    Stopped,
    /// A reset: by a crash or a power cut, or into the target the host asked for.
    Reset(Option<BootTarget>),
}

/// The app: `chunky_ww`'s node behind the generated server.
pub struct App {
    firmware: Firmware,
    flash: &'static dyn SimFlashPort,
    node: Box<dyn DfuNode>,
    page: [ChunkState; MAX_CHUNKS_PAGE],
    faults: Arc<Mutex<Faults>>,
    reboot: Option<BootTarget>,
    /// The reply of the call being handled is lost.
    lose_reply: bool,
    /// The device resets once the call being handled is done.
    resets: bool,
    begun: bool,
    /// Receive buffer of the `plan` sink.
    plan_credit: SinkCredit,
    link: Arc<LinkState>,
}

/// Receive buffer of the `plan` sink: room for two of the largest segments.
fn plan_credit() -> SinkCredit {
    let max = api_impl::stream_data_ser().bulk().plan_max_item_bytes();
    SinkCredit::sized_for(2 * max.unwrap(), max)
}

impl App {
    fn new(
        firmware: Firmware,
        flash: &'static dyn SimFlashPort,
        node: Box<dyn DfuNode>,
        faults: &Arc<Mutex<Faults>>,
        link: &Arc<LinkState>,
    ) -> Self {
        App {
            firmware,
            flash,
            node,
            page: [ChunkState::Blank; MAX_CHUNKS_PAGE],
            faults: faults.clone(),
            reboot: None,
            lose_reply: false,
            resets: false,
            begun: false,
            plan_credit: plan_credit(),
            link: link.clone(),
        }
    }

    /// The application of a device with one slot has no update traits but `BootControl`.
    fn may_update(&self) -> Result<(), Error> {
        match self.firmware {
            Firmware::Application => Err(Error::Unsupported),
            Firmware::TwoSlots | Firmware::Updater => Ok(()),
        }
    }

    fn step(&mut self, index: u32) {
        self.link.steps.fetch_add(1, Ordering::Relaxed);
        let mut faults = self.faults.lock().unwrap();
        if faults.lose_reply_of_step == Some(index) {
            faults.lose_reply_of_step = None;
            self.lose_reply = true;
        }
        drop(faults);
        self.count_call();
    }

    /// [`Faults::reset_at_calls`]: called for every step call and plan segment the app took.
    fn count_call(&mut self) {
        let taken = self.link.steps.load(Ordering::Relaxed) + self.link.segments.load(Ordering::Relaxed);
        if self.faults.lock().unwrap().reset_at_calls.contains(&taken) {
            self.reset();
        }
    }

    /// The device resets after this call and does not answer it.
    fn reset(&mut self) {
        self.lose_reply = true;
        self.resets = true;
    }

    /// What every `begin` meets.
    fn beginning(&mut self) {
        self.dirty_dfu();
        if self.faults.lock().unwrap().reset_at_begin {
            self.reset();
        }
    }

    /// [`Faults::dirty_dfu_chunk`] at the first begin.
    fn dirty_dfu(&mut self) {
        let dirty = self.faults.lock().unwrap().dirty_dfu_chunk;
        if let (Some(chunk), false) = (dirty, self.begun) {
            let g = STM32H725IG;
            let at = (g.dfu.offset + chunk as u32 * g.chunk) as usize;
            self.flash.load(at, &vec![0x5A; g.chunk as usize]);
        }
        self.begun = true;
    }

    fn node_node(&mut self, _cx: &mut Context<'_, impl BlockingEventOut>) -> RpcResult<NodeInfo<'_>> {
        let node = self.node.node();
        Ready(match self.firmware {
            Firmware::TwoSlots | Firmware::Updater => node,
            Firmware::Application => NodeInfo {
                role: Role::App,
                offers: Offers {
                    boot_control: true,
                    inventory: false,
                    stage: false,
                    stage_bulk: false,
                },
                ..node
            },
        })
    }

    fn boot_boot_state(&mut self, _cx: &mut Context<'_, impl BlockingEventOut>) -> RpcResult<BootState> {
        Ready(self.node.boot_state().expect("the simulated flash reads"))
    }

    fn boot_confirm(
        &mut self,
        _cx: &mut Context<'_, impl BlockingEventOut>,
    ) -> RpcResult<Result<(), wire_weaver::Error<'_, Error>>> {
        Ready(self.node.confirm().map_err(Into::into))
    }

    fn boot_revert(
        &mut self,
        _cx: &mut Context<'_, impl BlockingEventOut>,
    ) -> RpcResult<Result<(), wire_weaver::Error<'_, Error>>> {
        Ready(self.node.revert().map_err(Into::into))
    }

    fn boot_reboot(
        &mut self,
        _cx: &mut Context<'_, impl BlockingEventOut>,
        into: BootTarget,
    ) -> RpcResult<Result<(), wire_weaver::Error<'_, Error>>> {
        // B135: the updater is the ROM DFU, not simulated here
        if into == BootTarget::Updater && self.firmware == Firmware::TwoSlots {
            return Ready(Err(Error::Unsupported.into()));
        }
        self.reboot = Some(into);
        Ready(Ok(()))
    }

    fn inventory_layout(
        &mut self,
        _cx: &mut Context<'_, impl BlockingEventOut>,
        slot: Slot,
    ) -> RpcResult<Result<SlotLayout, wire_weaver::Error<'_, Error>>> {
        Ready(self.node.layout(slot).map_err(Into::into))
    }

    fn inventory_manifest_digest(
        &mut self,
        _cx: &mut Context<'_, impl BlockingEventOut>,
        slot: Slot,
    ) -> RpcResult<Result<[u8; 8], wire_weaver::Error<'_, Error>>> {
        Ready(self.node.manifest_digest(slot).map_err(Into::into))
    }

    fn inventory_chunks(
        &mut self,
        _cx: &mut Context<'_, impl BlockingEventOut>,
        slot: Slot,
        first: Index<Chunk, u16>,
        count: Count<Chunk, u16>,
    ) -> RpcResult<Result<MaxLen<RefVec<'_, ChunkState>, { MAX_CHUNKS_PAGE }>, wire_weaver::Error<'_, Error>>> {
        self.link.pages.fetch_add(1, Ordering::Relaxed);
        let read = self
            .may_update()
            .and_then(|()| self.node.chunks(slot, first.get(), count.get(), &mut self.page));
        Ready(match read {
            Ok(n) => Ok(MaxLen::new(RefVec::Slice { slice: &self.page[..n] }).unwrap()),
            Err(e) => Err(e.into()),
        })
    }

    fn stage_limits(&mut self, _cx: &mut Context<'_, impl BlockingEventOut>) -> RpcResult<StageLimits> {
        Ready(self.node.limits())
    }

    /// Sends the node's queued events on `Stage::event`.
    fn events(&mut self, cx: &mut Context<'_, impl BlockingEventOut>) {
        while let Some(event) = self.node.next_event() {
            _ = api_impl::stream_data_ser().stage().event_send_blocking(&event, cx);
        }
    }

    fn stage_begin(
        &mut self,
        _cx: &mut Context<'_, impl BlockingEventOut>,
        target: Target,
        header: MaxLen<RefVec<'_, u8>, { ww_dfu::MAX_HEADER_LEN.get() as usize }>,
    ) -> RpcResult<Result<Session, wire_weaver::Error<'_, Error>>> {
        self.beginning();
        let begun = self
            .may_update()
            .and_then(|()| self.node.begin(target, &bytes(&header)));
        Ready(begun.map_err(Into::into))
    }

    fn stage_erase(
        &mut self,
        _cx: &mut Context<'_, impl BlockingEventOut>,
        index: Index<Step, u32>,
        block: Index<Block, u16>,
    ) -> RpcResult<Result<(), wire_weaver::Error<'_, Error>>> {
        self.step(index.get());
        Ready(self.node.erase(index.get(), block.get()).map_err(Into::into))
    }

    fn stage_copy(
        &mut self,
        _cx: &mut Context<'_, impl BlockingEventOut>,
        index: Index<Step, u32>,
        dst: Index<Chunk, u16>,
        src: Index<Chunk, u16>,
        hash: [u8; 8],
    ) -> RpcResult<Result<(), wire_weaver::Error<'_, Error>>> {
        self.step(index.get());
        Ready(
            self.node
                .copy(index.get(), dst.get(), src.get(), hash)
                .map_err(Into::into),
        )
    }

    fn stage_write(
        &mut self,
        _cx: &mut Context<'_, impl BlockingEventOut>,
        index: Index<Step, u32>,
        dst: Index<Chunk, u16>,
        hash: [u8; 8],
        offset: Index<Byte, u32>,
        data: MaxLen<RefVec<'_, u8>, { ww_dfu::MAX_PIECE_LEN.get() as usize }>,
    ) -> RpcResult<Result<(), wire_weaver::Error<'_, Error>>> {
        self.step(index.get());
        Ready(
            self.node
                .write(index.get(), dst.get(), hash, offset.get(), &bytes(&data))
                .map_err(Into::into),
        )
    }

    fn stage_progress(
        &mut self,
        _cx: &mut Context<'_, impl BlockingEventOut>,
    ) -> RpcResult<Result<Progress, wire_weaver::Error<'_, Error>>> {
        Ready(self.node.progress().map_err(Into::into))
    }

    fn stage_finish(
        &mut self,
        _cx: &mut Context<'_, impl BlockingEventOut>,
    ) -> RpcResult<Result<BootState, wire_weaver::Error<'_, Error>>> {
        let finished = self.node.finish();
        let ops = self.flash.ops();
        self.link.finish_op.store(ops, Ordering::Relaxed);
        let at_finish = std::mem::take(&mut self.faults.lock().unwrap().at_finish);
        match at_finish {
            AtFinish::Answers => {}
            AtFinish::Resets => self.reset(),
            AtFinish::LinkCut => self.link.cut.store(true, Ordering::Relaxed),
        }
        self.events(_cx);
        Ready(finished.map_err(Into::into))
    }

    fn stage_abort(&mut self, _cx: &mut Context<'_, impl BlockingEventOut>) -> RpcResult<()> {
        self.node.abort();
        Ready(())
    }

    fn stage_event(&mut self, _cx: &mut Context<'_, impl BlockingEventOut>) -> RpcResult<()> {
        Ready(())
    }

    fn close_stage_event(&mut self, _cx: &mut Context<'_, impl BlockingEventOut>) {}

    fn sideband_stage_event(
        &mut self,
        _cx: &mut Context<'_, impl BlockingEventOut>,
        _sideband: StreamSideband,
    ) -> Option<StreamSideband> {
        None
    }

    fn bulk_begin_bulk(
        &mut self,
        _cx: &mut Context<'_, impl BlockingEventOut>,
        target: Target,
        header: MaxLen<RefVec<'_, u8>, { ww_dfu::MAX_HEADER_LEN.get() as usize }>,
        total_len: Bytes<u32>,
        ack_every: AckEvery,
    ) -> RpcResult<Result<Session, wire_weaver::Error<'_, Error>>> {
        self.beginning();
        let every = ack_every.value().map_or(0, |b| b.get());
        let begun = self
            .may_update()
            .and_then(|()| self.node.begin_bulk(target, &bytes(&header), total_len.get(), every));
        Ready(begun.map_err(Into::into))
    }

    fn credit_bulk_plan(&mut self) -> &mut SinkCredit {
        &mut self.plan_credit
    }

    fn sideband_bulk_plan(
        &mut self,
        _cx: &mut Context<'_, impl BlockingEventOut>,
        _sideband: StreamSideband,
    ) -> Option<StreamSideband> {
        None
    }

    fn write_bulk_plan(&mut self, cx: &mut Context<'_, impl BlockingEventOut>, value: PlanSegment<'_>) {
        if self.link.segments.fetch_add(1, Ordering::Relaxed) == 0 {
            let ops = self.flash.ops();
            self.link.first_segment_op.store(ops, Ordering::Relaxed);
        }
        self.count_call();
        let ack = self.node.segment(value.offset.get(), &bytes(&value.data));
        if self.flash.is_dead() {
            return;
        }
        // the segment is consumed: its bytes are free again
        self.plan_credit.free(self.plan_credit.last_item_len());
        if let Some(ack) = ack {
            _ = api_impl::stream_data_ser().bulk().plan_ack_send_blocking(&ack, cx);
        }
        self.events(cx);
    }

    fn bulk_plan_ack(&mut self, _cx: &mut Context<'_, impl BlockingEventOut>) -> RpcResult<()> {
        Ready(())
    }

    fn close_bulk_plan_ack(&mut self, _cx: &mut Context<'_, impl BlockingEventOut>) {}

    fn sideband_bulk_plan_ack(
        &mut self,
        _cx: &mut Context<'_, impl BlockingEventOut>,
        _sideband: StreamSideband,
    ) -> Option<StreamSideband> {
        None
    }
}

fn bytes(v: &RefVec<'_, u8>) -> Vec<u8> {
    v.iter().map(|b| b.unwrap()).collect()
}

mod api_impl {
    wire_weaver::ww_codegen!(
        chunky_ww_test_api :: ChunkyApp for super::App,
        server = true, no_alloc = true, use_async = false,
        method_model = "_=immediate",
        property_model = "_=get_set",
    );
}

struct Backend(App);

impl WireWeaverAsyncApiBackend for Backend {
    type Medium = ();
    // the device runs in one thread, as a firmware's thread mode does
    type Lock = wire_weaver::NoopRawMutex;

    async fn process_bytes<'a>(
        &mut self,
        origin: &wire_weaver::CallContext,
        out: &mut wire_weaver::EventQueue<'_, Self::Lock>,
        medium: (),
        data: &[u8],
        scratch: &'a mut [u8],
    ) -> Result<&'a [u8], ShrinkWrapError> {
        let reply = self.0.process_request_from(origin, data, scratch, out, medium);
        // a power cut: nothing more comes from the app
        if std::mem::take(&mut self.0.lose_reply) || self.0.flash.is_dead() {
            return Ok(&[]);
        }
        reply
    }

    fn version(&self) -> ww_device::ww_link::FullVersion<'_> {
        chunky_ww_test_api::CHUNKY_APP_FULL_GID
    }
}

/// Runs the app until it resets: a reboot request, a power cut or a trial that crashes.
async fn run_app(
    app: App,
    path: &str,
    faults: &Arc<Mutex<Faults>>,
    link: &Arc<LinkState>,
    stop: &mut mpsc::UnboundedReceiver<()>,
) -> Ended {
    let lossy = faults.lock().unwrap().lossy;
    match lossy {
        None => {
            let mut tx_buf = vec![0u8; USB_PACKET];
            let mut rx_buf = vec![0u8; MAX_MESSAGE + USB_PACKET];
            let (sink, source) = in_process::usb_device(path, USB_PACKET);
            let tx = ww_device::FramedTx::new(sink, &mut tx_buf);
            let rx = ww_device::FramedRx::new(source, &mut rx_buf);
            serve(app, tx, rx, faults, stop).await
        }
        Some(lossy) => {
            use ww_device::udp::{SocketSink, SocketSource};
            const DATAGRAM: usize = ww_device::ww_link::UDP_MAX_DATAGRAM_LEN;
            let mut tx_buf = vec![0u8; DATAGRAM];
            let mut rx_buf = vec![0u8; MAX_MESSAGE + DATAGRAM];
            let socket = LossySocket::new(in_process::udp_device(path), lossy, link.clone());
            let tx = ww_device::FramedTx::new(SocketSink::new(&socket), &mut tx_buf);
            let rx = ww_device::FramedRx::new(SocketSource::new(&socket), &mut rx_buf);
            serve(app, tx, rx, faults, stop).await
        }
    }
}

async fn serve<K: SessionKey>(
    app: App,
    tx: impl ww_device::MessageTx<Key = K>,
    rx: impl ww_device::MessageRx<Key = K>,
    faults: &Arc<Mutex<Faults>>,
    stop: &mut mpsc::UnboundedReceiver<()>,
) -> Ended {
    let mut scratch = vec![0u8; MAX_MESSAGE];
    let mut event_scratch = vec![0u8; MAX_MESSAGE];
    let config = LinkConfig::new(
        chunky_ww_test_api::CHUNKY_APP_FULL_GID,
        chunky_ww_test_api::CHUNKY_APP_WIRE_VERSION,
        api_impl::api_hash(),
        api_impl::image_facts(),
        ww_client_server::COMPACT_VERSION,
    );
    let mut server = ww_device::Server::new(config, tx, rx, TokioClock::new(), &mut scratch, &mut event_scratch);
    let trial = app.node.node().boot_state == BootState::Trial;
    let self_test = faults.lock().unwrap().self_test;
    let mut backend = Backend(app);
    let started = tokio::time::Instant::now();
    let (after, crashes) = match self_test {
        SelfTest::Passes(after) => (after, false),
        SelfTest::Crashes(after) => (after, true),
    };
    let mut tested = !trial;
    loop {
        let self_test = tokio::time::sleep_until(started + after);
        tokio::select! {
            ready = server.wait() => {
                _ = server.handle(ready, &mut backend).await;
            }
            _ = self_test, if !tested => {
                tested = true;
                if crashes {
                    return Ended::Reset(None);
                }
                backend.0.node.confirm().expect("the trial confirms");
            }
            _ = stop.recv() => return Ended::Stopped,
        }
        if backend.0.flash.is_dead() || backend.0.resets {
            // the power is gone, or the device resets: no Disconnect, the host finds out by itself
            return Ended::Reset(None);
        }
        if let Some(into) = backend.0.reboot.take() {
            // the reply is out with the Disconnect, then the device resets
            server.disconnect(DisconnectReason::RequestByUser).await;
            return Ended::Reset(Some(into));
        }
    }
}

/// [`Lossy`] on a simulated UDP port. Single threaded, as the device is: the cells are never held across an await.
struct LossySocket {
    inner: in_process::UdpPort,
    lossy: Lossy,
    link: Arc<LinkState>,
    rng: RefCell<u64>,
    /// A datagram to the device held back behind the next one.
    held: RefCell<Option<(Vec<u8>, in_process::UdpAddr)>>,
    /// The held one, due after the one that overtook it.
    due: RefCell<Option<(Vec<u8>, in_process::UdpAddr)>>,
    /// A datagram to the host held back behind the next one.
    to_host: RefCell<Option<Vec<u8>>>,
}

impl LossySocket {
    fn new(inner: in_process::UdpPort, lossy: Lossy, link: Arc<LinkState>) -> Self {
        Self {
            inner,
            lossy,
            link,
            rng: RefCell::new(lossy.seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1),
            held: RefCell::new(None),
            due: RefCell::new(None),
            to_host: RefCell::new(None),
        }
    }

    /// True with `per_mille` chance (xorshift64*).
    fn chance(&self, per_mille: u32) -> bool {
        let mut x = self.rng.borrow_mut();
        *x ^= *x >> 12;
        *x ^= *x << 25;
        *x ^= *x >> 27;
        (x.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 33) % 1000 < per_mille as u64
    }

    /// The datagram goes nowhere: the link is cut, or loses it.
    fn lost(&self) -> bool {
        let lost = self.link.cut.load(Ordering::Relaxed) || self.chance(self.lossy.lose);
        if lost {
            self.link.lost.fetch_add(1, Ordering::Relaxed);
        }
        lost
    }
}

impl ww_device::udp::DatagramSocket for LossySocket {
    type Addr = in_process::UdpAddr;
    type RecvError = in_process::Disconnected;
    type SendError = in_process::Disconnected;

    async fn recv_from(&self, buf: &mut [u8]) -> Result<(usize, Self::Addr), Self::RecvError> {
        let mut tmp = vec![0u8; buf.len()];
        let (datagram, from) = loop {
            // one that was overtaken, right after the one that overtook it
            if let Some(due) = self.due.borrow_mut().take() {
                break due;
            }
            let (len, from) = self.inner.recv_from(&mut tmp).await?;
            if self.lost() {
                continue;
            }
            let datagram = tmp[..len].to_vec();
            let held = self.held.borrow_mut().take();
            match held {
                None if self.chance(self.lossy.swap) => {
                    self.link.lost.fetch_add(1, Ordering::Relaxed);
                    *self.held.borrow_mut() = Some((datagram, from));
                }
                None => break (datagram, from),
                Some(held) => {
                    *self.due.borrow_mut() = Some(held);
                    break (datagram, from);
                }
            }
        };
        let len = datagram.len().min(buf.len());
        buf[..len].copy_from_slice(&datagram[..len]);
        Ok((len, from))
    }

    async fn send_to(&self, datagram: &[u8], addr: Self::Addr) -> Result<(), Self::SendError> {
        tokio::time::sleep(self.lossy.delay).await;
        if self.lost() {
            return Ok(());
        }
        if self.to_host.borrow().is_none() && self.chance(self.lossy.swap) {
            self.link.lost.fetch_add(1, Ordering::Relaxed);
            *self.to_host.borrow_mut() = Some(datagram.to_vec());
            return Ok(());
        }
        self.inner.send_to(datagram, addr).await?;
        let held = self.to_host.borrow_mut().take();
        if let Some(held) = held {
            self.inner.send_to(&held, addr).await?;
        }
        Ok(())
    }
}
