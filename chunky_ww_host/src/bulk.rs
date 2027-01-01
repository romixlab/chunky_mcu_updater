//! Sending a plan as one stream (`ww_dfu::StageBulk`, scenario `2C-APP-BULK`): the header with `begin_bulk`, the
//! body in segments of `max_piece` on the `plan` credit sink, which keeps the device's receive buffer full and
//! resends what the link lost. The node acknowledges on `plan_ack` only at the end, on a gap and when it refuses.
//!
//! A link that stalls or drops past the sink's own resends (a cut, a reconnect) ends the sink's session; the host
//! then calls `begin_bulk` with the same header again, which resumes the node's session at the step in flight
//! (`Session::resume_byte`), and streams from there.

use std::time::Duration;

use wire_weaver::prelude::MaxLen;
use wire_weaver_client::{CallError, CreditConfig, Error as ClientError, Sink, Stream};
use ww_dfu::{AckEvery, BulkStatus, Error, PlanAck, PlanSegmentOwned, Session, Target};
use ww_si::{Bytes, Index};

use crate::client::{Stage, StageBulk};
use crate::push::{Counts, Start, Stopped};
use crate::timing::Timeouts;
use crate::update::Event;

/// How long the host waits for the node's last `plan_ack` after the sink is flushed, before it asks `finish`.
const LAST_ACK: Duration = Duration::from_millis(500);

/// Where a bulk session went.
enum Sent {
    /// Every byte is in and the node took them all (or its `plan_ack` was lost: `finish` tells).
    Done,
    /// The link failed under the stream: begin again, the node resumes.
    Again,
}

/// Streams `body` (the plan after its `header`) to the node, resuming after a lost link up to `max_lost` times.
/// `progress` hears how far the node has the body ([`Event::Sent`], in bytes) and the step a resumed session goes
/// on from. With [`Start::Kept`], or once segments were sent, nothing more is sent to a node that has no record of the
/// plan.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn push_bulk(
    bulk: &StageBulk,
    stage: &Stage,
    header: &[u8],
    body: &[u8],
    mut start: Start,
    max_piece: usize,
    timeouts: &Timeouts,
    max_lost: u32,
    counts: &mut Counts,
    progress: &mut dyn FnMut(Event<'_>),
) -> Result<(), Stopped> {
    let all = body.len() as u64;
    let header = MaxLen::new(header.to_vec()).map_err(|_| Stopped::Device(Error::BadHeader))?;
    let total = u32::try_from(body.len()).map_err(|_| Stopped::Device(Error::OutOfRange))?;
    let max_piece = max_piece.clamp(1, usize::from(ww_dfu::MAX_PIECE_LEN.get()));
    let mut lost = 0;
    let calls = counts.calls;
    loop {
        let session = begin(bulk, stage, &header, total, timeouts, &mut lost, max_lost).await?;
        if start == Start::Kept && !session.resumed {
            return Err(Stopped::NotKept);
        }
        if session.resumed {
            progress(Event::Resumed {
                from: session.resume_step.get(),
            });
        }
        let from = session.resume_byte.get();
        progress(Event::Sent {
            done: from as u64,
            total: all,
        });
        match stream(bulk, body, from, max_piece, timeouts, counts, progress).await {
            Ok(Sent::Done) => return Ok(()),
            Ok(Sent::Again) => {}
            Err(e) => return Err(e),
        }
        // a node that took segments and has no session any more has reset: its flash is not what the plan began on
        if counts.calls > calls {
            start = Start::Kept;
        }
        lost += 1;
        counts.resends += 1;
        if lost > max_lost {
            return Err(Stopped::Lost(lost));
        }
        tracing::debug!("bulk stream from {from} broke off, beginning again");
    }
}

/// `begin_bulk`, through a lost reply (the same header resumes) and a session of another plan (aborted).
async fn begin(
    bulk: &StageBulk,
    stage: &Stage,
    header: &MaxLen<Vec<u8>, { ww_dfu::MAX_HEADER_LEN.get() as usize }>,
    total: u32,
    timeouts: &Timeouts,
    lost: &mut u32,
    max_lost: u32,
) -> Result<Session, Stopped> {
    loop {
        // only at the end, on a gap and on a refusal: the credit sink says how far the node is
        let reply = bulk
            .begin_bulk(Target::Live, header.clone(), Bytes::new(total), AckEvery::from(None))
            .with_timeout(timeouts.call)
            .call()
            .await;
        match reply {
            Ok(session) => return Ok(session),
            // a session of another plan is open (a host that stopped half way): this one replaces it
            Err(CallError::Device(Error::Busy)) => {
                stage
                    .abort()
                    .with_timeout(timeouts.call)
                    .call()
                    .await
                    .map_err(Stopped::Client)?;
            }
            Err(CallError::Client(ClientError::Timeout)) if *lost < max_lost => *lost += 1,
            Err(CallError::Client(ClientError::Timeout)) => return Err(Stopped::Lost(*lost + 1)),
            Err(e) => return Err(stopped(e)),
        }
    }
}

