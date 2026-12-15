//! Validate carrier lanes and wait for output without blocking the host executor.
use super::*;
use futures::{
    channel::oneshot,
    future::{LocalBoxFuture, Shared, poll_fn},
    task::AtomicWaker,
};
use std::task::Poll;

/// The transport capacity a validated RPC frame uses.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FrameKind {
    Ordinary,
    Control,
}

/// Classify a complete client frame against the effective frame limit.
///
/// The embedding validates transport-native pings separately. The connection checks
/// negotiation, request history, stream state and authority when it receives the frame.
pub fn classify_request(bytes: &[u8], max_frame: usize) -> Result<FrameKind> {
    Ok(Request::decode(bytes, max_frame)?.1)
}

/// Wait for a carrier to accept a frame. A zero length probes ordinary admission.
pub(super) type Wait = Rc<dyn Fn(FrameKind, usize) -> LocalBoxFuture<'static, Result<()>>>;

pub(super) struct Output {
    pub(super) wait: Option<Wait>,
    pub(super) send: Rc<dyn Fn(FrameKind, Vec<u8>) -> Result<()>>,
    pub(super) stopped: Shared<oneshot::Receiver<()>>,
    stop: Cell<Option<oneshot::Sender<()>>>,
    ordinary_writes: Cell<usize>,
    admission: AtomicWaker,
}

impl Output {
    /// Create an output path whose outstanding capacity waits end on close.
    pub(super) fn new(
        wait: Option<Wait>,
        send: impl Fn(FrameKind, Vec<u8>) -> Result<()> + 'static,
    ) -> Self {
        let (stop, stopped) = oneshot::channel();
        Self {
            wait,
            send: Rc::new(send),
            stopped: stopped.shared(),
            stop: Cell::new(Some(stop)),
            ordinary_writes: Cell::new(0),
            admission: AtomicWaker::new(),
        }
    }

    /// Wake writers and admission tasks blocked on an attachment.
    pub(super) fn close(&self) {
        drop(self.stop.take());
    }
}

struct OrdinaryWrite<'a>(&'a Output);

impl Drop for OrdinaryWrite<'_> {
    /// Wake admission after the last ready frame finishes waiting or is cancelled.
    fn drop(&mut self) {
        let output = self.0;
        let remaining = output.ordinary_writes.get() - 1;
        output.ordinary_writes.set(remaining);
        if remaining == 0 {
            output.admission.wake();
        }
    }
}

impl Request {
    /// Decode and validate the shape of a complete incoming frame before choosing a lane.
    pub(super) fn decode(bytes: &[u8], limit: usize) -> Result<(Self, FrameKind)> {
        if bytes.len() > limit {
            return Err(size_error());
        }
        let request: Self = serde_json::from_slice(bytes).map_err(invalid)?;
        let kind = match request.op {
            Op::Hello => {
                if request.payload.get("version").and_then(Value::as_u64) != Some(VERSION) {
                    return Err(invalid("unsupported RPC protocol version"));
                }
                if request.payload.get("maxFrame").and_then(positive).is_none() {
                    return Err(invalid("invalid peer frame limit"));
                }
                FrameKind::Control
            }
            Op::Cancel | Op::Accept | Op::Pull => {
                identifier(
                    request.payload.get("id").and_then(Value::as_u64),
                    "invalid control id",
                )?;
                if matches!(request.op, Op::Pull)
                    && request
                        .payload
                        .get("bytes")
                        .and_then(positive)
                        .is_none_or(|bytes| bytes > streams::capacity(limit))
                {
                    return Err(invalid("invalid stream credit"));
                }
                FrameKind::Control
            }
            Op::Release => {
                identifier(
                    request.payload.get("reference").and_then(Value::as_u64),
                    "invalid release reference",
                )?;
                if let Some(resource) = request.payload.get("resource") {
                    let descriptor = resources::Resource::deserialize(resource).map_err(invalid)?;
                    identifier(Some(descriptor.reference), "invalid release descriptor")?;
                }
                FrameKind::Control
            }
            _ => FrameKind::Ordinary,
        };
        if matches!(request.op, Op::Hello | Op::Cancel | Op::Accept | Op::Pull) {
            if request.id.is_some() {
                return Err(invalid("unexpected request id on control frame"));
            }
        } else {
            identifier(request.id, "invalid request id")?;
        }
        Ok((request, kind))
    }
}

