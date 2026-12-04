//! A plan body that arrives as a byte stream (SPEC §5.3; bulk delivery, SPEC §10): [`StepStream`] frames it into
//! steps and runs each one on an [`Applier`], so a stream gets exactly the checks of an encoded plan.
//!
//! The stream is untrusted like every plan, and so is how it is cut into pieces. The framer holds one step at most,
//! in a buffer of [`StepStream::buf_len`] bytes: the step's head first, which gives the step's length, then a
//! WRITE's data. A step is refused from its head, before a byte of its data is buffered, when it is a WRITE whose
//! count is not one chunk, when the plan has no step left, or when it runs past the body length of the header.
//! Bytes past the body never reach the framer: the receiver bounds a stream by the header's body length.

use embedded_storage::nor_flash::{NorFlash, ReadNorFlash};

use crate::apply::{Applier, ApplyError};
use crate::ecc::EccError;
use crate::geometry::FlashGeometry;
use crate::plan::MAX_STEP_HEAD_LEN;

/// Frames a plan body that arrives in pieces of any size and runs its steps. See the [module docs](self).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StepStream {
    /// Bytes of the step in flight in the buffer.
    held: usize,
    /// Length of the step in flight, once its head is in.
    step_len: Option<usize>,
}

impl StepStream {
    /// A stream at a step boundary.
    pub const fn new() -> Self {
        Self {
            held: 0,
            step_len: None,
        }
    }

    /// Bytes of buffer [`push`](Self::push) needs for `geometry`: the longest step, a WRITE of one chunk.
    pub const fn buf_len(geometry: &FlashGeometry) -> usize {
        MAX_STEP_HEAD_LEN + geometry.chunk as usize
    }

    /// Bytes of the step in flight received so far: the stream is at `applier.body_done() + held()`.
    pub fn held(&self) -> u32 {
        self.held as u32
    }

    /// Drops the step in flight: the stream goes on from the step boundary, `applier.body_done()` (a resume, SPEC
    /// §9.2: the step in flight is sent again from its first byte).
    pub fn clear(&mut self) {
        *self = Self::new();
    }

    /// Takes the next `bytes` of the body and runs every step they complete. `step` is the framer's buffer, at
    /// least [`buf_len`](Self::buf_len) bytes, kept from call to call; `buf` is the engine's scratch of one chunk.
    ///
    /// An error stops the plan: the stream is then in no defined state and is [`clear`](Self::clear)ed before it is
    /// used again. Steps that ran stay run.
    pub fn push<A, D>(
        &mut self,
        applier: &mut Applier<'_>,
        bytes: &[u8],
        step: &mut [u8],
        active: &mut A,
        dfu: &mut D,
        buf: &mut [u8],
    ) -> Result<(), ApplyError>
    where
        A: ReadNorFlash,
        A::Error: EccError,
        D: NorFlash,
        D::Error: EccError,
    {
        let mut rest = bytes;
        while !rest.is_empty() {
            let len = match self.step_len {
                Some(len) => len,
                None => {
                    // The head byte by byte: a step's length is known only from its op and head, and a byte after
                    // the head is either data or the next step.
                    let (&byte, tail) = rest.split_first().ok_or(ApplyError::BadData)?;
                    rest = tail;
                    *step.get_mut(self.held).ok_or(ApplyError::BadData)? = byte;
                    self.held += 1;
                    let head = step.get(..self.held).ok_or(ApplyError::BadData)?;
                    let Some(len) = applier.step_len(head)? else {
                        continue;
                    };
                    if applier.steps_left() == 0 {
                        return Err(ApplyError::TooManySteps);
                    }
                    if len as u64 > applier.body_left() as u64 {
                        return Err(ApplyError::BodyLength);
                    }
                    self.step_len = Some(len);
                    len
                }
            };
            let take = (len - self.held).min(rest.len());
            let (now, tail) = rest.split_at(take);
            rest = tail;
            step.get_mut(self.held..self.held + take)
                .ok_or(ApplyError::BadData)?
                .copy_from_slice(now);
            self.held += take;
            if self.held == len {
                self.clear();
                let encoded = step.get(..len).ok_or(ApplyError::BadData)?;
                applier.step(encoded, active, dfu, buf)?;
            }
        }
        Ok(())
    }
}
