//! Staging an image in the second slot (`Profile::AB`) through resets and lost links. The application that runs receives
//! the image, so whatever goes wrong before the image is staged, the device still runs its old one.
//!
//! A reset ends the session, which lives in the device's RAM, but not what is in its flash: the host connects again and
//! offers the same plan header. A device that lost the session is planned for again, from its manifest.
//!
//! The device may have gone on while nobody listened, when it was lost after `Stage::finish`. So the host first looks at
//! what it runs and holds: the image may be staged, on trial, confirmed or reverted already.

use wire_weaver_client::DynClient;
use ww_dfu::{BootState, Slot};

use crate::transfer::{Back, Board, Transfer, is_link_or_session_lost};
use crate::update::{Event, Node, Options, Reconnect, Report, UpdateError};

/// Puts `image` (sealed, as long as ACTIVE) into the second slot and stages it, as [`Node::stage`] does, and goes on
/// over a new connection when the link is lost or the device resets.
///
/// Returns the device as it is then, over the connection it is reached at. `boot_state` is `Staged`, except when the
/// device reset by itself after it staged the image: then it is `Trial` or `Confirmed` with the new image, or `Reverted`
/// with the old one.
///
/// A device that does not come back, or whose link is lost too often, is [`UpdateError::StillOld`], or
/// [`UpdateError::MayBeStaged`] when it was lost while it checked the image.
pub async fn stage_two_slots(
    node: Node,
    device: DynClient,
    reconnect: &mut impl Reconnect,
    image: &[u8],
    options: &Options,
    progress: &mut dyn FnMut(Event<'_>),
) -> Result<(Node, DynClient, Report), UpdateError> {
    node.check_two_slots(image)?;
    let mut transfer = Transfer::new(image, &node, options)?;
    let board = match transfer.run(Board { node, device }, reconnect, progress).await {
        Ok(board) => board,
        Err(e) if is_link_or_session_lost(&e) || matches!(e, UpdateError::Reconnect(_)) => {
            return Err(if transfer.finishing {
                UpdateError::MayBeStaged(Box::new(e))
            } else {
                UpdateError::StillOld(Box::new(e))
            });
        }
        Err(e) => return Err(e),
    };
    let info = &board.node.info;
    progress(if info.boot_state == BootState::Staged {
        Event::Staged
    } else {
        Event::Back(info)
    });
    let report = transfer.report(info.clone());
    Ok((board.node, board.device, report))
}

/// What a device that was lost during `transfer` needs now. One that runs or holds an image that is neither the old nor
/// the new one is [`UpdateError::OtherImage`]: somebody else updates it.
pub(crate) async fn look(mut board: Board, transfer: &Transfer<'_>) -> Result<Back, UpdateError> {
    let info = board.node.info.clone();
    let before = &transfer.before;
    let version = info.app.map(|app| app.version.0);
    let other = UpdateError::OtherImage {
        version,
        state: info.boot_state,
    };
    if info.boot_state == BootState::Staged {
        return if holds(&mut board.node, Slot::Inactive, transfer).await? {
            Ok(Back::Ended(board))
        } else {
            Err(other)
        };
    }
    // the version alone does not tell: a release may be built twice under one number
    if version == Some(transfer.release.info().version) && holds(&mut board.node, Slot::Active, transfer).await? {
        return Ok(Back::Ended(board));
    }
    if info.app != before.app {
        return Err(other);
    }
    let reverted = info.boot_state == BootState::Reverted && before.boot_state != BootState::Reverted;
    if transfer.finishing && reverted {
        return Ok(Back::Ended(board));
    }
    Ok(Back::GoesOn(board))
}

/// True when `slot` holds the image of `transfer`, chunk by chunk.
async fn holds(node: &mut Node, slot: Slot, transfer: &Transfer<'_>) -> Result<bool, UpdateError> {
    Ok(node.read_slot(slot, &mut |_| {}).await? == transfer.release.chunks)
}
