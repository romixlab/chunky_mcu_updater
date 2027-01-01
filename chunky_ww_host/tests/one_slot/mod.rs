//! Updates in one slot, from the host library down to the flash of the simulated B129A (BOOT-6): a whole update, a link
//! lost in the middle, power cut in the middle with the same host process and with a new one, a board that waits in its
//! bootloader, a damaged progress record. Tokio's time is paused: every wait is simulated.

use std::future::Future;
use std::sync::atomic::Ordering;
use std::time::Duration;

use chunky::chips::STM32G0B1CE_IN_PLACE;
use chunky_server::{ImageMeta, Signer, build_image, vectors};
use chunky_ww_host::{Delivery, Event, Node, Options, PlanStore, Report, SealFor, Timeouts, UpdateError, flash};
use tokio::task::LocalSet;
use ww_dfu::{BootTarget, Role};

use crate::KB;
use crate::sim::Lossy;
use crate::sim::one_slot::{AfterCut, FindAgain, OneSlotBoard, PRODUCT};

/// Flash operations in the middle of the update to [`new_payload`], which takes several hundred.
const MIDDLE: u64 = 100;

fn signer() -> Signer {
    Signer::from_seed(&[0x29; 32])
}

fn old_payload() -> Vec<u8> {
    vectors::junk(1, 100 * KB)
}

/// Shares nothing with [`old_payload`]: every block of it is written.
fn new_payload() -> Vec<u8> {
    vectors::junk(2, 104 * KB)
}

fn image(payload: &[u8], version: u32) -> Vec<u8> {
    let meta = ImageMeta {
        product_id: PRODUCT,
        version,
        security_counter: 0,
    };
    build_image(payload, &STM32G0B1CE_IN_PLACE, &meta, &signer()).unwrap()
}

fn options(delivery: Delivery) -> Options {
    Options {
        timeouts: Some(Timeouts {
            call: Duration::from_millis(300),
            erase: Duration::from_millis(100),
            finish: Duration::from_secs(5),
            reboot: Duration::from_secs(20),
            confirm: Duration::from_secs(5),
        }),
        delivery,
        ..Options::default()
    }
}

fn board(name: &str, image: Option<&[u8]>) -> OneSlotBoard {
    OneSlotBoard::start(name, image, signer().trust(), None)
}

/// Runs a test with the board's tasks beside it.
async fn with_board<T>(test: impl Future<Output = T>) -> T {
    LocalSet::new().run_until(test).await
}

/// What the host told on the way.
#[derive(Default)]
struct Seen {
    entered_updater: u32,
    planned: u32,
    resumed: Vec<u32>,
    links_lost: u32,
    /// Manifest pages the board had answered when the first plan was made.
    pages_of_a_manifest: u32,
}

impl Seen {
    fn on(&mut self, event: &Event<'_>, board: &OneSlotBoard) {
        match event {
            Event::EnteringUpdater => self.entered_updater += 1,
            Event::Planned { .. } => {
                self.planned += 1;
                if self.planned == 1 {
                    self.pages_of_a_manifest = pages(board);
                }
            }
            Event::Resumed { from } => self.resumed.push(*from),
            Event::LinkLost => self.links_lost += 1,
            _ => {}
        }
    }
}

fn pages(board: &OneSlotBoard) -> u32 {
    board.link().pages.load(Ordering::Relaxed)
}

/// One host process: connects to the board as it is and flashes `image`. `after_cut` comes with a power cut.
async fn host(
    board: &OneSlotBoard,
    after_cut: AfterCut,
    image: &[u8],
    options: &Options,
) -> (Result<Report, UpdateError>, Seen) {
    let mut seen = Seen::default();
    let mut find = FindAgain {
        board,
        after_cut,
        expected: Vec::new(),
    };
    let device = board.connect().await;
    let report = flash(device, &mut find, image, options, &mut |event| seen.on(&event, board)).await;
    (report, seen)
}

