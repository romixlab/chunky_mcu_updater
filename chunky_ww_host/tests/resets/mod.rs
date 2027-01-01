//! A device with two slots that resets, or whose link is lost, while it receives the image (NET-2, NET-3): in the
//! download, after the image is staged and before the host hears of it, and for good. The host goes on by itself, or says
//! what the device runs. Every case runs with one call per step and with the plan in one stream.

use std::sync::atomic::Ordering;
use std::time::Duration;

use chunky_ww_host::{Delivery, Event, Options, Report, Timeouts, UpdateError, flash};
use ww_dfu::{BootState, Outcome};

use crate::sim::{AtFinish, Boot, Faults, Follow, LinkState, Lossy, SelfTest, SimB135};
use crate::{bulk, image, limits, options, releases, signer};

/// What the host told on the way.
#[derive(Default)]
struct Seen {
    links_lost: u32,
    /// Lines that say how the update goes on after a lost link: a resumed session, a new plan, or the device's state.
    went_on: u32,
    waiting: bool,
    /// Chunks the plans kept as they are, plan by plan.
    skipped: Vec<u32>,
    replans: u32,
}

impl Seen {
    fn on(&mut self, event: &Event<'_>) {
        let goes_on = match event {
            Event::LinkLost => {
                self.links_lost += 1;
                self.waiting = true;
                false
            }
            Event::Planned { stats, .. } => {
                self.skipped.push(stats.skipped);
                true
            }
            Event::Replanning(_) => {
                self.replans += 1;
                false
            }
            Event::Resumed { .. } | Event::Back(_) | Event::Staged => true,
            _ => false,
        };
        if goes_on && std::mem::take(&mut self.waiting) {
            self.went_on += 1;
        }
    }
}

/// How an update went.
struct Ran {
    result: Result<Report, UpdateError>,
    seen: Seen,
    /// What booted after the first start, in order.
    boots: Vec<Boot>,
    link: std::sync::Arc<LinkState>,
}

impl Ran {
    /// The new image runs and confirmed itself.
    fn assert_updated(&self, name: &str) {
        let report = self.result.as_ref().unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(report.node.boot_state, BootState::Confirmed, "{name}");
        assert_eq!(report.node.app.map(|app| app.version.0), Some(2), "{name}");
    }

    fn states(&self) -> Vec<(u32, chunky::BootState)> {
        self.boots.iter().map(|boot| (boot.version, boot.state)).collect()
    }
}

/// Updates a device from version 1 to version 2.
async fn update(name: &str, faults: Faults, options: &Options) -> Ran {
    let signer = signer();
    let (old, new) = releases();
    let mut device = SimB135::start(name, image(&old, 1, &signer), signer.trust(), limits(4), faults);
    device.booted().await;
    let link = device.link();
    let client = device.connect().await;
    let mut seen = Seen::default();
    let mut follow = Follow {
        device: &mut device,
        boots: vec![],
    };
    let new = image(&new, 2, &signer);
    let result = flash(client, &mut follow, &new, options, &mut |event| seen.on(&event)).await;
    Ran {
        result,
        seen,
        boots: follow.boots,
        link,
    }
}

