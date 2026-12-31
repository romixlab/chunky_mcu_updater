//! One slot, written in place by its updater (BOOT-6, SPEC §8.3, §8.4, §9.3): power cut at every flash operation of a
//! whole update. After every cut the device runs a verified release or waits in the updater, and the next plan
//! completes, also when the progress record is damaged.

mod common;

use chunky::chips;
use chunky::geometry::FlashGeometry;
use chunky::in_place::BootOutcome;
use chunky::plan::{PLAN_HEADER_LEN, Step};
use chunky::progress::{Checkpoint, Found, Record, record_len};
use chunky::{ApplyError, BootState, ChunkHash, ImageError};
use chunky_server::planner::PlanStep;
use chunky_server::{Manifest, Policy, plan};
use chunky_sim::{Device, F1, FlashModel, G0, H7Mini, InPlace, Rp2350};
use chunky_ww::ww_dfu::{self, BulkStatus, Error, Outcome, Profile, Role, Slot, Target};
use common::ww::{Link, OverWw, calls, limits};
use common::{Client, PRODUCT, World, bytes, signer};
use proptest::prelude::*;

/// Ways each cut is torn. `CHUNKY_SWEEP_SEEDS=500 just test` digs deeper.
fn seeds() -> u64 {
    std::env::var("CHUNKY_SWEEP_SEEDS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(16)
}

/// The header and the body of an encoded plan.
fn split(plan: &[u8]) -> (&[u8; PLAN_HEADER_LEN], &[u8]) {
    plan.split_first_chunk().expect("a plan is longer than its header")
}

/// A host that keeps its plan: after a cut it sends the same header and goes on where the updater says. When the
/// updater has no record of the plan, it reads the manifest and plans again.
#[derive(Default)]
struct Keeping {
    plan: Option<Vec<u8>>,
    /// Sessions that went on from the record.
    resumed: u32,
    /// Sessions that went on after at least one finished block.
    skipped_blocks: u32,
    /// Sessions that began a plan from its first step.
    started: u32,
}

impl<M: FlashModel> Client<M, InPlace> for Keeping {
    fn confirm(&mut self, _device: &Device<M, InPlace>) -> bool {
        true
    }

    fn session(&mut self, device: &Device<M, InPlace>, world: &World) -> Option<usize> {
        let point = self
            .plan
            .as_ref()
            .and_then(|plan| device.resume_point(split(plan).0).expect("the header was good before"));
        match point {
            Some((step, at)) => {
                let body = split(self.plan.as_ref().expect("a resumed plan was kept")).1;
                assert!(
                    at as usize == body.len() || body[at as usize] == Step::ERASE_TAG,
                    "resumed at step {step}, which is not an ERASE"
                );
                self.resumed += 1;
                self.skipped_blocks += (step > 0) as u32;
            }
            None => {
                self.started += 1;
                let manifest = device.manifest().ok()?;
                self.plan = Some(world.plan_for(&manifest, &world.new_release).encode());
            }
        }
        let plan = self.plan.as_ref().expect("kept or just made");
        match device.apply(plan) {
            Ok(_) => Some(plan.len()),
            Err(error) => {
                assert!(
                    device.flash.borrow().is_dead(),
                    "the plan failed without a power cut: {error:?}"
                );
                None
            }
        }
    }
}

/// Damages the progress record: some units of it fault, or hold junk where the family has no ECC.
fn damage_record<M: FlashModel>(device: &Device<M, InPlace>, seed: u64) {
    let geometry = &device.geometry;
    let len = record_len(geometry.blocks(), geometry.write) as usize;
    let units = len / M::UNIT;
    let base = geometry.state.offset as usize;
    let picks = bytes(seed + 1, 8);
    for i in 0..=(seed % 3) as usize {
        let pick = u16::from_le_bytes([picks[2 * i], picks[2 * i + 1]]) as usize;
        // Every fourth time the header is hit for certain.
        let unit = if seed.is_multiple_of(4) && i == 0 {
            0
        } else {
            pick % units
        };
        let at = base + unit * M::UNIT;
        let mut flash = device.flash.borrow_mut();
        if M::RULE.ecc() {
            flash.inject_ecc(at);
        } else {
            flash.load(at, &bytes(seed + 7, M::UNIT));
        }
    }
}

/// Runs the device until it runs the new release. `cuts` are armed one after another, each `(operations from now,
/// seed)`; with `damage` the record is damaged after each cut.
fn update<M: FlashModel>(
    device: &Device<M, InPlace>,
    world: &World,
    cuts: &[(u64, u64)],
    damage: bool,
    client: &mut impl Client<M, InPlace>,
) {
    let mut cuts = cuts.iter();
    let mut armed = cuts.next();
    let arm = |cut: Option<&(u64, u64)>| {
        if let Some(&(after, seed)) = cut {
            device.flash.borrow_mut().cut_after(after, seed);
        }
    };
    arm(armed);
    for _ in 0..60 {
        if device.flash.borrow().is_dead() {
            device.flash.borrow_mut().power_on();
            if damage {
                damage_record(device, armed.map_or(0, |cut| cut.1));
            }
            armed = cuts.next();
            arm(armed);
        }
        match device.boot() {
            Ok(BootOutcome::Run { image }) => {
                let slot = device.dump(world.geometry.active);
                if slot == world.new {
                    assert_eq!(image.version, 2);
                    return;
                }
                assert!(
                    slot == world.old,
                    "the bootloader runs something that was never released"
                );
                assert_eq!(image.version, 1);
            }
            Ok(BootOutcome::Update { .. }) => {}
            Err(_) => {
                assert!(
                    device.flash.borrow().is_dead(),
                    "the bootloader failed without a power cut"
                );
                continue;
            }
        }
        if client.session(device, world).is_none() {
            assert!(
                device.flash.borrow().is_dead(),
                "the session failed without a power cut"
            );
        }
    }
    panic!("the update does not settle");
}

/// Flash operations of an update without a cut.
fn quiet_operations<M: FlashModel>(world: &World) -> u64 {
    let device = world.device_on::<M, InPlace>();
    let mut host = Keeping::default();
    update(&device, world, &[], false, &mut host);
    assert_eq!((host.started, host.resumed), (1, 0));
    let flash = device.flash.borrow();
    assert_eq!(
        flash.erase_count(world.geometry.state.offset as usize),
        1,
        "an update erases the record once"
    );
    assert!(
        flash.ops() > 5,
        "the run is suspiciously short: {} operations",
        flash.ops()
    );
    flash.ops()
}

/// Power cut at every operation of an update, each torn in `seeds` ways.
fn sweep<M: FlashModel>(chunk: u32, blocks: u32, damage: bool) {
    let world = World::on::<M, InPlace>(chunk, blocks, signer());
    let operations = quiet_operations::<M>(&world);
    let mut skipped_blocks = 0;
    for cut in 0..operations {
        for seed in 0..seeds() {
            let device = world.device_on::<M, InPlace>();
            let mut host = Keeping::default();
            update(&device, &world, &[(cut, seed * 1_000_003 + cut)], damage, &mut host);
            let erases = device.flash.borrow().erase_count(world.geometry.state.offset as usize);
            assert!(
                erases <= host.started,
                "{erases} erases of the record for {} plans",
                host.started
            );
            skipped_blocks += host.skipped_blocks;
        }
    }
    let record = record_len(world.geometry.blocks(), world.geometry.write) as usize;
    if damage && record <= M::UNIT {
        // The whole record is one program page (RP2350), so any damage takes the header with it.
        assert_eq!(skipped_blocks, 0, "a damaged header was used");
    } else {
        assert!(skipped_blocks > 0, "no cut was ever resumed behind a finished block");
    }
}

macro_rules! sweeps {
    ($($name:ident: $model:ty, chunk $chunk:expr, blocks $blocks:expr;)*) => {
        $(
            mod $name {
                use super::*;

                #[test]
                fn in_place_survives_a_cut_anywhere() {
                    sweep::<$model>($chunk, $blocks, false);
                }

                #[test]
                fn in_place_survives_a_cut_and_a_damaged_record() {
                    sweep::<$model>($chunk, $blocks, true);
                }
            }
        )*
    };
}

sweeps! {
    f1: F1, chunk 1024, blocks 8;
    f1_half_page_chunks: F1, chunk 512, blocks 4;
    g0: G0, chunk 2048, blocks 6;
    h7_small_chunks_in_big_sectors: H7Mini, chunk 2048, blocks 3;
    rp2350: Rp2350, chunk 4096, blocks 4;
}

/// A host that plans again after every cut, over the `ww_dfu` node, by steps and in one stream.
#[test]
fn the_node_survives_a_cut_anywhere() {
    let world = World::on::<G0, InPlace>(2048, 6, signer());
    let operations = quiet_operations::<G0>(&world);
    for cut in 0..operations {
        for seed in 0..seeds() {
            let link = || Link::new(seed + 1, 30);
            for mut host in [
                OverWw::new(link(), limits(512, 4)),
                OverWw::bulk(link(), limits(300, 4), 3),
            ] {
                let device = world.device_on::<G0, InPlace>();
                update(&device, &world, &[(cut, seed * 1_000_003 + cut)], false, &mut host);
            }
        }
    }
}

fn updates_to_new<M: FlashModel>(geometry: FlashGeometry) {
    assert_eq!(
        (M::FAMILY, M::ERASE_SIZE as u32, M::WRITE_SIZE as u32),
        (geometry.family, geometry.erase, geometry.write),
        "the flash model is the one of this layout"
    );
    quiet_operations::<M>(&World::with_geometry(geometry, signer()));
}

#[test]
fn stm32g0b1ce_in_place() {
    updates_to_new::<G0>(chips::STM32G0B1CE_IN_PLACE);
}

#[test]
fn stm32f103cb_golden() {
    updates_to_new::<F1>(chips::STM32F103CB_GOLDEN);
}

/// A device that was never programmed waits in the updater and takes a whole image.
#[test]
fn a_blank_device_takes_a_first_image() {
    let world = World::on::<G0, InPlace>(2048, 6, signer());
    let device = Device::<G0, InPlace>::new(world.geometry, world.signer.trust(), PRODUCT);
    assert!(matches!(device.boot(), Ok(BootOutcome::Update { .. })));
    assert_eq!(device.boot_state(), Ok(BootState::Updating));
    update(&device, &world, &[], false, &mut Keeping::default());
    assert_eq!(device.boot_state(), Ok(BootState::Confirmed));
}

/// A device cut half way through the update to the new release, and the plan it was running.
fn half_way(world: &World) -> (Device<G0, InPlace>, Vec<u8>) {
    let device = world.device_on::<G0, InPlace>();
    let encoded = world.plan_for(&device.manifest().unwrap(), &world.new_release).encode();
    let mut seed = 0;
    // The latest cut that leaves the slot invalid and a finished block in the record.
    for cut in (0..quiet_operations::<G0>(world)).rev() {
        seed += 1;
        let device = world.device_on::<G0, InPlace>();
        device.flash.borrow_mut().cut_after(cut, seed);
        if device.apply(&encoded).is_ok() {
            continue;
        }
        device.flash.borrow_mut().power_on();
        let waits = matches!(device.boot(), Ok(BootOutcome::Update { .. }));
        let point = device.resume_point(split(&encoded).0).unwrap();
        if waits && point.is_some_and(|(step, at)| step > 0 && (at as usize) < split(&encoded).1.len()) {
            return (device, encoded);
        }
    }
    panic!("no cut leaves an update half way");
}

/// The record belongs to one header: another plan starts from its first step, and the first plan is then forgotten.
#[test]
fn a_record_of_another_plan_is_not_used() {
    let world = World::on::<G0, InPlace>(2048, 6, signer());
    let (device, first) = half_way(&world);
    let back = world.plan_for(&device.manifest().unwrap(), &world.old_release).encode();
    assert_eq!(device.resume_point(split(&back).0), Ok(None));
    device.apply(&back).unwrap();
    assert!(matches!(device.boot(), Ok(BootOutcome::Run { image }) if image.version == 1));
    assert_eq!(device.resume_point(split(&first).0), Ok(None));
}

/// Two plans to one image can share a header. When the step at the recorded place does not fit, the record goes and
/// the plan starts over.
#[test]
fn a_record_that_does_not_fit_the_steps_is_dropped() {
    let world = World::on::<G0, InPlace>(2048, 6, signer());
    let (device, encoded) = half_way(&world);
    let (_, at) = device.resume_point(split(&encoded).0).unwrap().expect("half way");
    let mut other = encoded.clone();
    other[PLAN_HEADER_LEN + at as usize] = Step::WRITE_TAG;
    assert!(
        device.apply(&other).is_err(),
        "a WRITE where the block starts with an ERASE"
    );
    assert_eq!(device.resume_point(split(&encoded).0), Ok(None));
    device.apply(&encoded).unwrap();
    assert!(matches!(device.boot(), Ok(BootOutcome::Run { image }) if image.version == 2));
}

/// Every step kind that could leave a slot which no resume can repair is refused, and the slot stays as it was.
#[test]
fn copy_and_unerased_writes_are_refused() {
    let world = World::on::<G0, InPlace>(2048, 6, signer());
    let device = world.device_on::<G0, InPlace>();
    let plan = world.plan_for(&device.manifest().unwrap(), &world.new_release);
    let encoded = plan.encode();
    let header = split(&encoded).0;
    let chunk = world.geometry.chunk as usize;
    let copy = PlanStep::Copy {
        dst: 0,
        src: 1,
        hash: ChunkHash::of(&world.old[chunk..2 * chunk]),
    }
    .encode();
    assert_eq!(device.apply_steps(header, &[&copy]), Err(ApplyError::CopyInPlace));
    let write = plan
        .steps
        .iter()
        .find(|step| matches!(step, PlanStep::Write { .. }))
        .expect("the release has new data")
        .encode();
    assert_eq!(device.apply_steps(header, &[&write]), Err(ApplyError::NotErased));
    assert!(device.dump(world.geometry.active) == world.old);
    assert!(matches!(device.boot(), Ok(BootOutcome::Run { image }) if image.version == 1));
}

/// A plan that ends in another image than it announced: the updater forgets it, so it cannot end there for ever.
#[test]
fn a_plan_that_does_not_verify_is_forgotten() {
    let world = World::on::<G0, InPlace>(2048, 6, signer());
    let device = world.device_on::<G0, InPlace>();
    let mut plan = world.plan_for(&device.manifest().unwrap(), &world.new_release);
    let (hash, data) = plan
        .steps
        .iter_mut()
        .find_map(|step| match step {
            PlanStep::Write { hash, data, .. } => Some((hash, data)),
            _ => None,
        })
        .expect("the release has new data");
    data[0] ^= 1;
    *hash = ChunkHash::of(data);
    let encoded = plan.encode();
    assert_eq!(device.apply(&encoded), Err(ApplyError::Image(ImageError::HashMismatch)));
    assert_eq!(device.resume_point(split(&encoded).0), Ok(None));
    assert!(matches!(device.boot(), Ok(BootOutcome::Update { .. })));
    update(&device, &world, &[], false, &mut Keeping::default());
}

/// The record by itself: what is found after each write, and that a flag is never written twice.
#[test]
fn the_record_finds_the_last_good_flag() {
    let world = World::on::<G0, InPlace>(2048, 6, signer());
    let device = world.device_on::<G0, InPlace>();
    let state = world.geometry.state;
    let mut record = Record::new(device.part(state));
    let header = [0x5A; PLAN_HEADER_LEN];
    let done = |block, erases| Checkpoint {
        block,
        erases,
        writes: erases,
    };
    assert_eq!(record.find(&header), Ok(Found::Nothing));
    record.start(&header).unwrap();
    assert_eq!(record.find(&header), Ok(Found::Started));
    record.finish_block(&header, &done(1, 1)).unwrap();
    record.finish_block(&header, &done(4, 2)).unwrap();
    assert_eq!(record.find(&header), Ok(Found::UpTo(done(4, 2))));
    // The simulator panics on a second program of a flag.
    record.finish_block(&header, &done(4, 2)).unwrap();
    // 152 bytes of header, 8 per flag.
    let flag = |block: usize| state.offset as usize + 152 + 8 * block;
    device.flash.borrow_mut().inject_ecc(flag(4));
    assert_eq!(record.find(&header), Ok(Found::UpTo(done(1, 1))));
    record.finish_block(&header, &done(4, 2)).unwrap();
    device.flash.borrow_mut().load(flag(1), &[0x33; 8]);
    assert_eq!(record.find(&header), Ok(Found::Started));
    assert_eq!(record.find(&[0x5B; PLAN_HEADER_LEN]), Ok(Found::Nothing));
    device.flash.borrow_mut().inject_ecc(state.offset as usize + 144);
    assert_eq!(record.find(&header), Ok(Found::Nothing));
    record.start(&header).unwrap();
    assert_eq!(record.find(&header), Ok(Found::Started));
    record.void().unwrap();
    assert_eq!(record.find(&header), Ok(Found::Nothing));
}

/// The node without a running image: it says so, names the step to go on from, and ends with a bootable image.
#[test]
fn the_node_resumes_without_a_running_image() {
    let world = World::on::<G0, InPlace>(2048, 6, signer());
    for bulk in [false, true] {
        let (device, encoded) = half_way(&world);
        let (header, body) = split(&encoded);
        let (step, at) = device.resume_point(header).unwrap().expect("half way");
        let mut word = [0; 32];
        let mut buf = vec![0; chunky_ww::buf_len(&world.geometry)];
        let mut node = device.node(limits(1024, 4), &mut word[..8], &mut buf).unwrap();

        let info = node.node();
        assert_eq!((info.role, info.profile), (Role::Bootloader, Profile::InPlace));
        assert!(info.app.is_none());
        assert_eq!(info.boot_state, ww_dfu::BootState::Updating);
        assert_eq!(info.last_result.outcome, Outcome::Recovery);
        assert_eq!(node.layout(Slot::Inactive).err(), Some(Error::Unsupported));
        assert_eq!(node.manifest_digest(Slot::Inactive), Err(Error::Unsupported));
        assert_eq!(node.revert(), Err(Error::Unsupported));

        if bulk {
            let session = node.begin_bulk(Target::Live, header, body.len() as u32, 0).unwrap();
            assert!(session.resumed);
            assert_eq!(session.resume_byte.get(), at);
            let mut last = None;
            for (i, segment) in body[at as usize..].chunks(700).enumerate() {
                last = node.segment(at + 700 * i as u32, segment);
            }
            assert_eq!(last.map(|ack| ack.status), Some(BulkStatus::Complete));
        } else {
            let session = node.begin(Target::Live, header).unwrap();
            assert!(session.resumed);
            assert_eq!(session.resume_step.get(), step);
            let old = Manifest::of_running_image(&world.geometry, world.signer.trust().scheme(), &world.old);
            let plan = plan(
                &world.geometry,
                &old,
                &world.new_release,
                &world.store,
                &Policy::default(),
            )
            .unwrap();
            assert_eq!(plan.encode(), encoded, "the host makes the same plan again");
            for call in calls(&plan, 1024).iter().filter(|call| call.index() >= step) {
                call.send::<G0, InPlace>(&mut node).unwrap();
            }
        }
        assert_eq!(node.finish(), Ok(ww_dfu::BootState::Confirmed));
        assert_eq!(node.finish(), Ok(ww_dfu::BootState::Confirmed), "a lost reply");
        assert_eq!(node.node().app.map(|app| app.version.0), Some(2));
        assert!(matches!(device.boot(), Ok(BootOutcome::Run { image }) if image.version == 2));
    }
}

/// The first ERASE ends the image in the slot; its security counter still holds until the reset.
#[test]
fn the_node_forgets_the_image_with_the_first_erase() {
    let world = World::on::<G0, InPlace>(2048, 6, signer());
    let device = world.device_on::<G0, InPlace>();
    let plan = world.plan_for(&device.manifest().unwrap(), &world.new_release);
    let encoded = plan.encode();
    let mut word = [0; 32];
    let mut buf = vec![0; chunky_ww::buf_len(&world.geometry)];
    let mut node = device.node(limits(1024, 1), &mut word[..8], &mut buf).unwrap();
    assert_eq!(node.node().boot_state, ww_dfu::BootState::Confirmed);
    node.manifest_digest(Slot::Active).unwrap();
    let session = node.begin(Target::Live, split(&encoded).0).unwrap();
    assert!(!session.resumed);
    assert_eq!(
        node.node().app.map(|app| app.version.0),
        Some(1),
        "begin writes nothing"
    );
    calls(&plan, 1024)[0].send::<G0, InPlace>(&mut node).unwrap();
    let info = node.node();
    assert!(info.app.is_none() && info.manifest_digest.is_none());
    assert_eq!(info.boot_state, ww_dfu::BootState::Updating);
    assert_eq!(info.security_floor.0, 1);
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    /// Several cuts in one update, at random distances, with and without damage to the record.
    #[test]
    fn repeated_cuts(cuts in prop::collection::vec((0u64..60, 0u64..1 << 40), 1..5), damage in any::<bool>(), g0 in any::<bool>()) {
        if g0 {
            let world = World::on::<G0, InPlace>(2048, 4, signer());
            update(&world.device_on::<G0, InPlace>(), &world, &cuts, damage, &mut Keeping::default());
        } else {
            let world = World::on::<H7Mini, InPlace>(2048, 2, signer());
            update(&world.device_on::<H7Mini, InPlace>(), &world, &cuts, damage, &mut Keeping::default());
        }
    }

    /// Whatever the slot holds, a plan in place has no COPY, erases every block before it programs it, programs the
    /// descriptor last and gives the release. Asking to trust blank chunks changes nothing.
    #[test]
    fn a_plan_in_place_keeps_the_rules(states in prop::collection::vec(0u8..5, 12), trust_blank in any::<Option<bool>>()) {
        let world = World::on::<H7Mini, InPlace>(2048, 3, signer());
        let geometry = &world.geometry;
        let device = world.device_on::<H7Mini, InPlace>();
        let chunk = geometry.chunk as usize;
        for (index, state) in states.iter().enumerate() {
            let range = index * chunk..(index + 1) * chunk;
            let at = geometry.active.offset as usize + range.start;
            let content = match state {
                0 => world.new[range].to_vec(),
                1 => world.old[range].to_vec(),
                2 => vec![0xFF; chunk],
                _ => bytes(100 + index as u64, chunk),
            };
            let mut flash = device.flash.borrow_mut();
            flash.load(at, &content);
            if *state == 4 {
                flash.inject_ecc(at + 32);
            }
        }
        let manifest = Manifest::parse(&device.manifest().unwrap()).unwrap();
        let plan = plan(geometry, &manifest, &world.new_release, &world.store, &Policy { trust_blank }).unwrap();
        let mut erased = None;
        for step in &plan.steps {
            match step {
                PlanStep::Erase { block } => erased = Some(*block as u32),
                PlanStep::Copy { .. } => prop_assert!(false, "a COPY in place"),
                PlanStep::Write { dst, .. } => {
                    prop_assert_eq!(erased, Some(*dst as u32 / geometry.chunks_per_block()), "a block not erased");
                }
            }
        }
        let last = geometry.chunks() - 1;
        if manifest.active[last as usize] != world.new_release.chunks[last as usize] {
            prop_assert!(
                matches!(plan.steps.last(), Some(PlanStep::Write { dst, .. }) if *dst as u32 == last),
                "the descriptor is not last"
            );
        }
        device.apply(&plan.encode()).unwrap();
        prop_assert!(device.dump(geometry.active) == world.new);
        prop_assert!(matches!(device.boot(), Ok(BootOutcome::Run { .. })), "the release does not boot");
    }
}
