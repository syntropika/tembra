//! A remote stream grants one chunk on demand and cancels through its call ID.
use super::*;
use crate::rpc::streams::{HEADER, capacity};
use std::{
    pin::Pin,
    rc::Weak,
    task::{Context, Poll},
};

pub(super) struct StreamState {
    ended: Cell<bool>,
    granted: Cell<bool>,
    next: RefCell<Option<Vec<u8>>>,
    terminal: RefCell<Option<Error>>,
    waker: AtomicWaker,
}

impl StreamState {
    /// Preserve a received chunk followed by its terminal outcome.
    pub fn finish(&self, error: Option<Error>) {
        self.ended.set(true);
        *self.terminal.borrow_mut() = error;
        self.waker.wake();
    }
}

/// The linear result of a checked RPC byte stream call. Dropping it stops remote production.
pub struct RemoteByteStream {
    id: u64,
    bytes: usize,
    peer: Weak<Peer>,
    state: Rc<StreamState>,
}

impl futures::Stream for RemoteByteStream {
    type Item = Result<Vec<u8>>;

    /// Grant one frame and deliver its bytes, a typed producer error or EOF.
    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let state = &self.state;
        state.waker.register(cx.waker());
        if !state.ended.get()
            && state.next.borrow().is_none()
            && !state.granted.replace(true)
            && let Some(peer) = self.peer.upgrade()
        {
            let _ = peer.control(json!({"op":"pull","payload":{"id":self.id,"bytes":self.bytes}}));
        }
        if let Some(item) = state.next.borrow_mut().take() {
            return Poll::Ready(Some(Ok(item)));
        }
        if state.ended.get() {
            return Poll::Ready(state.terminal.borrow_mut().take().map(Err));
        }
        Poll::Pending
    }
}

impl Drop for RemoteByteStream {
    /// Cancel a live stream without keeping its owning connection alive.
    fn drop(&mut self) {
        if let Some(peer) = self.peer.upgrade() {
            // Keep the reservation until the server confirms the producer has settled.
            peer.streams.borrow_mut().remove(&self.id);
            if !self.state.ended.get() && peer.check().is_ok() {
                let _ = peer.control(json!({"op":"cancel","payload":{"id":self.id}}));
            }
        }
    }
}

impl Peer {
    /// Register the validated result before returning the ordinary request slot.
    pub(super) fn open_stream(self: &Rc<Self>, id: u64, head: &Value) -> Result<RemoteByteStream> {
        let bytes = capacity(self.frame.get());
        if head.as_object().is_none_or(|head| head.len() != 1)
            || head["stream"].as_u64() != Some(id)
            || bytes == 0
        {
            return Err(invalid("invalid byte stream result"));
        }
        let state = Rc::new(StreamState {
            ended: Cell::new(false),
            granted: Cell::new(false),
            next: RefCell::new(None),
            terminal: RefCell::new(None),
            waker: AtomicWaker::new(),
        });
        self.streams.borrow_mut().insert(id, Rc::downgrade(&state));
        Ok(RemoteByteStream {
            id,
            bytes,
            peer: Rc::downgrade(self),
            state,
        })
    }

    /// Consume one grant before scheduling the caller's next poll.
    pub(super) fn receive_chunk(&self, frame: &[u8]) -> Result<()> {
        if !self.ready.get()
            || frame.len() <= HEADER
            || frame.len() - HEADER > capacity(self.frame.get())
        {
            return Err(invalid("invalid stream chunk size"));
        }
        let id = u64::from_le_bytes(frame[1..HEADER].try_into().expect("checked chunk header"));
        if id == 0 || id > MAX_ID {
            return Err(invalid("invalid stream id"));
        }
        self.check_stream_order(id)?;
        let stream = self.streams.borrow().get(&id).and_then(Weak::upgrade);
        if let Some(stream) = stream {
            if !stream.granted.replace(false) {
                return Err(invalid("unsolicited stream chunk"));
            }
            *stream.next.borrow_mut() = Some(frame[HEADER..].to_vec());
            stream.waker.wake();
        }
        Ok(())
    }

    /// Deliver a typed producer failure or close a successfully exhausted stream.
    pub(super) fn receive_end(&self, payload: &Value) -> Result<()> {
        let id = wire_id(&payload["id"])?;
        self.check_stream_order(id)?;
        let error = payload.get("error").map(wire_error).transpose()?;
        let stream = self
            .streams
            .borrow_mut()
            .remove(&id)
            .and_then(|stream| stream.upgrade());
        let released = self.ordinary.borrow_mut().finish_stream(id);
        if let Some(stream) = stream {
            stream.finish(error);
        }
        if released {
            self.drain(false);
        }
        Ok(())
    }

    /// Reject a stream frame before its reply while allowing races with stream cancellation.
    fn check_stream_order(&self, id: u64) -> Result<()> {
        if self.ordinary.borrow().contains(id) || self.releases.borrow().contains(id) {
            return Err(invalid("stream frame preceded its initial result"));
        }
        Ok(())
    }
}
