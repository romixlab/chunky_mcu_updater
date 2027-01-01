//! A simulated B129A (STM32G0B1CE, one slot updated in place): an application that only reboots into its updater, and
//! the updater, `chunky_ww` in its in-place profile. It runs in the test's own runtime, so tokio's paused time holds
//! for the host and the device alike.
//!
//! The two firmwares answer at different paths, as a board on a CAN bus may have another node id in its bootloader.
//! [`FindAgain`] looks the path up in the board, which stands in for the search by unique id.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chunky::chips::STM32G0B1CE_IN_PLACE;
use chunky::descriptor::Trust;
use chunky_sim::{Device, G0, InPlace};
use chunky_ww::Limits;
use chunky_ww_host::Reconnect;
use tokio::sync::mpsc;
use wire_weaver_client::DynClient;
use ww_dfu::BootTarget;

use super::{App, Ended, Faults, Firmware, LinkState, Lossy, connect, connect_once, run_app};

/// Product id of the simulated board.
pub const PRODUCT: u32 = 0x0B12_9001;

/// From a reset until the board answers.
const START: Duration = Duration::from_millis(30);

/// A running simulated board, stopped when dropped. Needs a `LocalSet`.
pub struct OneSlotBoard {
    device: &'static Device<G0, InPlace>,
    /// Where the firmware that runs now answers.
    path: Rc<RefCell<String>>,
    /// Resets into the updater that a power cut still turns into a plain start.
    lost_requests: Rc<Cell<u32>>,
    link: Arc<LinkState>,
    _stop: mpsc::UnboundedSender<()>,
}

impl OneSlotBoard {
    /// A board named `name` (unique per test) with `image` in its slot, or an empty one, behind USB or a `lossy`
    /// link.
    pub fn start(name: &str, image: Option<&[u8]>, trust: Trust, lossy: Option<Lossy>) -> Self {
        // a firmware's statics: the node borrows the flash for as long as the device runs
        let device: &'static Device<G0, InPlace> =
            Box::leak(Box::new(Device::new(STM32G0B1CE_IN_PLACE, trust, PRODUCT)));
        if let Some(image) = image {
            device.install(image);
        }
        let path = Rc::new(RefCell::new(String::new()));
        let lost_requests = Rc::new(Cell::new(0));
        let link = Arc::new(LinkState::default());
        let (stop_tx, stop) = mpsc::unbounded_channel();
        let faults = Faults {
            lossy,
            ..Faults::default()
        };
        tokio::task::spawn_local(run(
            device,
            format!("chunky/{name}"),
            path.clone(),
            lost_requests.clone(),
            faults,
            link.clone(),
            stop,
        ));
        Self {
            device,
            path,
            lost_requests,
            link,
            _stop: stop_tx,
        }
    }

    /// The link and what the board was asked.
    pub fn link(&self) -> &Arc<LinkState> {
        &self.link
    }

    /// Cuts the power at the flash operation `ops` from now; the board starts again at once.
    pub fn cut_power_after(&self, ops: u64) {
        self.device.flash.borrow_mut().cut_after(ops, ops);
    }

    /// Cuts the power after each of the next `count` resets into the updater, before the updater reads the request:
    /// the board starts as after any power cut.
    pub fn lose_requests(&self, count: u32) {
        self.lost_requests.set(count);
    }

    /// Makes the first unit of the progress record unreadable.
    fn damage_record(&self) {
        let at = STM32G0B1CE_IN_PLACE.state.offset as usize;
        self.device.flash.borrow_mut().inject_ecc(at);
    }

    /// What is in the slot.
    pub fn slot(&self) -> Vec<u8> {
        self.device.dump(STM32G0B1CE_IN_PLACE.active)
    }

    /// Connects to what runs now.
    pub async fn connect(&self) -> DynClient {
        while self.path.borrow().is_empty() {
            tokio::time::sleep(START).await;
        }
        let path = self.path.borrow().clone();
        connect(&path, Duration::from_secs(5)).await.expect("connects")
    }
}

/// Starts the board again after every reset. `chunky::in_place` decides which firmware runs, unless the application
/// asked for the updater.
async fn run(
    device: &'static Device<G0, InPlace>,
    name: String,
    path: Rc<RefCell<String>>,
    lost_requests: Rc<Cell<u32>>,
    faults: Faults,
    link: Arc<LinkState>,
    mut stop: mpsc::UnboundedReceiver<()>,
) {
    let faults = Arc::new(Mutex::new(faults));
    let limits = Limits {
        max_piece: 1024,
        in_flight: 4,
        writes_in_background: false,
    };
    let mut asked = None;
    loop {
        if device.flash.borrow().is_dead() {
            link.cuts.fetch_add(1, Ordering::Relaxed);
            device.flash.borrow_mut().power_on();
        }
        tokio::time::sleep(START).await;
        let valid = device.boot_running().expect("the simulated flash reads").is_some();
        let (firmware, at) = if valid && asked != Some(BootTarget::Updater) {
            (Firmware::Application, format!("{name}/application"))
        } else {
            (Firmware::Updater, format!("{name}/updater"))
        };
        let word: &'static mut [u8] = Box::leak(vec![0u8; 8].into_boxed_slice());
        let buf: &'static mut [u8] = Box::leak(vec![0u8; chunky_ww::buf_len(&STM32G0B1CE_IN_PLACE)].into_boxed_slice());
        let node = device.node(limits, word, buf).expect("a node");
        let app = App::new(firmware, device, Box::new(node), &faults, &link);
        *path.borrow_mut() = at.clone();
        match run_app(app, &at, &faults, &link, &mut stop).await {
            Ended::Stopped => return,
            Ended::Reset(Some(BootTarget::Updater)) if lost_requests.get() > 0 => {
                lost_requests.set(lost_requests.get() - 1);
                asked = None;
            }
            Ended::Reset(into) => asked = into,
        }
    }
}

/// What happens to the host or the board while the power is off.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AfterCut {
    /// Nothing: the host finds the board again.
    GoesOn,
    /// The host process is stopped: it finds nothing any more.
    HostStops,
    /// The progress record does not read any more.
    RecordDamaged,
}

/// Finds the board again wherever it answers.
pub struct FindAgain<'a> {
    /// The board.
    pub board: &'a OneSlotBoard,
    /// Told once, at the first search after a power cut.
    pub after_cut: AfterCut,
    /// What the board was expected to run, search by search.
    pub expected: Vec<BootTarget>,
}

impl Reconnect for FindAgain<'_> {
    async fn reconnect(&mut self, into: BootTarget, timeout: Duration) -> Result<DynClient, String> {
        self.expected.push(into);
        if self.board.link.cuts.load(Ordering::Relaxed) > 0 {
            match self.after_cut {
                AfterCut::GoesOn => {}
                AfterCut::HostStops => return Err("the host process was stopped".into()),
                AfterCut::RecordDamaged => self.board.damage_record(),
            }
            self.after_cut = AfterCut::GoesOn;
        }
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let path = self.board.path.borrow().clone();
            match connect_once(&path).await {
                Ok(device) => return Ok(device),
                Err(e) if tokio::time::Instant::now() >= deadline => return Err(e),
                Err(_) => tokio::time::sleep(Duration::from_millis(10)).await,
            }
        }
    }
}
