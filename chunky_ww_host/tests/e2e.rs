//! A whole update from the host library down to the flash: `chunky_ww_host` over `wire_weaver_client`, the
//! simulated USB high speed of `in_process` (512 B packets), `ww_device::Server` with `chunky_ww` on the simulated
//! B135 (STM32H725IG layout, embassy-boot swap). Delta and full image, a lost reply, DFU changed under the plan,
//! a trial that never confirms, a revert on purpose; the plan in one stream (`StageBulk`) over USB and over a
//! slow UDP link that loses and reorders datagrams and is cut for a while, and with power cut at every flash
//! operation of a bulk apply. [`one_slot`] has the update in place of the simulated B129A, [`resets`] the device that
//! resets while it receives the image.

mod one_slot;
mod resets;
mod sim;

use std::time::Duration;

use chunky::chips::STM32H725IG;
use chunky::descriptor::Trust;
use chunky_server::{ImageMeta, Signer, build_image, vectors};
use chunky_ww::Limits;
use chunky_ww_host::{Delivery, Event, Node, Options, Timeouts, UpdateError, flash, reboot_into_trial, seal_for_node};
use sim::{Faults, Follow, Lossy, PRODUCT, SelfTest, SimB135};
use std::sync::atomic::Ordering;
use ww_dfu::{BootState, BootTarget, Outcome};

const KB: usize = 1024;

fn signer() -> Signer {
    Signer::from_seed(&[0x35; 32])
}

fn image(payload: &[u8], version: u32, signer: &Signer) -> Vec<u8> {
    let meta = ImageMeta {
        product_id: PRODUCT,
        version,
        security_counter: 0,
    };
    build_image(payload, &STM32H725IG, &meta, signer).unwrap()
}

/// Firmware of 160 KB, and a next version of it: a changed vector table, a few changed chunks, a moved one and
/// 4 KB more at the end.
fn releases() -> (Vec<u8>, Vec<u8>) {
    let old = vectors::junk(1, 160 * KB);
    let mut new = old.clone();
    new[..64].copy_from_slice(&vectors::junk(2, 64));
    new[40 * KB..42 * KB].copy_from_slice(&vectors::junk(3, 2 * KB));
    new.copy_within(10 * KB..12 * KB, 100 * KB);
    new.extend_from_slice(&vectors::junk(4, 4 * KB));
    (old, new)
}

/// Fast timeouts: the simulator answers at once, a lost reply should not hold a test for seconds. One call per
/// step, whatever the round trip.
fn options() -> Options {
    Options {
        timeouts: Some(Timeouts {
            call: Duration::from_millis(300),
            erase: Duration::from_millis(200),
            finish: Duration::from_secs(5),
            reboot: Duration::from_secs(5),
            confirm: Duration::from_secs(5),
        }),
        delivery: Delivery::Steps,
        ..Options::default()
    }
}

/// [`options`] with the plan in one stream.
fn bulk() -> Options {
    Options {
        delivery: Delivery::Bulk,
        ..options()
    }
}

fn limits(in_flight: u8) -> Limits {
    Limits {
        max_piece: 1024,
        in_flight,
        writes_in_background: false,
    }
}

/// Events seen, for checks on progress.
#[derive(Default)]
struct Seen {
    sent: Option<(u64, u64)>,
    replans: u32,
    staged: bool,
}

impl Seen {
    fn on(&mut self, event: Event<'_>) {
        match event {
            Event::Sent { done, total } => {
                assert!(done <= total);
                if let Some((before, _)) = self.sent {
                    assert!(done >= before, "progress goes forward");
                }
                self.sent = Some((done, total));
            }
            // a new plan counts from its start
            Event::Planned { .. } => self.sent = None,
            Event::Replanning(_) => self.replans += 1,
            Event::Staged => self.staged = true,
            _ => {}
        }
    }
}

