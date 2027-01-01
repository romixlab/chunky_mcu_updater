//! One image sent to a device over as many connections as it takes, for one slot and for two: the plan at hand, how far
//! it got, and what happens when the link is lost.
//!
//! [`Transfer::attempt`] is one session over one connection. [`Transfer::run`] repeats it: on a lost link it drops the
//! connection, finds the same device again ([`Reconnect`]), looks at what it runs now and goes on. A device that still
//! has the session, or a progress record of it, takes the plan at hand from where it is. One that lost it is planned
//! for again: what it has in its flash is not sent twice.
//!
//! Two limits end it: [`field@Options::max_lost`] lost links in a row that left no less to send than before, and
//! [`field@Options::max_offline`], the time spent without the device in all.

use std::cell::Cell;
use std::time::Duration;

use chunky::geometry::FlashGeometry;
use chunky_server::{MemStore, Plan, PlanStats, Release, plan};
use tokio::time::Instant;
use wire_weaver_client::{CallError, DynClient};
use ww_dfu::{BootState, BootTarget, Error, NodeInfoOwned};

use crate::in_place::into_updater;
use crate::plan_store::PlanStore;
use crate::push::{Counts, Start, Stopped};
use crate::timing::Timeouts;
use crate::two_slots;
use crate::update::{Event, Node, Options, Reconnect, Report, UpdateError};

/// Between two looks at a device that answers, but not yet as what the host waits for.
pub(crate) const POLL: Duration = Duration::from_millis(200);

/// [`field@Options::max_offline`] of a device with two slots, when not given.
const OFFLINE_MAX: Duration = Duration::from_secs(10 * 60);

/// A node and the connection it is reached over.
pub(crate) struct Board {
    pub(crate) node: Node,
    /// Keeps the connection open.
    pub(crate) device: DynClient,
}

/// What the host keeps of a device between two connections.
#[derive(Clone, Copy)]
pub(crate) struct Layout {
    geometry: FlashGeometry,
    pub(crate) timeouts: Timeouts,
}

impl Board {
    fn layout(&self) -> Layout {
        Layout {
            geometry: self.node.geometry,
            timeouts: self.node.timeouts,
        }
    }

    /// Drops the connection, which the host does before it connects again.
    pub(crate) fn close(self) -> Layout {
        self.layout()
    }
}

/// Connects to the device again, until it answers as `wanted`, for `limit` at most. The one that is about to reset may
/// answer first.
pub(crate) async fn reopen(
    layout: Layout,
    reconnect: &mut impl Reconnect,
    into: BootTarget,
    what: &'static str,
    limit: Duration,
    wanted: impl Fn(&NodeInfoOwned) -> bool,
) -> Result<Board, UpdateError> {
    let deadline = Instant::now() + limit;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        let device = reconnect.reconnect(into, left).await.map_err(UpdateError::Reconnect)?;
        let error = match Node::open(&device, Some(layout.geometry), Some(layout.timeouts)).await {
            Ok(node) if wanted(&node.info) => return Ok(Board { node, device }),
            Ok(node) => UpdateError::Timeout {
                what,
                waited: limit,
                state: node.info.boot_state,
            },
            Err(e) if e.is_link_lost() => UpdateError::Reconnect(e.to_string()),
            Err(e) => return Err(e),
        };
        if Instant::now() >= deadline {
            return Err(error);
        }
        drop(device);
        tokio::time::sleep(POLL).await;
    }
}

/// What a device that answers again is good for.
pub(crate) enum Back {
    /// It waits for the rest of the image.
    GoesOn(Board),
    /// It needs nothing more: it has the image, or has tried it already. Two slots only.
    Ended(Board),
}

/// One image on its way to one device.
pub(crate) struct Transfer<'a> {
    image: &'a [u8],
    options: &'a Options,
    pub(crate) release: Release,
    store: MemStore,
    /// The device writes over its only slot, in its updater.
    in_place: bool,
    /// The node before the update.
    pub(crate) before: NodeInfoOwned,
    /// Where plans are kept on disk, in place only.
    plans_on_disk: Option<&'a PlanStore>,
    /// The plan to go on with, and how: kept by an earlier process, or sent in part over a connection that was lost.
    kept: Option<(Plan, Start)>,
    /// The node may have run steps of the plan at hand.
    touched: bool,
    /// The least that was ever left to send, in units of [`Event::Sent`].
    least_left: u64,
    /// `least_left` when the link was lost the last time.
    left_at_loss: u64,
    /// Lost links since the last one that left less to send than before.
    losses: u32,
    /// Time spent without the device so far, and its limit.
    offline: Duration,
    offline_max: Option<Duration>,
    /// Cost of the plan at hand.
    stats: PlanStats,
    /// Plans made.
    plans: u32,
    /// Of these, the ones a device of two slots needed because a reset took its session.
    plans_after_reset: u32,
    counts: Counts,
    /// The node was asked to check the image and its answer is not known.
    pub(crate) finishing: bool,
}

