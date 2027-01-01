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
//! A link lost on the way is connected again, and the update goes on with the plan at hand, as with two slots
//! ([`crate::two_slots`]). Attempts that bring no step more are counted ([`field@Options::max_lost`]), so a slow link
//! that works now and then gets there.
//!
//! Two plans to one image can share a header, and then the updater takes a kept plan for the one of its record. It
//! notices at the first step that does not fit, or when the image does not verify; the host then reads the manifest.

use tokio::time::Instant;
use wire_weaver_client::DynClient;
use ww_dfu::{BootTarget, NodeInfoOwned, Role};

use crate::transfer::{Board, POLL, Transfer, reopen};
use crate::update::{Event, Node, Options, Reconnect, Report, UpdateError, check_image};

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
    let mut transfer = Transfer::new(image, &node, options)?;
    let board = Board { node, device };
    let board = into_updater(board, reconnect, progress).await.map_err(|e| match e {
        // nothing answers since the reset: the updater is what runs
        UpdateError::Reconnect(_) => waiting(e),
        e => e,
    })?;
    let mut board = transfer.run(board, reconnect, progress).await.map_err(waiting)?;

    progress(Event::Starting);
    board.node.reboot(BootTarget::App).await.map_err(waiting)?;
    let runs = |node: &NodeInfoOwned| node.role == Role::App && node.app.map(|app| app.version.0) == Some(version);
    let layout = board.close();
    let board = reopen(
        layout,
        reconnect,
        BootTarget::App,
        "the application with the new version",
        layout.timeouts.reboot,
        runs,
    )
    .await?;
    progress(Event::Back(&board.node.info));
    transfer.forget();
    Ok(transfer.report(board.node.info))
}

fn waiting(e: UpdateError) -> UpdateError {
    UpdateError::Waiting(Box::new(e))
}

/// The device in its updater: as it is, or after a reboot when its application answers. A power cut before the updater
/// runs takes the request with it: the application answers again and is asked again.
pub(crate) async fn into_updater(
    mut board: Board,
    reconnect: &mut impl Reconnect,
    progress: &mut dyn FnMut(Event<'_>),
) -> Result<Board, UpdateError> {
    if board.node.info.role == Role::App {
        progress(Event::EnteringUpdater);
        let limit = board.node.timeouts.reboot;
        let deadline = Instant::now() + limit;
        while board.node.info.role == Role::App {
            board.node.reboot(BootTarget::Updater).await?;
            let layout = board.close();
            let left = deadline.saturating_duration_since(Instant::now());
            board = reopen(layout, reconnect, BootTarget::Updater, "the bootloader", left, |_| true).await?;
            if board.node.info.role != Role::App {
                break;
            }
            if Instant::now() >= deadline {
                return Err(UpdateError::Timeout {
                    what: "the bootloader",
                    waited: limit,
                    state: board.node.info.boot_state,
                });
            }
            tokio::time::sleep(POLL).await;
        }
        progress(Event::Back(&board.node.info));
    }
    if !board.node.info.offers.stage {
        return Err(UpdateError::NoStage {
            profile: board.node.info.profile,
        });
    }
    Ok(board)
}