/// Both ways the plan travels.
fn deliveries() -> [(&'static str, Options); 2] {
    [("steps", options()), ("bulk", bulk())]
}

fn lossless_link() -> Option<Lossy> {
    Some(Lossy {
        seed: 7,
        lose: 0,
        swap: 0,
        delay: Duration::from_millis(1),
    })
}

/// At the first call, in the middle, and twice in one update.
#[tokio::test]
async fn a_reset_in_the_download_goes_on() {
    for (delivery, options) in deliveries() {
        let points: [&[u32]; 4] = match options.delivery {
            Delivery::Bulk => [&[1], &[4], &[9], &[3, 7]],
            _ => [&[1], &[15], &[45], &[10, 30]],
        };
        for calls in points {
            let name = format!("reset-{delivery}-{calls:?}");
            let faults = Faults {
                reset_at_calls: calls.to_vec(),
                ..Faults::default()
            };
            let ran = update(&name, faults, &options).await;
            ran.assert_updated(&name);
            let resets = calls.len();
            assert_eq!(ran.seen.links_lost as usize, resets, "{name}");
            assert_eq!(ran.seen.went_on as usize, resets, "{name}: one line each");
            // the resets, on the old image, then the trial
            let mut states = vec![(1, chunky::BootState::Confirmed); resets];
            states.push((2, chunky::BootState::Trial));
            assert_eq!(ran.states(), states, "{name}");
            // the session went with the RAM: a new plan, which is no disagreement about the flash
            assert_eq!(ran.result.unwrap().plans as usize, 1 + resets, "{name}");
            assert_eq!(ran.seen.replans, 0, "{name}");
            if calls[0] > 1 {
                assert!(
                    ran.seen.skipped.last() > ran.seen.skipped.first(),
                    "{name}: what the device has is not sent again: {:?}",
                    ran.seen.skipped
                );
            }
        }
    }
}

/// More resets than `max_replans` allows plans: a plan after a reset does not count against it.
#[tokio::test]
async fn resets_with_progress_do_not_use_up_the_replans() {
    let options = Options {
        max_replans: Some(0),
        ..options()
    };
    let faults = Faults {
        reset_at_calls: vec![10, 20, 30],
        ..Faults::default()
    };
    let ran = update("reset-often", faults, &options).await;
    ran.assert_updated("reset-often");
    assert_eq!(ran.seen.links_lost, 3);
}

/// The device staged the image, reset before it told so, and runs it on trial when the host finds it.
#[tokio::test]
async fn a_reset_after_staging_finds_the_new_image() {
    for (delivery, options) in deliveries() {
        let name = format!("finish-reset-{delivery}");
        let faults = Faults {
            at_finish: AtFinish::Resets,
            ..Faults::default()
        };
        let ran = update(&name, faults, &options).await;
        ran.assert_updated(&name);
        assert_eq!(
            ran.states(),
            [(2, chunky::BootState::Trial)],
            "{name}: no second reboot"
        );
        assert_eq!((ran.seen.links_lost, ran.seen.went_on), (1, 1), "{name}");
        assert_eq!(ran.result.unwrap().plans, 1, "{name}: nothing is sent again");
    }
}

/// As above, and the new image fails its trial: it is not sent a second time.
#[tokio::test]
async fn a_reset_after_staging_into_a_trial_that_fails() {
    let faults = Faults {
        at_finish: AtFinish::Resets,
        self_test: SelfTest::Crashes(Duration::from_millis(150)),
        ..Faults::default()
    };
    let ran = update("finish-reset-crash", faults, &options()).await;
    let report = ran.result.unwrap();
    assert_eq!(report.node.boot_state, BootState::Reverted);
    assert_eq!(report.node.app.map(|app| app.version.0), Some(1));
    assert_eq!(report.last_result().outcome, Outcome::Reverted);
    assert_eq!(report.plans, 1);
}

/// The link is lost after the image is staged, and the device did not reset: it is staged when the host is back.
#[tokio::test]
async fn a_link_lost_after_staging_finds_it_staged() {
    for (delivery, options) in deliveries() {
        let name = format!("finish-cut-{delivery}");
        let options = Options {
            timeouts: Some(Timeouts {
                finish: Duration::from_millis(500),
                ..options.timeouts.unwrap()
            }),
            max_lost: Some(1),
            ..options
        };
        let faults = Faults {
            at_finish: AtFinish::LinkCut,
            lossy: lossless_link(),
            ..Faults::default()
        };
        let ran = update(&name, faults, &options).await;
        ran.assert_updated(&name);
        assert_eq!((ran.seen.links_lost, ran.seen.went_on), (1, 1), "{name}");
        assert_eq!(ran.states(), [(2, chunky::BootState::Trial)], "{name}");
        assert_eq!(ran.result.unwrap().plans, 1, "{name}: nothing is sent again");
    }
}

/// Waits for a device that stays away as long as one search takes, then says what it runs.
#[tokio::test]
async fn a_device_that_never_comes_back_is_reported() {
    for (delivery, options) in deliveries() {
        let options = Options {
            timeouts: Some(Timeouts {
                reboot: Duration::from_millis(200),
                ..options.timeouts.unwrap()
            }),
            ..options
        };
        let in_download = Faults {
            reset_at_calls: vec![4],
            stays_off: true,
            ..Faults::default()
        };
        let ran = update(&format!("gone-{delivery}"), in_download, &options).await;
        let error = ran.result.expect_err("the device is gone");
        assert!(
            matches!(&error, UpdateError::StillOld(cause) if matches!(**cause, UpdateError::Reconnect(_))),
            "{error:?}"
        );
        let text = error.to_string();
        assert!(text.contains("the device did not come back"), "{text}");
        assert!(text.contains("still runs its old image"), "{text}");
        assert_eq!((ran.seen.links_lost, ran.seen.went_on), (1, 0), "{delivery}");

        // lost while it checked the image: the host does not know which one runs, and does not claim to
        let at_finish = Faults {
            at_finish: AtFinish::Resets,
            stays_off: true,
            ..Faults::default()
        };
        let ran = update(&format!("gone-finish-{delivery}"), at_finish, &options).await;
        let error = ran.result.expect_err("the device is gone");
        assert!(matches!(error, UpdateError::MayBeStaged(_)), "{error:?}");
    }
}

/// A device that resets before it takes anything, again and again: as many searches as `max_lost`.
#[tokio::test]
async fn resets_without_progress_end_the_update() {
    for (delivery, options) in deliveries() {
        let options = Options {
            max_lost: Some(2),
            ..options
        };
        let faults = Faults {
            reset_at_begin: true,
            ..Faults::default()
        };
        let ran = update(&format!("loop-{delivery}"), faults, &options).await;
        let error = ran.result.as_ref().expect_err("nothing ever arrives");
        assert!(matches!(error, UpdateError::StillOld(_)), "{error:?}");
        assert_eq!(ran.boots.len(), 2, "{delivery}");
        assert_eq!(ran.link.finish_op.load(Ordering::Relaxed), 0, "{delivery}");
    }
}

/// The time without the device is limited too: none left, no search.
#[tokio::test]
async fn the_time_without_the_device_is_limited() {
    let options = Options {
        max_offline: Some(Duration::ZERO),
        ..options()
    };
    let faults = Faults {
        reset_at_calls: vec![10],
        ..Faults::default()
    };
    let ran = update("offline", faults, &options).await;
    let error = ran.result.expect_err("no time to search");
    assert!(matches!(error, UpdateError::StillOld(_)), "{error:?}");
    assert!(ran.boots.is_empty());
}

/// Somebody else brought another image while the device was away: the host stops and names it.
#[tokio::test]
async fn a_device_that_comes_back_with_another_image_is_left_alone() {
    let (old, _) = releases();
    let faults = Faults {
        reset_at_calls: vec![10],
        other_image: Some(image(&old, 9, &signer())),
        ..Faults::default()
    };
    let ran = update("other-image", faults, &options()).await;
    let error = ran.result.expect_err("not the image the plan was made on");
    assert!(
        matches!(error, UpdateError::OtherImage { version: Some(9), .. }),
        "{error:?}"
    );
    assert!(error.to_string().contains("version 9"), "{error}");
}