impl<'a> Transfer<'a> {
    pub(crate) fn new(image: &'a [u8], node: &Node, options: &'a Options) -> Result<Self, UpdateError> {
        let mut store = MemStore::default();
        let release = Release::add(image, &node.geometry, &mut store)?;
        let in_place = node.geometry.in_place();
        let plans_on_disk = options.plans.as_ref().filter(|_| in_place);
        Ok(Self {
            image,
            options,
            release,
            store,
            in_place,
            before: node.info.clone(),
            plans_on_disk,
            kept: plans_on_disk
                .and_then(|plans| plans.load(image, &node.geometry))
                .map(|plan| (plan, Start::Kept)),
            touched: false,
            least_left: u64::MAX,
            left_at_loss: u64::MAX,
            losses: 0,
            offline: Duration::ZERO,
            // a device in its updater has no application to go back to: no limit but the one asked for
            offline_max: options.max_offline.or((!in_place).then_some(OFFLINE_MAX)),
            stats: PlanStats::default(),
            plans: 0,
            plans_after_reset: 0,
            counts: Counts::default(),
            finishing: false,
        })
    }

    /// The report of this transfer, on a device that is now `node`.
    pub(crate) fn report(&self, node: NodeInfoOwned) -> Report {
        Report {
            node,
            stats: self.stats,
            plans: self.plans,
            counts: self.counts,
        }
    }

