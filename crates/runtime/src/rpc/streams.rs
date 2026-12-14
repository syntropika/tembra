//! One pull grants one frame on a checked whole-result byte stream.
use super::*;
use crate::portable::ByteStream;
use futures::{StreamExt, future::poll_fn, task::AtomicWaker};
use std::task::Poll;

pub(super) const CHUNK_TAG: u8 = 0xff;
pub(super) const HEADER: usize = 9;
pub(super) const MAX_CHUNK: usize = 65_536;

/// Limit one credit to one bounded transport frame.
pub(super) fn capacity(frame: usize) -> usize {
    frame.min(MAX_CHUNK).saturating_sub(HEADER)
}

#[derive(Default)]
pub(super) struct Credit {
    pub(super) open: Cell<bool>,
    bytes: Cell<usize>,
    waker: AtomicWaker,
}

impl Inner {
    /// Reserve a stream before entering its producer, including pending result publication.
    pub(super) fn reserve_stream(&self, id: u64) -> Result<Rc<Credit>> {
        let mut streams = self.streams.borrow_mut();
        if streams.len() >= self.options.max_streams {
            return Err(Error::new(Code::Exhausted, "streams", "open stream limit"));
        }
        let credit = Rc::new(Credit::default());
        streams.insert(id, credit.clone());
        Ok(credit)
    }

    /// Apply one receiver grant independently of the ordinary request window.
    pub(super) fn pull(&self, payload: Value) -> Result<()> {
        let id = payload
            .get("id")
            .and_then(Value::as_u64)
            .filter(|id| *id > 0 && *id <= MAX_ID)
            .ok_or_else(|| invalid("invalid stream id"))?;
        let bytes = payload
            .get("bytes")
            .and_then(positive)
            .filter(|bytes| *bytes <= capacity(self.send_limit()))
            .ok_or_else(|| invalid("invalid stream credit"))?;
        let credit = self.streams.borrow().get(&id).cloned();
        if let Some(credit) = credit {
            if !credit.open.get() || credit.bytes.get() != 0 {
                return Err(invalid(
                    "stream already has credit or has not been published",
                ));
            }
            credit.bytes.set(bytes);
            credit.waker.wake();
        }
        Ok(())
    }

    /// Pump at most one frame per grant and settle through the portable stream owner.
    pub(super) async fn transfer(
        &self,
        id: u64,
        mut stream: ByteStream,
        credit: &Credit,
        context: &Context,
    ) -> Result<()> {
        let signal = context.signal();
        let sending = async {
            let mut chunk = Vec::new();
            let mut offset = 0;
            let mut settled = false;
            loop {
                let bytes = poll_fn(|cx| {
                    if !settled && let Poll::Ready(result) = stream.poll_settled(cx) {
                        result?;
                        // A successful producer can still have unread bytes in either buffer.
                        settled = true;
                    }
                    credit.waker.register(cx.waker());
                    let bytes = credit.bytes.get();
                    if bytes == 0 {
                        Poll::Pending
                    } else {
                        Poll::Ready(Ok(bytes))
                    }
                })
                .await?;
                while offset == chunk.len() {
                    let Some(next) = stream.next().await else {
                        return Ok(());
                    };
                    chunk = next?;
                    if chunk.len() > MAX_CHUNK {
                        return Err(Error::new(
                            Code::Exhausted,
                            "stream_chunk",
                            "producer chunk exceeds 64 KiB",
                        ));
                    }
                    offset = 0;
                    if chunk.is_empty() {
                        yield_turn().await;
                    }
                }
                let end = offset + bytes.min(chunk.len() - offset);
                let mut frame = Vec::with_capacity(HEADER + end - offset);
                frame.push(CHUNK_TAG);
                frame.extend_from_slice(&id.to_le_bytes());
                frame.extend_from_slice(&chunk[offset..end]);
                offset = end;
                if let Err(error) = self
                    .write(FrameKind::Ordinary, frame, || credit.bytes.set(0))
                    .await
                {
                    self.close(Some(error.clone()));
                    return Err(error);
                }
                // A reentrant grant still lets other ready work run before the next frame.
                yield_turn().await;
            }
        };
        let outcome = {
            let sending = sending.fuse();
            let cancelled = signal.cancelled().fuse();
            futures::pin_mut!(sending, cancelled);
            futures::select_biased! {
                () = cancelled => signal.check(),
                result = sending => result,
            }
        };
        let settled = stream.close().await;
        outcome.and(settled)
    }

    /// End the stream after returning its slot and preserving the producer's typed error.
    pub(super) async fn stream_end(&self, id: u64, result: Result<()>) -> Result<()> {
        let frame = |error: Option<Error>| {
            let mut payload = json!({"id": id});
            if let Some(error) = error {
                payload["error"] = json!({"code": error.code.as_str(), "reason": error.reason, "message": error.message});
            }
            self.encode(&json!({"event": "stream-end", "payload": payload}))
        };
        let terminal = frame(result.err()).or_else(|_| frame(Some(size_error())))?;
        self.write(FrameKind::Control, terminal, || {
            self.streams.borrow_mut().remove(&id);
        })
        .await
    }
}

/// Give ready requests and notifications an executor turn between chunks.
async fn yield_turn() {
    let mut yielded = false;
    poll_fn(|cx| {
        if std::mem::replace(&mut yielded, true) {
            return Poll::Ready(());
        }
        cx.waker().wake_by_ref();
        Poll::Pending
    })
    .await;
}