#[tokio::test]
async fn delta_update_runs_and_confirms() {
    let signer = signer();
    let (old, new) = releases();
    let mut device = SimB135::start(
        "delta",
        image(&old, 1, &signer),
        signer.trust(),
        limits(4),
        Faults::default(),
    );
    assert_eq!(device.booted().await.version, 1);
    let client = device.connect().await;

    let node = Node::open(&client, None, None).await.unwrap();
    assert_eq!(node.geometry, STM32H725IG, "found by geometry id among the presets");
    assert_eq!(node.info.app.map(|app| app.product.0), Some(PRODUCT));
    let new_image = seal_for_node(&new, &node.info, &node.geometry, Default::default(), &signer).unwrap();
    drop(node);

    let mut seen = Seen::default();
    let mut follow = Follow {
        device: &mut device,
        boots: vec![],
    };
    let report = flash(client, &mut follow, &new_image, &options(), &mut |e| seen.on(e))
        .await
        .unwrap();

    assert_eq!(report.node.boot_state, BootState::Confirmed);
    assert_eq!(
        report.node.app.map(|app| app.version.0),
        Some(2),
        "the running version + 1 by default"
    );
    assert_eq!(report.last_result().outcome, Outcome::Confirmed);
    assert_eq!(follow.boots.len(), 1);
    assert_eq!(follow.boots[0].state, chunky::BootState::Trial);
    assert!(report.stats.copied > 50, "most chunks are copied: {:?}", report.stats);
    assert!(
        report.stats.written <= 6,
        "only what changed goes over the wire: {:?}",
        report.stats
    );
    assert_eq!(report.plans, 1);
    assert_eq!(report.counts.resends, 0);
    let (done, total) = seen.sent.unwrap();
    assert_eq!(done, total);
    assert!(seen.staged);
}

#[tokio::test]
async fn full_image_on_an_unsigned_device() {
    let (old, _) = releases();
    let other = vectors::junk(9, 200 * KB);
    let unsigned = Signer::Unsigned;
    let mut device = SimB135::start(
        "full",
        image(&old, 7, &unsigned),
        Trust::Unsigned,
        limits(1),
        Faults::default(),
    );
    device.booted().await;
    let client = device.connect().await;
    let node = Node::open(&client, None, None).await.unwrap();
    assert_eq!(node.info.seal, ww_dfu::Seal::Unsigned);
    // a key where the device checks no signature is refused before anything is sent
    let refused = seal_for_node(&other, &node.info, &node.geometry, Default::default(), &signer());
    assert!(matches!(refused, Err(UpdateError::WrongImage(_))), "{refused:?}");
    let new_image = seal_for_node(&other, &node.info, &node.geometry, Default::default(), &unsigned).unwrap();
    drop(node);

    let mut follow = Follow {
        device: &mut device,
        boots: vec![],
    };
    let report = flash(client, &mut follow, &new_image, &options(), &mut |_| {})
        .await
        .unwrap();
    assert_eq!(report.node.boot_state, BootState::Confirmed);
    assert_eq!(report.node.app.map(|app| app.version.0), Some(8));
    assert_eq!(report.stats.copied, 0, "nothing in common: {:?}", report.stats);
    // 100 chunks of payload and the descriptor's
    assert_eq!(report.stats.written, 101);
}

#[tokio::test]
async fn a_lost_reply_is_sent_again() {
    let signer = signer();
    let (old, new) = releases();
    let faults = Faults {
        lose_reply_of_step: Some(5),
        ..Faults::default()
    };
    let mut device = SimB135::start("lost", image(&old, 1, &signer), signer.trust(), limits(4), faults);
    device.booted().await;
    let new_image = image(&new, 2, &signer);
    let client = device.connect().await;
    let mut follow = Follow {
        device: &mut device,
        boots: vec![],
    };
    let report = flash(client, &mut follow, &new_image, &options(), &mut |_| {})
        .await
        .unwrap();
    assert_eq!(report.node.boot_state, BootState::Confirmed);
    assert_eq!(report.node.app.map(|app| app.version.0), Some(2));
    assert!(report.counts.resends > 0, "{:?}", report.counts);
    assert_eq!(report.plans, 1, "a lost reply needs no new plan");
}