    /// Sends the image until the node has it and checked it, over as many connections as it takes.
    pub(crate) async fn run(
        &mut self,
        mut board: Board,
        reconnect: &mut impl Reconnect,
        progress: &mut dyn FnMut(Event<'_>),
    ) -> Result<Board, UpdateError> {
        loop {
            let mut cause = match self.attempt(&mut board.node, progress).await {
                Ok(true) => return Ok(board),
                // the plan did not fit what the flash holds: a new one
                Ok(false) => continue,
                Err(e) => e,
            };
            let layout = board.close();
            board = loop {
                self.count_loss(cause)?;
                progress(Event::LinkLost);
                let since = Instant::now();
                let back = self.come_back(layout, reconnect, progress).await;
                self.offline += since.elapsed();
                match back {
                    Ok(Back::GoesOn(board)) => break board,
                    Ok(Back::Ended(board)) => return Ok(board),
                    // lost again before the host knew what the device runs
                    Err(e) => cause = e,
                }
            };
        }
    }

    /// `cause` ended a connection. An error when that is no lost link, or when a limit is reached.
    fn count_loss(&mut self, cause: UpdateError) -> Result<(), UpdateError> {
        if !is_link_or_session_lost(&cause) {
            return Err(cause);
        }
        self.losses = if self.least_left < self.left_at_loss {
            1
        } else {
            self.losses + 1
        };
        self.left_at_loss = self.least_left;
        if self.losses > self.options.max_lost() || self.offline_left().is_zero() {
            return Err(cause);
        }
        tracing::debug!("the link was lost: {cause}");
        Ok(())
    }

    fn offline_left(&self) -> Duration {
        self.offline_max
            .map_or(Duration::MAX, |max| max.saturating_sub(self.offline))
    }

    /// Finds the device again and looks at what it is now.
    async fn come_back(
        &mut self,
        layout: Layout,
        reconnect: &mut impl Reconnect,
        progress: &mut dyn FnMut(Event<'_>),
    ) -> Result<Back, UpdateError> {
        let into = if self.in_place {
            BootTarget::Updater
        } else {
            BootTarget::App
        };
        let limit = layout.timeouts.reboot.min(self.offline_left());
        let board = reopen(layout, reconnect, into, "the device", limit, |_| true).await?;
        if self.in_place {
            // a cut before the first erase leaves an application that starts
            return into_updater(board, reconnect, progress).await.map(Back::GoesOn);
        }
        let back = two_slots::look(board, self).await?;
        if let Back::GoesOn(_) = back {
            self.finishing = false;
        }
        Ok(back)
    }

    /// One session: the plan at hand or a new one, sent and checked. False when the node needs another plan.
    pub(crate) async fn attempt(
        &mut self,
        node: &mut Node,
        progress: &mut dyn FnMut(Event<'_>),
    ) -> Result<bool, UpdateError> {
        let sending = node.sending(self.options).await?;
        let (plan, start) = match self.kept.take() {
            Some(kept) => kept,
            None => (self.plan(node, progress).await?, Start::Anew),
        };
        self.stats = plan.stats;
        if self.in_place && plan.steps.is_empty() && node.info.boot_state == BootState::Confirmed {
            // the slot holds the image already: it was finished and never started
            return Ok(true);
        }
        let calls = self.counts.calls;
        let least_left = Cell::new(self.least_left);
        let moved = Cell::new(false);
        let mut tracked = |event: Event<'_>| {
            if let Event::Sent { done, total } = event {
                least_left.set(least_left.get().min(total.saturating_sub(done)));
                moved.set(moved.get() || done > 0);
            }
            progress(event);
        };
        let sent = node
            .send_plan(&plan, start, &sending, &mut self.counts, &mut tracked)
            .await;
        self.least_left = least_left.get();
        // with two slots a step whose reply was lost counts too: a plan begun again would meet its chunk
        self.touched |= moved.get() || (!self.in_place && self.counts.calls > calls);
        match sent {
            Ok(Ok(())) => {}
            Ok(Err(Stopped::NotKept)) => {
                if !self.in_place && start == Start::Kept {
                    self.plans_after_reset += 1;
                }
                self.forget();
                node.abort().await?;
                return Ok(false);
            }
            Ok(Err(Stopped::Replan(e))) => return self.replan(node, e, progress).await,
            // the plan of the updater's record is another one with the same header
            Ok(Err(Stopped::Device(e))) if self.in_place && start == Start::Kept && e != Error::NoSession => {
                return self.replan(node, e, progress).await;
            }
            Ok(Err(stopped)) => return Err(self.keep(plan, start, stopped.into())),
            Err(e) => return Err(self.keep(plan, start, e)),
        }
        self.finish(node, plan, start, sending.max_lost, progress).await
    }

    /// Every step is in: the node checks the image, and with two slots stages it.
    async fn finish(
        &mut self,
        node: &mut Node,
        plan: Plan,
        start: Start,
        max_lost: u32,
        progress: &mut dyn FnMut(Event<'_>),
    ) -> Result<bool, UpdateError> {
        progress(Event::Verifying);
        let done = if self.in_place {
            BootState::Confirmed
        } else {
            BootState::Staged
        };
        self.finishing = true;
        let error = match node.finish(max_lost).await {
            Ok(state) if state == done && self.in_place => return Ok(true),
            Ok(state) if state == done => {
                // `finishing` stays: a link lost here leaves it open whether the device has reset into the image
                return match node.refresh().await {
                    Ok(_) => Ok(true),
                    Err(e) => Err(self.keep(plan, start, e)),
                };
            }
            Ok(state) => UpdateError::Timeout {
                what: "the check of the image",
                waited: Duration::ZERO,
                state,
            },
            Err(CallError::Device(e @ Error::VerifyFailed)) if self.in_place || self.may_replan() => {
                self.finishing = false;
                return self.replan(node, e, progress).await;
            }
            Err(e) => UpdateError::call("Stage::finish")(e),
        };
        Err(self.keep(plan, start, error))
    }

    fn may_replan(&self) -> bool {
        self.plans - self.plans_after_reset <= self.options.max_replans()
    }

    /// Reads what the flash holds and plans, bounded by [`field@Options::max_replans`]. In place the plan is kept on
    /// disk before it is sent.
    async fn plan(&mut self, node: &mut Node, progress: &mut dyn FnMut(Event<'_>)) -> Result<Plan, UpdateError> {
        if !self.may_replan() {
            return Err(UpdateError::Replans(self.plans));
        }
        let manifest = node.read_manifest(None, progress).await?;
        let plan = plan(
            &node.geometry,
            &manifest,
            &self.release,
            &self.store,
            &self.options.policy,
        )?;
        self.plans += 1;
        self.touched = false;
        if self.in_place {
            // the new plan erases the slot from its start: what is left is counted anew
            self.least_left = u64::MAX;
            self.left_at_loss = u64::MAX;
        }
        progress(Event::Planned {
            stats: &plan.stats,
            steps: plan.steps.len() as u32,
            attempt: self.plans,
        });
        if let Some(plans) = self.plans_on_disk
            && let Err(e) = plans.keep(self.image, &plan)
        {
            // the update needs no file: only a new process after a cut reads the manifest again
            tracing::warn!("the plan is not kept: {e}");
        }
        Ok(plan)
    }

    /// The node refused with `e` what does not fit its flash: this plan is of no use any more.
    async fn replan(
        &mut self,
        node: &mut Node,
        e: Error,
        progress: &mut dyn FnMut(Event<'_>),
    ) -> Result<bool, UpdateError> {
        progress(Event::Replanning(e));
        self.forget();
        node.abort().await?;
        Ok(false)
    }

    /// Drops the plan kept on disk.
    pub(crate) fn forget(&self) {
        if let Some(plans) = self.plans_on_disk {
            plans.forget(self.image);
        }
    }

    /// `e` ended the session of `plan`, which the next one goes on with.
    ///
    /// A new plan of which the node has nothing starts again. One that went in part goes on only where the node still
    /// knows it: without that the manifest is shorter than all the chunks once more.
    fn keep(&mut self, plan: Plan, start: Start, e: UpdateError) -> UpdateError {
        let start = if self.touched { Start::Kept } else { start };
        self.kept = Some((plan, start));
        e
    }
}

/// A connection ended that another one may go on from: the link was lost, or the device reset under a link that did not
/// notice, or lacks the end of a stream.
pub(crate) fn is_link_or_session_lost(e: &UpdateError) -> bool {
    e.is_link_lost()
        || matches!(
            e,
            UpdateError::Refused {
                error: Error::NoSession | Error::Incomplete,
                ..
            }
        )
}