/// The board runs `image` as its application.
async fn assert_runs(board: &OneSlotBoard, image: &[u8], version: u32) {
    let node = Node::open(&board.connect().await, None, None).await.unwrap();
    assert_eq!(node.info.role, Role::App);
    assert_eq!(node.info.app.map(|app| app.version.0), Some(version));
    assert!(board.slot() == image, "the slot holds the image");
}

#[tokio::test(start_paused = true)]
async fn a_whole_update_starts_the_new_application() {
    with_board(async {
        for (name, delivery) in [("whole-steps", Delivery::Steps), ("whole-bulk", Delivery::Bulk)] {
            let (old, new) = (image(&old_payload(), 1), image(&new_payload(), 2));
            let board = board(name, Some(&old));
            let (report, seen) = host(&board, AfterCut::GoesOn, &new, &options(delivery)).await;
            let report = report.unwrap();
            assert_eq!(report.plans, 1);
            assert_eq!(report.stats.copied, 0, "one slot has nothing to copy from");
            assert_eq!(report.node.role, Role::App);
            assert_eq!((seen.entered_updater, seen.links_lost), (1, 0));
            assert_runs(&board, &new, 2).await;
        }
    })
    .await;
}

/// A bootloader takes a host that connects early for a call to stay, so the search has to know what comes.
#[tokio::test(start_paused = true)]
async fn the_search_knows_what_the_board_was_asked_to_run() {
    with_board(async {
        let board = board("one-slot-expected", Some(&image(&old_payload(), 1)));
        let mut find = FindAgain {
            board: &board,
            after_cut: AfterCut::GoesOn,
            expected: Vec::new(),
        };
        let device = board.connect().await;
        let new = image(&new_payload(), 2);
        flash(device, &mut find, &new, &options(Delivery::Steps), &mut |_| {})
            .await
            .unwrap();
        assert_eq!(find.expected, [BootTarget::Updater, BootTarget::App]);
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn a_small_change_sends_little() {
    with_board(async {
        let mut payload = old_payload();
        let old = image(&payload, 1);
        payload[50 * KB..50 * KB + 16].fill(0xA5);
        let new = image(&payload, 2);
        let board = board("small-change", Some(&old));
        let (report, _) = host(&board, AfterCut::GoesOn, &new, &options(Delivery::Steps)).await;
        // the changed chunk and the one of the descriptor
        assert_eq!(report.unwrap().stats.written, 2);
        assert_runs(&board, &new, 2).await;
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn a_link_lost_in_the_middle_goes_on() {
    with_board(async {
        for (name, delivery) in [("link-steps", Delivery::Steps), ("link-bulk", Delivery::Bulk)] {
            let (old, new) = (image(&old_payload(), 1), image(&new_payload(), 2));
            let link = Lossy {
                seed: 7,
                lose: 0,
                swap: 0,
                delay: Duration::from_millis(1),
            };
            let board = OneSlotBoard::start(name, Some(&old), signer().trust(), Some(link));
            let device = board.connect().await;
            let options = Options {
                // the push gives up while the link is still down
                max_lost: Some(2),
                ..options(delivery)
            };
            let mut seen = Seen::default();
            let mut was_cut = false;
            let mut find = FindAgain {
                board: &board,
                after_cut: AfterCut::GoesOn,
                expected: Vec::new(),
            };
            let report = flash(device, &mut find, &new, &options, &mut |event| {
                seen.on(&event, &board);
                if let Event::Sent { done, total } = event
                    && done > total / 2
                    && !was_cut
                {
                    was_cut = true;
                    let link = board.link().clone();
                    link.cut.store(true, Ordering::Relaxed);
                    tokio::task::spawn_local(async move {
                        tokio::time::sleep(Duration::from_secs(6)).await;
                        link.cut.store(false, Ordering::Relaxed);
                    });
                }
            })
            .await;
            assert_eq!(report.unwrap().plans, 1, "{name}: the plan at hand goes on");
            assert!(was_cut, "{name}");
            assert!(seen.links_lost >= 1, "{name}: the host noticed");
            assert!(seen.resumed.iter().any(|step| *step > 0), "{name}: {:?}", seen.resumed);
            assert_eq!(
                pages(&board),
                seen.pages_of_a_manifest,
                "{name}: no hash is asked twice"
            );
            assert_runs(&board, &new, 2).await;
        }
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn a_power_cut_in_the_middle_goes_on() {
    with_board(async {
        for (name, delivery) in [("power-steps", Delivery::Steps), ("power-bulk", Delivery::Bulk)] {
            let (old, new) = (image(&old_payload(), 1), image(&new_payload(), 2));
            let board = board(name, Some(&old));
            board.cut_power_after(MIDDLE);
            let (report, seen) = host(&board, AfterCut::GoesOn, &new, &options(delivery)).await;
            assert_eq!(report.unwrap().plans, 1, "{name}: the plan at hand goes on");
            assert_eq!(board.link().cuts.load(Ordering::Relaxed), 1, "{name}");
            assert_eq!(seen.links_lost, 1, "{name}");
            assert!(seen.resumed.iter().any(|step| *step > 0), "{name}: {:?}", seen.resumed);
            assert_eq!(
                pages(&board),
                seen.pages_of_a_manifest,
                "{name}: no hash is asked twice"
            );
            assert_runs(&board, &new, 2).await;
        }
    })
    .await;
}

/// Power lost between the application's reset and the updater: the old application answers again, and is asked again.
#[tokio::test(start_paused = true)]
async fn a_power_cut_before_the_updater_runs_asks_again() {
    with_board(async {
        let (old, new) = (image(&old_payload(), 1), image(&new_payload(), 2));
        let board = board("power-request", Some(&old));
        board.lose_requests(2);
        let (report, seen) = host(&board, AfterCut::GoesOn, &new, &options(Delivery::Steps)).await;
        assert_eq!(report.unwrap().plans, 1);
        assert_eq!(seen.entered_updater, 1, "told once, however often it asks");
        assert_eq!(seen.links_lost, 0);
        assert_runs(&board, &new, 2).await;
    })
    .await;
}

/// Wherever the power goes, also before the first erase and inside the progress record, the update ends well.
#[tokio::test(start_paused = true)]
async fn a_power_cut_at_the_first_operations_goes_on() {
    with_board(async {
        let (old, new) = (image(&old_payload(), 1), image(&new_payload(), 2));
        for after in 0..12 {
            let board = board(&format!("power-{after}"), Some(&old));
            board.cut_power_after(after);
            let (report, _) = host(&board, AfterCut::GoesOn, &new, &options(Delivery::Steps)).await;
            report.unwrap_or_else(|e| panic!("cut at operation {after}: {e}"));
            assert_eq!(board.link().cuts.load(Ordering::Relaxed), 1, "cut at operation {after}");
            assert_runs(&board, &new, 2).await;
        }
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn a_new_host_process_goes_on_with_the_kept_plan() {
    with_board(async {
        for (name, delivery) in [("process-steps", Delivery::Steps), ("process-bulk", Delivery::Bulk)] {
            let dir = tempfile::tempdir().unwrap();
            let plans = PlanStore::new(dir.path());
            let options = Options {
                plans: Some(plans.clone()),
                ..options(delivery)
            };
            let (old, new) = (image(&old_payload(), 1), image(&new_payload(), 2));
            let board = board(name, Some(&old));
            board.cut_power_after(MIDDLE);
            // the first process enters the updater, and is gone when the power comes back
            let (stopped, seen) = host(&board, AfterCut::HostStops, &new, &options).await;
            let error = stopped.expect_err("the process was stopped");
            assert!(matches!(error, UpdateError::Waiting(_)), "{error:?}");
            let text = error.to_string();
            assert!(text.contains("waits in its bootloader"), "{text}");
            assert!(text.contains("Run the same command again"), "{text}");
            assert_eq!(pages(&board), seen.pages_of_a_manifest);

            // a second one knows the payload only: the board has no application that tells its version
            let kept = plans.unfinished(&new_payload(), &STM32G0B1CE_IN_PLACE, SealFor::default(), &signer());
            assert!(kept.as_ref() == Some(&new), "{name}: the same image is sealed again");
            let (report, second) = host(&board, AfterCut::GoesOn, &new, &options).await;
            assert_eq!(report.unwrap().plans, 0, "{name}: the kept plan is used");
            assert_eq!(
                second.entered_updater, 0,
                "{name}: the board is in its bootloader already"
            );
            assert!(
                second.resumed.iter().any(|step| *step > 0),
                "{name}: {:?}",
                second.resumed
            );
            assert_eq!(
                pages(&board),
                seen.pages_of_a_manifest,
                "{name}: no hash is asked twice"
            );
            assert_runs(&board, &new, 2).await;
            assert_eq!(
                plans.load(&new, &STM32G0B1CE_IN_PLACE),
                None,
                "{name}: the plan is dropped"
            );
        }
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn a_board_in_its_bootloader_gets_an_application() {
    with_board(async {
        let new = image(&new_payload(), 2);
        let board = board("empty", None);
        let (report, seen) = host(&board, AfterCut::GoesOn, &new, &options(Delivery::Steps)).await;
        assert_eq!(report.unwrap().plans, 1);
        assert_eq!(seen.entered_updater, 0);
        assert_runs(&board, &new, 2).await;
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn a_damaged_record_falls_back_to_the_manifest() {
    with_board(async {
        for (name, delivery) in [("record-steps", Delivery::Steps), ("record-bulk", Delivery::Bulk)] {
            let (old, new) = (image(&old_payload(), 1), image(&new_payload(), 2));
            let board = board(name, Some(&old));
            board.cut_power_after(MIDDLE);
            let (report, seen) = host(&board, AfterCut::RecordDamaged, &new, &options(delivery)).await;
            assert_eq!(report.unwrap().plans, 2, "{name}: a new plan");
            assert!(seen.resumed.is_empty(), "{name}: nothing to go on from");
            assert_eq!(
                pages(&board),
                2 * seen.pages_of_a_manifest,
                "{name}: the manifest is read again"
            );
            assert_runs(&board, &new, 2).await;
        }
    })
    .await;
}

/// A plan kept on disk is not trusted over the board: after another update it is dropped.
#[tokio::test(start_paused = true)]
async fn a_kept_plan_the_board_does_not_know_is_dropped() {
    with_board(async {
        let dir = tempfile::tempdir().unwrap();
        let with_plans = Options {
            plans: Some(PlanStore::new(dir.path())),
            ..options(Delivery::Steps)
        };
        let (old, new) = (image(&old_payload(), 1), image(&new_payload(), 2));
        let other = image(&vectors::junk(3, 90 * KB), 3);
        let board = board("other-update", Some(&old));
        board.cut_power_after(MIDDLE);
        let (stopped, _) = host(&board, AfterCut::HostStops, &new, &with_plans).await;
        stopped.expect_err("the process was stopped");
        // somebody else brings another image to its end
        let (report, _) = host(&board, AfterCut::GoesOn, &other, &options(Delivery::Steps)).await;
        report.unwrap();
        assert_runs(&board, &other, 3).await;

        let (report, seen) = host(&board, AfterCut::GoesOn, &new, &with_plans).await;
        assert_eq!(report.unwrap().plans, 1, "a new plan");
        assert_eq!((seen.entered_updater, seen.planned), (1, 1));
        assert_runs(&board, &new, 2).await;
    })
    .await;
}