#[tokio::test]
async fn dfu_changed_under_the_plan_is_planned_again() {
    let signer = signer();
    let (old, new) = releases();
    // chunk 0 changes in the new image; the plan programs it without an erase, trusting DFU blank
    let faults = Faults {
        dirty_dfu_chunk: Some(0),
        ..Faults::default()
    };
    let mut device = SimB135::start("not-blank", image(&old, 1, &signer), signer.trust(), limits(2), faults);
    device.booted().await;
    let new_image = image(&new, 2, &signer);
    let client = device.connect().await;
    let mut seen = Seen::default();
    let mut follow = Follow {
        device: &mut device,
        boots: vec![],
    };
    let report = flash(client, &mut follow, &new_image, &options(), &mut |e| seen.on(e))
        .await
        .unwrap();
    assert_eq!(report.node.boot_state, BootState::Confirmed);
    assert_eq!(report.node.app.map(|app| app.version.0), Some(2));
    assert_eq!(report.plans, 2, "CUSTOM_NOT_BLANK: manifest read again, planned again");
    assert_eq!(seen.replans, 1);
    assert!(
        report.stats.erased_blocks >= 1,
        "the second plan erases the dirty block"
    );
}

#[tokio::test]
async fn a_trial_that_never_confirms_is_reverted() {
    let signer = signer();
    let (old, new) = releases();
    let faults = Faults {
        self_test: SelfTest::Crashes(Duration::from_millis(150)),
        ..Faults::default()
    };
    let mut device = SimB135::start("crash", image(&old, 1, &signer), signer.trust(), limits(4), faults);
    device.booted().await;
    let new_image = image(&new, 2, &signer);
    let client = device.connect().await;
    let mut follow = Follow {
        device: &mut device,
        boots: vec![],
    };
    let report = flash(client, &mut follow, &new_image, &options(), &mut |_| {})
        .await
        .unwrap();
    assert_eq!(report.node.boot_state, BootState::Reverted);
    assert_eq!(
        report.node.app.map(|app| app.version.0),
        Some(1),
        "the old image runs again"
    );
    assert_eq!(report.last_result().outcome, Outcome::Reverted);
    let states: Vec<_> = follow.boots.iter().map(|b| (b.version, b.state)).collect();
    assert_eq!(
        states,
        [(2, chunky::BootState::Trial), (1, chunky::BootState::Reverted)]
    );
}

#[tokio::test]
async fn revert_on_purpose() {
    let signer = signer();
    let (old, new) = releases();
    let faults = Faults {
        self_test: SelfTest::Passes(Duration::from_secs(600)),
        ..Faults::default()
    };
    let mut device = SimB135::start("revert", image(&old, 1, &signer), signer.trust(), limits(4), faults);
    device.booted().await;
    let client = device.connect().await;
    let mut node = Node::open(&client, None, options().timeouts).await.unwrap();
    node.stage(&image(&new, 2, &signer), &options(), &mut |_| {})
        .await
        .unwrap();
    assert_eq!(node.info.boot_state, BootState::Staged);
    drop(client);

    let mut follow = Follow {
        device: &mut device,
        boots: vec![],
    };
    let (mut node, _client) = reboot_into_trial(node, &mut follow, &mut |_| {}).await.unwrap();
    assert_eq!(node.info.boot_state, BootState::Trial);
    assert_eq!(node.info.app.map(|app| app.version.0), Some(2));
    node.revert().await.unwrap();
    // refused from now on: the trial is given up
    assert!(node.confirm().await.is_err());
    node.reboot(BootTarget::App).await.unwrap();
    drop(node);
    let client = follow.reconnect_now().await;
    let node = Node::open(&client, None, None).await.unwrap();
    assert_eq!(node.info.boot_state, BootState::Reverted);
    assert_eq!(node.info.app.map(|app| app.version.0), Some(1));
    assert_eq!(node.info.last_result.outcome, Outcome::Reverted);
}

#[tokio::test]
async fn a_bulk_update_runs_and_confirms() {
    let signer = signer();
    let (old, new) = releases();
    let mut device = SimB135::start(
        "bulk",
        image(&old, 1, &signer),
        signer.trust(),
        limits(1),
        Faults::default(),
    );
    device.booted().await;
    let new_image = image(&new, 2, &signer);
    let client = device.connect().await;
    let mut seen = Seen::default();
    let mut follow = Follow {
        device: &mut device,
        boots: vec![],
    };
    let report = flash(client, &mut follow, &new_image, &bulk(), &mut |e| seen.on(e))
        .await
        .unwrap();
    assert_eq!(report.node.boot_state, BootState::Confirmed);
    assert_eq!(report.node.app.map(|app| app.version.0), Some(2));
    assert_eq!(report.plans, 1);
    assert_eq!(report.counts.resends, 0);
    let (done, total) = seen.sent.unwrap();
    assert_eq!(done, total);
    assert!(seen.staged);
}

