//! chunky on WireWeaver, host side: updates a device that serves `ww_dfu` with `chunky_ww` (A/B applied live:
//! scenario `2C-APP-STEP`, one step per call, or `2C-APP-BULK`, the plan in one stream, [`bulk`]; one slot applied live:
//! `1L-UPD-STEP` and `1L-UPD-BULK`, [`in_place`]).
//!
//! [`flash`] does a whole update: [`Node::open`] reads `UpdateNode::node` and finds the layout, [`Node::stage`]
//! reads the manifest over `Inventory::chunks`, plans with `chunky_server`, sends the steps with up to
//! `StageLimits::in_flight` outstanding, or the body as one stream when [`Delivery`] says so (by default: the node
//! offers `StageBulk` and a round trip takes [`BULK_RTT`] or more), and has the node verify and stage the image; [`reboot_into_trial`] reboots
//! into the trial and reconnects ([`Reconnect`]: by serial number on USB); [`wait_confirmed`] waits for the
//! device's own confirm, or its revert. Each step is public for tools that want them one at a time; [`Event`]s
//! feed a progress bar.
//!
//! [`flash`] goes on when the device resets or the link is lost during the download: [`stage_two_slots`] is
//! [`Node::stage`] with a [`Reconnect`]. It offers the same plan again, or plans again when the device lost the session,
//! within [`field@Options::max_lost`] and [`field@Options::max_offline`].
//!
//! A device of one slot takes another way, [`flash_in_place`], which [`flash`] turns to by itself: the application
//! reboots into its updater, the updater writes the new image over the old one, and the host waits until the new
//! application answers. A [`PlanStore`] in [`Options::plans`] lets a new process go on where the last one stopped.
//!
//! What the host does when the node disagrees:
//! - a reply lost (a timeout): `Stage::progress` says where the node is, the host goes on from there; a step sent
//!   twice is harmless (the node checks it by its hash);
//! - `OutOfOrder(step)`: the host goes on from that step;
//! - `HashMismatch`: the chunk arrived damaged, all of it again;
//! - `Custom(CUSTOM_NOT_BLANK)`, `SourceMismatch`, `Ecc`: DFU or ACTIVE is not what the manifest said; the host
//!   aborts, reads the manifest again and plans again (bounded by [`Options::max_replans`]).
//!
//! Waiting times come from the layout ([`Timeouts::for_geometry`]): an ERASE step's timeout covers the part's
//! slowest erase of one block ([`max_erase_time`], seconds for an STM32H7 sector, during which a single bank part
//! does not answer), the reboot covers the bootloader's swap.
#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub mod bulk;
pub mod client;
pub mod in_place;
pub mod plan_store;
pub mod push;
pub mod timing;
mod transfer;
pub mod two_slots;
pub mod update;

pub use client::Dfu;
pub use in_place::flash_in_place;
pub use plan_store::PlanStore;
pub use timing::{Timeouts, max_erase_time};
pub use two_slots::stage_two_slots;
pub use update::{
    BULK_RTT, Delivery, Event, Node, Options, Reconnect, Report, SealFor, UpdateError, check_image, flash,
    preset_geometry, reboot_into_trial, scheme, seal_for_node, wait_confirmed,
};
pub use {chunky, chunky_server, ww_dfu};