/// One session of the `plan` sink: `body` from `from` to its end, then the node's last `plan_ack`.
async fn stream(
    bulk: &StageBulk,
    body: &[u8],
    from: u32,
    max_piece: usize,
    timeouts: &Timeouts,
    counts: &mut Counts,
    progress: &mut dyn FnMut(Event<'_>),
) -> Result<Sent, Stopped> {
    let Ok(mut acks) = bulk.plan_ack().with_timeout(timeouts.call).call().await else {
        return Ok(Sent::Again);
    };
    let Ok(mut sink) = bulk.plan().await else {
        return Ok(Sent::Again);
    };
    sink.set_credit_config(CreditConfig {
        query_interval: timeouts.call / 4,
        // a segment may complete an ERASE step: the node takes nothing meanwhile
        stall_timeout: Some(timeouts.call + timeouts.erase),
    });
    if sink.open().await.is_err() {
        return Ok(Sent::Again);
    }
    // segment ends, by the sink's position: what the node accepted, in bytes of the body
    let mut ends = Vec::new();
    let mut offset = from as usize;
    while offset < body.len() {
        if let Some(ack) = take_ack(&mut acks)
            && let Some(sent) = decide(ack, offset as u32)?
        {
            return Ok(sent);
        }
        let end = (offset + max_piece).min(body.len());
        let segment = PlanSegmentOwned {
            offset: Index::new(offset as u32),
            data: MaxLen::new(body[offset..end].to_vec()).map_err(|_| Stopped::Device(Error::PieceTooBig))?,
        };
        if sink.send_owned(segment).await.is_err() {
            return Ok(Sent::Again);
        }
        counts.calls += 1;
        ends.push(end as u32);
        offset = end;
        report(&sink, &ends, from, body.len(), progress);
    }
    if sink.flush().await.is_err() {
        return Ok(Sent::Again);
    }
    report(&sink, &ends, from, body.len(), progress);
    let last = tokio::time::timeout(LAST_ACK, async {
        loop {
            match acks.recv().await {
                Ok(ack) if matches!(ack.status, BulkStatus::Complete | BulkStatus::Failed(_)) => break Some(ack),
                Ok(_) => {}
                Err(_) => break None,
            }
        }
    })
    .await;
    _ = sink.close().await;
    match last {
        Ok(Some(ack)) => Ok(decide(ack, body.len() as u32)?.unwrap_or(Sent::Done)),
        // the ack was lost: `finish` answers whatever the node made of the stream
        _ => Ok(Sent::Done),
    }
}

/// What a `plan_ack` means for the host, None to go on.
fn decide(ack: PlanAck, at: u32) -> Result<Option<Sent>, Stopped> {
    match ack.status {
        BulkStatus::Receiving => Ok(None),
        BulkStatus::Complete => Ok(Some(Sent::Done)),
        // the node is elsewhere than the sink (a session it lost): begin again from where it is
        BulkStatus::Gap => {
            tracing::debug!("node at {} while the host sent {at}", ack.have.get());
            Ok(Some(Sent::Again))
        }
        BulkStatus::Failed(e @ (Error::Custom(chunky_ww::CUSTOM_NOT_BLANK) | Error::SourceMismatch | Error::Ecc)) => {
            Err(Stopped::Replan(e))
        }
        // the session went with a reset: begin again
        BulkStatus::Failed(Error::NoSession) => Ok(Some(Sent::Again)),
        BulkStatus::Failed(e) => Err(Stopped::Device(e)),
    }
}

fn take_ack(acks: &mut Stream<PlanAck>) -> Option<PlanAck> {
    let mut decisive = None;
    while let Ok(Some(ack)) = acks.try_recv() {
        if ack.status != BulkStatus::Receiving {
            return Some(ack);
        }
        decisive = Some(ack);
    }
    decisive
}

/// Tells `progress` how far into the body of `total` bytes the node accepted segments.
fn report(sink: &Sink<PlanSegmentOwned>, ends: &[u32], from: u32, total: usize, progress: &mut dyn FnMut(Event<'_>)) {
    if let Some((accepted, _)) = sink.credit_progress() {
        let at = match accepted as usize {
            0 => from,
            n => ends.get(n - 1).copied().unwrap_or(from),
        };
        progress(Event::Sent {
            done: at as u64,
            total: total as u64,
        });
    }
}

fn stopped(e: CallError<Error>) -> Stopped {
    match e {
        CallError::Device(e) => Stopped::Device(e),
        CallError::Common(e) => Stopped::Common(e),
        CallError::Unimplemented { .. } => Stopped::Unimplemented,
        CallError::Client(e) => Stopped::Client(e),
    }
}