#[tokio::test]
async fn dfu_changed_under_a_bulk_plan_is_planned_again() {
    let signer = signer();
    let (old, new) = releases();
    let faults = Faults {
        dirty_dfu_chunk: Some(0),
        ..Faults::default()
    };
    let mut device = SimB135::start(
        "bulk-not-blank",
        image(&old, 1, &signer),
        signer.trust(),
        limits(1),
        faults,
    );
    device.booted().await;
    let new_image = image(&new, 2, &signer);
    let client = device.connect().await;
    let mut seen = Seen::default();
    let mut follow = Follow {
        device: &mut device,
        boots: vec![],
    };
    let report = flash(client, &mut follow, &new_image, &bulk(), &mut |e| seen.on(e))
        .await
        .unwrap();
    assert_eq!(report.node.app.map(|app| app.version.0), Some(2));
    assert_eq!(report.plans, 2, "CUSTOM_NOT_BLANK in a plan_ack: planned again");
    assert_eq!(seen.replans, 1);
}

/// A slow link with losses: the sink's resends and, past them, the node's resume carry the stream through.
fn lossy_bulk() -> Options {
    Options {
        max_lost: Some(64),
        ..bulk()
    }
}

#[tokio::test]
async fn bulk_over_a_slow_lossy_link() {
    let signer = signer();
    let (old, new) = releases();
    for seed in 1..=3 {
        let faults = Faults {
            lossy: Some(Lossy {
                seed,
                lose: 20,
                swap: 30,
                delay: Duration::from_millis(1),
            }),
            ..Faults::default()
        };
        let name = format!("bulk-lossy-{seed}");
        let mut device = SimB135::start(&name, image(&old, 1, &signer), signer.trust(), limits(1), faults);
        device.booted().await;
        let link = device.link();
        let new_image = image(&new, 2, &signer);
        let client = device.connect().await;
        let mut seen = Seen::default();
        let mut follow = Follow {
            device: &mut device,
            boots: vec![],
        };
        let report = flash(client, &mut follow, &new_image, &lossy_bulk(), &mut |e| seen.on(e))
            .await
            .unwrap_or_else(|e| panic!("seed {seed}: {e}"));
        assert_eq!(report.node.boot_state, BootState::Confirmed, "seed {seed}");
        assert_eq!(report.node.app.map(|app| app.version.0), Some(2), "seed {seed}");
        assert!(
            link.lost.load(Ordering::Relaxed) > 0,
            "seed {seed}: the link lost nothing"
        );
        assert!(link.segments.load(Ordering::Relaxed) > 0, "seed {seed}");
        assert_eq!(link.steps.load(Ordering::Relaxed), 0, "seed {seed}: no step calls");
    }
}

