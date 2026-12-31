//! The feature `in-place-only`: a layout with one slot passes, one with two is refused.
#![cfg(feature = "in-place-only")]

use chunky::geometry::{BackendKind, Family, FlashGeometry, GeometryError, Region};

const PAGE: u32 = 2048;

const SLOT: Region = Region {
    offset: 2 * PAGE,
    len: 8 * PAGE,
};

const ONE_SLOT: FlashGeometry = FlashGeometry {
    family: Family::Stm32G0,
    backend: BackendKind::InPlace,
    chunk: PAGE,
    erase: PAGE,
    write: 8,
    state: Region { offset: 0, len: PAGE },
    floor: Region { offset: PAGE, len: 0 },
    active: SLOT,
    dfu: SLOT,
};

#[test]
fn one_slot_passes() {
    assert_eq!(ONE_SLOT.validate(), Ok(()));
    assert!(ONE_SLOT.in_place());
}

#[test]
fn two_slots_are_refused() {
    for backend in [BackendKind::Swap, BackendKind::Bank] {
        let layout = FlashGeometry { backend, ..ONE_SLOT };
        assert_eq!(layout.validate(), Err(GeometryError::TwoSlots));
    }
}
