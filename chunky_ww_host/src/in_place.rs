//! An update in one slot (`Profile::InPlace`, BOOT-6): the application reboots into the updater, which writes the new
//! image over the old one and starts it.
//!
//! 1. The application answers: `reboot(Updater)`, then the host finds the same device again ([`Reconnect`]). A device
//!    that is in its updater already (a power cut, no valid application) starts at step 2.
//! 2. The host sends a plan it kept, when it has one. The updater answers `begin` with the ERASE to go on from, out of
//!    its progress record: one round trip, whatever the size of the image.
//! 3. Without a kept plan, or when the updater has no record of it, the host reads the manifest and plans again. The
//!    slot is source and target, so the plan has no COPY and erases every block before it writes it.
//! 4. `finish` checks the image, `reboot(App)` starts it, and the host waits until the application answers with the new
//!    version. Only then the kept plan is dropped.
//!
//! A link lost on the way is connected again, and the update goes on with the plan at hand. Attempts that bring no
//! step more are counted ([`field@Options::max_lost`]), so a slow link that works now and then gets there.
//!
//! Two plans to one image can share a header, and then the updater takes a kept plan for the one of its record. It
//! notices at the first step that does not fit, or when the image does not verify; the host then reads the manifest.

use std::cell::Cell;
use std::time::Duration;

use chunky_server::{MemStore, Plan, PlanStats, Release, plan};
use tokio::time::Instant;
use wire_weaver_client::{CallError, DynClient};
use ww_dfu::{BootState, BootTarget, Error, NodeInfoOwned, Role};

use crate::push::{Counts, Start, Stopped};
use crate::update::{Event, Node, Options, Reconnect, Report, UpdateError, check_image};

/// Between two looks at a device that answers, but not yet as what the host waits for.
const POLL: Duration = Duration::from_millis(200);

/// A node and the connection it is reached over, dropped together before the host connects again.
struct Board {
    node: Node,
    /// Keeps the connection open.
    _device: DynClient,
}

/// Updates a device of one slot to `image` (sealed for the node) and starts it. See the [module docs](self).
///
/// `node` is the device as it answers now, its application or its updater, over `device`. An error after the device
/// went into its updater is [`UpdateError::Waiting`]: a new call with the same image goes on from there.
pub async fn flash_in_place(
    node: Node,
    device: DynClient,
    reconnect: &mut impl Reconnect,
    image: &[u8],
    options: &Options,
    progress: &mut dyn FnMut(Event<'_>),
) -> Result<Report, UpdateError> {
    let version = check_image(image, &node.info, &node.geometry)?.version;
    let mut update = Update::new(image, &node, options)?;
    let board = Board { node, _device: device };
    let board = into_updater(board, reconnect, progress).await.map_err(|e| match e {
        // nothing answers since the reset: the updater is what runs
        UpdateError::Reconnect(_) => waiting(e),
        e => e,
    })?;
    let (mut board, stats) = update.run(board, reconnect, progress).await.map_err(waiting)?;

    progress(Event::Starting);
    board.node.reboot(BootTarget::App).await.map_err(waiting)?;
    let runs = |node: &NodeInfoOwned| node.role == Role::App && node.app.map(|app| app.version.0) == Some(version);
    let board = reopen(
        board,
        reconnect,
        BootTarget::App,
        "the application with the new version",
        runs,
    )
    .await?;
    progress(Event::Back(&board.node.info));
    if let Some(plans) = &options.plans {
        plans.forget(image);
    }
    Ok(Report {
        node: board.node.info,
        stats,
        plans: update.plans,
        counts: update.counts,
    })
}

fn waiting(e: UpdateError) -> UpdateError {
    UpdateError::Waiting(Box::new(e))
}

/// The device in its updater: as it is, or after a reboot when its application answers.
async fn into_updater(
    mut board: Board,
    reconnect: &mut impl Reconnect,
    progress: &mut dyn FnMut(Event<'_>),
) -> Result<Board, UpdateError> {
    if board.node.info.role == Role::App {
        progress(Event::EnteringUpdater);
        board.node.reboot(BootTarget::Updater).await?;
        board = reopen(board, reconnect, BootTarget::Updater, "the bootloader", |node| {
            node.role != Role::App
        })
        .await?;
        progress(Event::Back(&board.node.info));
    }
    if !board.node.info.offers.stage {
        return Err(UpdateError::NoStage {
            profile: board.node.info.profile,
        });
    }
    Ok(board)
}

/// Connects to the device again, until it answers as `wanted`. The one that is about to reset may answer first.
async fn reopen(
    board: Board,
    reconnect: &mut impl Reconnect,
    into: BootTarget,
    what: &'static str,
    wanted: impl Fn(&NodeInfoOwned) -> bool,
) -> Result<Board, UpdateError> {
    let (geometry, timeouts) = (board.node.geometry, board.node.timeouts);
    drop(board);
    let deadline = Instant::now() + timeouts.reboot;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        let device = reconnect.reconnect(into, left).await.map_err(UpdateError::Reconnect)?;
        let error = match Node::open(&device, Some(geometry), Some(timeouts)).await {
            Ok(node) if wanted(&node.info) => return Ok(Board { node, _device: device }),
            Ok(node) => UpdateError::Timeout {
                what,
                waited: timeouts.reboot,
                state: node.info.boot_state,
            },
            Err(e) if e.is_link_lost() => e,
            Err(e) => return Err(e),
        };
        if Instant::now() >= deadline {
            return Err(error);
        }
        drop(device);
        tokio::time::sleep(POLL).await;
    }
}

/// One update, over as many connections as it takes.
struct Update<'a> {
    image: &'a [u8],
    options: &'a Options,
    release: Release,
    store: MemStore,
    /// The plan to go on with, and how: kept by an earlier process, or sent in part over a connection that was lost.
    kept: Option<(Plan, Start)>,
    /// How far the plan at hand got on the node, in units of [`Event::Sent`].
    sent: u64,
    /// Plans made.
    plans: u32,
    counts: Counts,
}