#[tokio::test]
async fn a_cut_link_resumes_the_bulk_stream() {
    let signer = signer();
    let (old, new) = releases();
    let faults = Faults {
        lossy: Some(Lossy {
            seed: 7,
            lose: 0,
            swap: 0,
            delay: Duration::from_millis(1),
        }),
        ..Faults::default()
    };
    let mut device = SimB135::start("bulk-cut", image(&old, 1, &signer), signer.trust(), limits(1), faults);
    device.booted().await;
    let link = device.link();
    let new_image = image(&new, 2, &signer);
    let client = device.connect().await;
    // the link goes dead for a second, longer than any timeout of the sink, after the 5th segment
    let cutter = link.clone();
    tokio::spawn(async move {
        while cutter.segments.load(Ordering::Relaxed) < 5 {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        cutter.cut.store(true, Ordering::Relaxed);
        tokio::time::sleep(Duration::from_secs(1)).await;
        cutter.cut.store(false, Ordering::Relaxed);
    });
    let mut seen = Seen::default();
    let mut follow = Follow {
        device: &mut device,
        boots: vec![],
    };
    let report = flash(client, &mut follow, &new_image, &lossy_bulk(), &mut |e| seen.on(e))
        .await
        .unwrap();
    assert_eq!(report.node.boot_state, BootState::Confirmed);
    assert_eq!(report.node.app.map(|app| app.version.0), Some(2));
    assert!(link.lost.load(Ordering::Relaxed) > 0, "the cut lost datagrams");
    assert!(report.counts.resends > 0, "the stream began again: {:?}", report.counts);
    assert_eq!(report.plans, 1, "a cut link needs no new plan");
}

/// Flashes `image` until it runs: after a power cut the host finds the device again and starts over, planning from
/// what the flash holds.
async fn flash_through_cuts(device: &mut SimB135, image: &[u8], options: &Options) -> chunky_ww_host::Report {
    let mut client = device.connect().await;
    for _ in 0..3 {
        let mut follow = Follow {
            device: &mut *device,
            boots: vec![],
        };
        match flash(client, &mut follow, image, options, &mut |_| {}).await {
            Ok(report) => return report,
            Err(_) => client = follow.reconnect_now().await,
        }
    }
    panic!("no update after 3 attempts");
}

#[tokio::test]
async fn bulk_survives_a_power_cut_at_every_flash_operation() {
    let signer = signer();
    let (old, new) = releases();
    let (old, new) = (image(&old, 1, &signer), image(&new, 2, &signer));
    let options = Options {
        max_lost: Some(2),
        ..bulk()
    };
    // where the apply's flash operations are, from a run without cuts
    let (first, last) = {
        let mut device = SimB135::start("bulk-ops", old.clone(), signer.trust(), limits(1), Faults::default());
        device.booted().await;
        let link = device.link();
        let report = flash_through_cuts(&mut device, &new, &options).await;
        assert_eq!(report.node.app.map(|app| app.version.0), Some(2));
        (
            link.first_segment_op.load(Ordering::Relaxed),
            link.finish_op.load(Ordering::Relaxed),
        )
    };
    assert!(last > first + 10, "the apply writes: ops {first}..{last}");
    // a few devices at a time, each on its own thread
    let trust = signer.trust();
    let cuts: Vec<u64> = (first..last).collect();
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            for batch in cuts.chunks(8) {
                let mut set = tokio::task::JoinSet::new();
                for &cut in batch {
                    let (old, new, options) = (old.clone(), new.clone(), options.clone());
                    set.spawn_local(async move {
                        let faults = Faults {
                            cut_at_op: Some(cut),
                            ..Faults::default()
                        };
                        let name = format!("bulk-cut-{cut}");
                        let mut device = SimB135::start(&name, old, trust, limits(1), faults);
                        device.booted().await;
                        let link = device.link();
                        let report = flash_through_cuts(&mut device, &new, &options).await;
                        assert_eq!(link.cuts.load(Ordering::Relaxed), 1, "cut at op {cut}");
                        assert_eq!(report.node.boot_state, BootState::Confirmed, "cut at op {cut}");
                        assert_eq!(report.node.app.map(|app| app.version.0), Some(2), "cut at op {cut}");
                    });
                }
                while let Some(done) = set.join_next().await {
                    done.unwrap();
                }
            }
        })
        .await;
}