/// Validate IDs against the common wire integer range.
fn identifier(value: Option<u64>, message: &str) -> Result<u64> {
    value
        .filter(|id| *id > 0 && *id <= MAX_ID)
        .ok_or_else(|| invalid(message))
}

/// Reject explicit null IDs while allowing one-way controls to omit the field.
pub(super) fn present_id<'de, D: serde::Deserializer<'de>>(
    value: D,
) -> std::result::Result<Option<u64>, D::Error> {
    u64::deserialize(value).map(Some)
}

impl Inner {
    /// Give ready writes priority when their exact byte requirements fill the carrier.
    pub(super) async fn wait_admission(&self) -> Result<()> {
        loop {
            poll_fn(|cx| {
                self.output.admission.register(cx.waker());
                if self.output.ordinary_writes.get() == 0 {
                    Poll::Ready(())
                } else {
                    Poll::Pending
                }
            })
            .await;
            self.wait_output(FrameKind::Ordinary, 0).await?;
            if self.output.ordinary_writes.get() == 0 {
                return Ok(());
            }
        }
    }

    /// Wait for the selected lane and stop waiting when the connection closes.
    pub(super) async fn wait_output(&self, kind: FrameKind, bytes: usize) -> Result<()> {
        if !self.closed.get() {
            let Some(wait) = &self.output.wait else {
                return Ok(());
            };
            let ready = wait(kind, bytes).fuse();
            let closed = self.output.stopped.clone().fuse();
            futures::pin_mut!(ready, closed);
            futures::select_biased! {
                _ = closed => {},
                result = ready => {
                    if !self.closed.get() {
                        return result;
                    }
                },
            }
        }
        Err(Error::new(Code::Gone, "connection", "connection is closed"))
    }

    /// Publish an encoded frame after obtaining capacity for its validated kind.
    pub(super) async fn write(
        &self,
        kind: FrameKind,
        frame: Vec<u8>,
        before_send: impl FnOnce(),
    ) -> Result<()> {
        self.write_until(kind, frame, None, || {
            before_send();
            Ok(())
        })
        .await
    }

    /// Interrupt a stream's wait for header capacity while it is still opening.
    pub(super) async fn write_until(
        &self,
        kind: FrameKind,
        frame: Vec<u8>,
        opening: Option<&Context>,
        before_send: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        let _ordinary = (kind == FrameKind::Ordinary).then(|| {
            self.output
                .ordinary_writes
                .set(self.output.ordinary_writes.get() + 1);
            OrdinaryWrite(&self.output)
        });
        let capacity = self.wait_output(kind, frame.len());
        match opening {
            Some(context) => context.wait(capacity).await?,
            None => capacity.await?,
        }
        before_send()?;
        (self.output.send)(kind, frame)
    }

    /// Publish protocol control without occupying the ordinary output lane.
    pub(super) fn send_control(
        self: &Rc<Self>,
        frame: Vec<u8>,
        before_send: impl FnOnce(&Self) + 'static,
    ) -> Result<()> {
        if self.output.wait.is_none() {
            before_send(self);
            return (self.output.send)(FrameKind::Control, frame);
        }
        let state = self.clone();
        self.host.rpc_spawn(async move {
            if let Err(error) = state
                .write(FrameKind::Control, frame, || before_send(&state))
                .await
            {
                state.close(Some(error));
            }
            Ok(())
        })
    }
}