impl<'a> Update<'a> {
    fn new(image: &'a [u8], node: &Node, options: &'a Options) -> Result<Self, UpdateError> {
        let mut store = MemStore::default();
        let release = Release::add(image, &node.geometry, &mut store)?;
        let plans = options.plans.as_ref();
        Ok(Self {
            image,
            options,
            release,
            store,
            kept: plans
                .and_then(|plans| plans.load(image, &node.geometry))
                .map(|plan| (plan, Start::Kept)),
            sent: 0,
            plans: 0,
            counts: Counts::default(),
        })
    }

    /// Sends the image until the updater has it and checked it.
    async fn run(
        &mut self,
        mut board: Board,
        reconnect: &mut impl Reconnect,
        progress: &mut dyn FnMut(Event<'_>),
    ) -> Result<(Board, PlanStats), UpdateError> {
        let mut lost = 0;
        loop {
            let before = self.sent;
            match self.attempt(&mut board.node, progress).await {
                Ok(Some(stats)) => return Ok((board, stats)),
                // the plan did not fit what the slot holds: a new one
                Ok(None) => {}
                Err(e) if e.is_link_lost() || is_session_lost(&e) => {
                    lost = if self.sent > before { 1 } else { lost + 1 };
                    if lost > self.options.max_lost() {
                        return Err(e);
                    }
                    tracing::debug!("the link was lost: {e}");
                    progress(Event::LinkLost);
                    board = reopen(board, reconnect, BootTarget::Updater, "the device", |_| true).await?;
                    // a cut before the first erase leaves an application that starts
                    board = into_updater(board, reconnect, progress).await?;
                }
                Err(e) => return Err(e),
            }
        }
    }

    /// One session: the plan at hand or a new one, sent and checked. `None` when the node needs another plan.
    async fn attempt(
        &mut self,
        node: &mut Node,
        progress: &mut dyn FnMut(Event<'_>),
    ) -> Result<Option<PlanStats>, UpdateError> {
        let sending = node.sending(self.options).await?;
        let (plan, start) = match self.kept.take() {
            Some(kept) => kept,
            None => (self.plan(node, progress).await?, Start::Anew),
        };
        if plan.steps.is_empty() && node.info.boot_state == BootState::Confirmed {
            // the slot holds the image already: it was finished and never started
            return Ok(Some(plan.stats));
        }
        let furthest = Cell::new(self.sent);
        let mut tracked = |event: Event<'_>| {
            if let Event::Sent { done, .. } = event {
                furthest.set(furthest.get().max(done));
            }
            progress(event);
        };
        let sent = node
            .send_plan(&plan, start, &sending, &mut self.counts, &mut tracked)
            .await;
        self.sent = furthest.get();
        match sent {
            Ok(Ok(())) => {}
            Ok(Err(Stopped::NotKept)) => {
                self.forget();
                node.abort().await?;
                return Ok(None);
            }
            Ok(Err(Stopped::Replan(e))) => return self.replan(node, e, progress).await,
            // the plan of the updater's record is another one with the same header
            Ok(Err(Stopped::Device(e))) if start == Start::Kept && e != Error::NoSession => {
                return self.replan(node, e, progress).await;
            }
            Ok(Err(stopped)) => return Err(self.keep(plan, start, stopped.into())),
            Err(e) => return Err(self.keep(plan, start, e)),
        }
        self.finish(node, plan, start, sending.max_lost, progress).await
    }

    /// Every step is in: the node checks the image.
    async fn finish(
        &mut self,
        node: &mut Node,
        plan: Plan,
        start: Start,
        max_lost: u32,
        progress: &mut dyn FnMut(Event<'_>),
    ) -> Result<Option<PlanStats>, UpdateError> {
        progress(Event::Verifying);
        match node.finish(max_lost).await {
            Ok(BootState::Confirmed) => Ok(Some(plan.stats)),
            Ok(state) => Err(UpdateError::Timeout {
                what: "the check of the image",
                waited: Duration::ZERO,
                state,
            }),
            Err(CallError::Device(e @ Error::VerifyFailed)) => self.replan(node, e, progress).await,
            Err(e) => Err(self.keep(plan, start, UpdateError::call("Stage::finish")(e))),
        }
    }

    /// Reads what the slot holds and plans, bounded by [`field@Options::max_replans`]. The plan is kept before it is sent.
    async fn plan(&mut self, node: &mut Node, progress: &mut dyn FnMut(Event<'_>)) -> Result<Plan, UpdateError> {
        if self.plans > self.options.max_replans() {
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
        self.sent = 0;
        progress(Event::Planned {
            stats: &plan.stats,
            steps: plan.steps.len() as u32,
            attempt: self.plans,
        });
        if let Some(plans) = &self.options.plans
            && let Err(e) = plans.keep(self.image, &plan)
        {
            // the update needs no file: only a new process after a cut reads the manifest again
            tracing::warn!("the plan is not kept: {e}");
        }
        Ok(plan)
    }

    /// The node refused with `e` what does not fit the slot: this plan is of no use any more.
    async fn replan(
        &mut self,
        node: &mut Node,
        e: Error,
        progress: &mut dyn FnMut(Event<'_>),
    ) -> Result<Option<PlanStats>, UpdateError> {
        progress(Event::Replanning(e));
        self.forget();
        node.abort().await?;
        Ok(None)
    }

    fn forget(&self) {
        if let Some(plans) = &self.options.plans {
            plans.forget(self.image);
        }
    }

    /// `e` ended the session of `plan`, which the next one goes on with.
    ///
    /// A new plan of which the node has nothing starts again. One that went in part goes on by the node's record only:
    /// without it the manifest is shorter than all the chunks once more.
    fn keep(&mut self, plan: Plan, start: Start, e: UpdateError) -> UpdateError {
        let start = if self.sent == 0 { start } else { Start::Kept };
        self.kept = Some((plan, start));
        e
    }
}

/// The device reset under a link that did not notice, or lacks the end of a stream: a new session goes on.
fn is_session_lost(e: &UpdateError) -> bool {
    matches!(
        e,
        UpdateError::Refused {
            error: Error::NoSession | Error::Incomplete,
            ..
        }
    )
}