/// The call sequence of ww_dfu's `2C-APP-BULK` transcript (ww_stdlib `tests/dfu_scenarios/transcripts`) on chunky's
/// node: a bulk session, the host restarting part way through while the device keeps the session, `begin_bulk`
/// again resuming at the step in flight, the `plan` sink continued from its cursor, `plan_ack` Complete, finish,
/// reboot, the host's confirm. The `Stage::event` stream reports the steps and the staged image.
#[tokio::test]
async fn chunky_follows_the_2c_app_bulk_transcript() {
    use std::num::NonZeroU32;

    use chunky::plan::PLAN_HEADER_LEN;
    use chunky_server::{MemStore, Release, plan};
    use wire_weaver::prelude::MaxLen;
    use ww_dfu::{AckEvery, BulkStatus, PlanSegmentOwned, StageEvent, Target};
    use ww_si::{Bytes, Index};

    const MAX_PIECE: usize = 64;
    // past the first step, a WRITE of one 2 KB chunk (the transcript's node takes 3)
    const BEFORE: usize = 40;
    let signer = signer();
    let (old, new) = releases();
    let faults = Faults {
        // the host confirms, as in the transcript
        self_test: SelfTest::Passes(Duration::from_secs(600)),
        ..Faults::default()
    };
    let small = Limits {
        max_piece: MAX_PIECE as u32,
        in_flight: 1,
        writes_in_background: false,
    };
    let mut device = SimB135::start("2c-app-bulk", image(&old, 1, &signer), signer.trust(), small, faults);
    device.booted().await;
    let new_image = image(&new, 2, &signer);

    // node.node(), stage.limits()
    let client = device.connect().await;
    let mut node = Node::open(&client, None, options().timeouts).await.unwrap();
    assert!(node.info.offers.stage_bulk);
    let limits = node.dfu.stage.limits().call().await.unwrap();
    assert_eq!(limits.max_piece.get() as usize, MAX_PIECE);
    let manifest = node.read_manifest(None, &mut |_| {}).await.unwrap();
    let mut store = MemStore::default();
    let release = Release::add(&new_image, &node.geometry, &mut store).unwrap();
    let encoded = plan(&node.geometry, &manifest, &release, &store, &Default::default())
        .unwrap()
        .encode();
    let (header, body) = encoded.split_at(PLAN_HEADER_LEN);
    let begin = |node: &Node| {
        node.dfu
            .bulk
            .begin_bulk(
                Target::Live,
                MaxLen::new(header.to_vec()).unwrap(),
                Bytes::new(body.len() as u32),
                AckEvery::from(None),
            )
            .call()
    };
    let segment = |from: usize| PlanSegmentOwned {
        offset: Index::new(from as u32),
        data: MaxLen::new(body[from..(from + MAX_PIECE).min(body.len())].to_vec()).unwrap(),
    };

    // bulk.begin_bulk, then segments on a session the host names
    let session = begin(&node).await.unwrap();
    assert!(!session.resumed);
    assert_eq!(session.resume_byte.get(), 0);
    let mut sink = node.dfu.bulk.plan().await.unwrap();
    sink.open_session(NonZeroU32::new(1).unwrap()).await.unwrap();
    for i in 0..BEFORE {
        sink.send_owned(segment(i * MAX_PIECE)).await.unwrap();
    }
    sink.flush().await.unwrap();
    let cursor = sink.cursor().expect("a credit sink session");

    // the host restarts; the device keeps its session
    drop((sink, node, client));
    let client = device.connect().await;
    let node = Node::open(&client, None, options().timeouts).await.unwrap();
    let session = begin(&node).await.unwrap();
    assert!(session.resumed);
    let from = session.resume_byte.get() as usize;
    assert!(from <= BEFORE * MAX_PIECE, "at the step in flight: {from}");
    assert!(session.resume_step.get() > 0, "steps ran: {session:?}");
    let mut acks = node.dfu.bulk.plan_ack().call().await.unwrap();
    let mut events = node.dfu.stage.event().call().await.unwrap();

    // the plan sink continues its session; the step in flight comes again from its first byte
    let (mut sink, at) = node.dfu.bulk.plan_resume(cursor).await.unwrap();
    assert_eq!(at, BEFORE as u64, "the device has the segments of the session");
    let mut offset = from;
    while offset < body.len() {
        sink.send_owned(segment(offset)).await.unwrap();
        offset = (offset + MAX_PIECE).min(body.len());
    }
    sink.flush().await.unwrap();
    let ack = tokio::time::timeout(Duration::from_secs(2), acks.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(ack.status, BulkStatus::Complete);
    assert_eq!(ack.have.get() as usize, body.len());

    // stage.finish, boot.reboot, boot.confirm, node.node()
    assert_eq!(node.dfu.stage.finish().call().await.unwrap(), BootState::Staged);
    let mut seen = vec![];
    while let Ok(Ok(event)) = tokio::time::timeout(Duration::from_millis(200), events.recv()).await {
        seen.push(event);
    }
    assert!(
        seen.iter().any(|e| matches!(e, StageEvent::Applying { .. })),
        "{seen:?}"
    );
    assert_eq!(seen.last(), Some(&StageEvent::Finished(BootState::Staged)), "{seen:?}");
    drop((sink, acks, events, client));
    let mut follow = Follow {
        device: &mut device,
        boots: vec![],
    };
    let (mut node, _client) = reboot_into_trial(node, &mut follow, &mut |_| {}).await.unwrap();
    assert_eq!(node.info.boot_state, BootState::Trial);
    node.confirm().await.unwrap();
    let info = node.refresh().await.unwrap();
    assert_eq!(info.boot_state, BootState::Confirmed);
    assert_eq!(info.app.map(|app| app.version.0), Some(2));
}
