//! Credit for queued Store events, with independent authority and settlement capacity.
use super::{Event, Failed};
use crate::ingress::{IngressEvent, IngressField, IngressResponseFrame};
use async_channel::{RecvError, TryRecvError};
use std::sync::Arc;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

const COMPLETION_TOO_LARGE: &str = "callback completion exceeds the Store event budget";

/// Why a Store event could not enter its lane.
pub(crate) enum EventSendError {
    Full(Event),
    Closed(Event),
    Size { bytes: usize },
}

impl std::fmt::Debug for EventSendError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Full(_) => formatter.write_str("Full"),
            Self::Closed(_) => formatter.write_str("Closed"),
            Self::Size { bytes } => formatter
                .debug_struct("Size")
                .field("bytes", bytes)
                .finish(),
        }
    }
}

struct Queued(Event, OwnedSemaphorePermit);

impl Queued {
    /// Return credit before passing the event to the driver.
    fn pop(self) -> Event {
        let Self(event, permit) = self;
        drop(permit);
        event
    }
}

/// All exchanges on a Store draw from the same three byte budgets.
#[derive(Clone)]
pub(crate) struct EventBudget {
    ordinary: Credit,
    authority: Credit,
    finalization: Credit,
}

#[derive(Clone)]
struct Credit {
    bytes: u32,
    max_bytes: usize,
    permits: Arc<Semaphore>,
}

impl Credit {
    /// Tokio takes a u32 permit count and may have a lower platform limit.
    fn new(bytes: usize) -> Self {
        let bytes = bytes.min(Semaphore::MAX_PERMITS).min(u32::MAX as usize) as u32;
        Self {
            bytes,
            max_bytes: bytes as usize,
            permits: Arc::new(Semaphore::new(bytes as usize)),
        }
    }

    /// Charge the envelope too, and let an oversized event occupy the lane alone.
    fn charge(&self, event: &Event) -> Result<u32, EventSendError> {
        let bytes = event.payload_bytes();
        let total = size_of::<Queued>().saturating_add(bytes);
        let limit = match event {
            Event::Ingress(_) => self
                .max_bytes
                .max(crate::Limits::default().packet_bytes + size_of::<Queued>()),
            _ => self.max_bytes,
        };
        if total > limit {
            return Err(EventSendError::Size { bytes });
        }
        Ok(total.min(self.bytes as usize) as u32)
    }
}

impl EventBudget {
    /// Two configured packets let a Store queue a dependency request alongside an HTTP event
    /// toward the host.
    /// Typed HTTP events can exceed the configured JSON packet size and use the lane alone,
    /// up to the larger of the configured and default packet limits. Each control reserve
    /// independently carries a full configured packet.
    pub(crate) fn new(packet_bytes: usize) -> Self {
        let packet = packet_bytes.saturating_add(size_of::<Queued>());
        Self {
            ordinary: Credit {
                max_bytes: packet,
                ..Credit::new(packet.saturating_mul(2))
            },
            authority: Credit::new(packet),
            finalization: Credit::new(packet.max(size_of::<Queued>() + COMPLETION_TOO_LARGE.len())),
        }
    }

    /// Open an ordered channel whose pending entries spend the shared Store credit.
    pub(crate) fn channel(&self) -> (EventSender, EventReceiver) {
        let (send, receive) = async_channel::unbounded();
        (
            EventSender {
                send,
                budget: self.clone(),
            },
            EventReceiver(receive),
        )
    }

    #[cfg(test)]
    pub(crate) fn slots(slots: usize) -> Self {
        Self {
            ordinary: Credit {
                max_bytes: crate::Limits::default().packet_bytes + size_of::<Queued>(),
                ..Credit::new(slots * size_of::<Queued>())
            },
            ..Self::new(crate::Limits::default().packet_bytes)
        }
    }
}

/// A producer for one exchange.
#[derive(Clone)]
pub(crate) struct EventSender {
    send: async_channel::Sender<Queued>,
    budget: EventBudget,
}

impl EventSender {
    /// Publish an ordinary event synchronously, with explicit insufficient-credit feedback.
    pub(crate) fn try_send(&self, event: Event) -> Result<(), EventSendError> {
        let credit = &self.budget.ordinary;
        let bytes = credit.charge(&event)?;
        let Ok(permit) = credit.permits.clone().try_acquire_many_owned(bytes) else {
            return Err(EventSendError::Full(event));
        };
        self.send
            .try_send(Queued(event, permit))
            .map_err(|error| EventSendError::Closed(error.into_inner().0))
    }

    /// Wait for ordinary credit or, for completion, the finalization reserve.
    pub(crate) async fn send(&self, event: Event) -> Result<(), EventSendError> {
        if matches!(event, Event::Done(_)) {
            let credit = &self.budget.finalization;
            let completion = if credit.charge(&event).is_ok() {
                event
            } else {
                Event::Done(Err(COMPLETION_TOO_LARGE.into()))
            };
            self.send_on(completion, credit).await
        } else {
            self.send_on(event, &self.budget.ordinary).await
        }
    }

    /// Let authority queries proceed during ordinary saturation.
    pub(crate) async fn send_authority(&self, event: Event) -> Result<(), EventSendError> {
        self.send_on(event, &self.budget.authority).await
    }

    /// Release guest-owned claims before publishing settlement.
    pub(crate) async fn send_finalization(&self, event: Event) -> Result<(), EventSendError> {
        self.send_on(event, &self.budget.finalization).await
    }

    /// Wait without retaining a permit after the exchange closes.
    async fn send_on(&self, event: Event, credit: &Credit) -> Result<(), EventSendError> {
        let bytes = credit.charge(&event)?;
        let permit = tokio::select! {
            () = self.send.closed() => return Err(EventSendError::Closed(event)),
            permit = credit.permits.clone().acquire_many_owned(bytes) => permit,
        };
        let Ok(permit) = permit else {
            return Err(EventSendError::Closed(event));
        };
        self.send
            .try_send(Queued(event, permit))
            .map_err(|error| EventSendError::Closed(error.into_inner().0))
    }

    /// Publish terminal settlement after the Store's Tokio runtime has shut down.
    pub(crate) fn send_blocking(&self, event: Event) -> Result<(), EventSendError> {
        futures::executor::block_on(self.send(event))
    }
}

/// Dequeue in publication order and return byte credit with each pop.
#[derive(Clone)]
pub(crate) struct EventReceiver(async_channel::Receiver<Queued>);

impl EventReceiver {
    /// Wait for the next event.
    pub(crate) async fn recv(&self) -> Result<Event, RecvError> {
        self.0.recv().await.map(Queued::pop)
    }

    /// Wait for the next event on a blocking adapter thread.
    pub(crate) fn recv_blocking(&self) -> Result<Event, RecvError> {
        self.0.recv_blocking().map(Queued::pop)
    }

    /// Take a buffered event without waiting.
    pub(crate) fn try_recv(&self) -> Result<Event, TryRecvError> {
        self.0.try_recv().map(Queued::pop)
    }

    /// Deny new publications while the owner drains any pending replies.
    pub(crate) fn close(&self) {
        self.0.close();
    }

    #[cfg(test)]
    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl Event {
    /// Charge the event's variable-length data alongside its inline storage.
    fn payload_bytes(&self) -> usize {
        fn fields_bytes(fields: &[IngressField]) -> usize {
            fields.iter().fold(size_of_val(fields), |total, field| {
                total
                    .saturating_add(field.name.len())
                    .saturating_add(field.value.len())
            })
        }
        match self {
            Self::Host { packet, .. } | Self::Stream { packet, .. } => packet.len(),
            Self::Arguments { packet, moves, .. } => packet.len().saturating_add(moves.bytes()),
            Self::Done(Ok(value) | Err(Failed::Text(value) | Failed::Host { text: value, .. })) => {
                value.len()
            }
            Self::Done(Err(Failed::Coded(error))) => {
                error.message.len().saturating_add(error.reason.len())
            }
            Self::Ingress(IngressEvent::Head(head)) => fields_bytes(&head.fields),
            Self::Ingress(IngressEvent::Response(IngressResponseFrame::Trailers(fields))) => {
                fields_bytes(fields)
            }
            Self::Ingress(
                IngressEvent::Response(IngressResponseFrame::Data(bytes))
                | IngressEvent::Refused(bytes),
            ) => bytes.len(),
            Self::Ingress(IngressEvent::Response(IngressResponseFrame::Error(message))) => {
                message.len()
            }
            Self::Ingress(
                IngressEvent::RequestPull | IngressEvent::Response(IngressResponseFrame::End),
            ) => 0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::sync::oneshot;

    #[test]
    fn a_transferred_handle_counts_toward_the_configured_packet_limit() {
        let packet = "{}".to_owned();
        let budget = EventBudget::new(packet.len());
        let (sender, receiver) = budget.channel();
        let dropped = Arc::default();
        let moves = super::super::arguments::Moves::new(vec![7], Arc::clone(&dropped));
        let (reply, _) = oneshot::channel();
        let bytes = packet.len() + moves.bytes();
        assert!(matches!(
            sender.try_send(Event::Arguments { packet, moves, reply, pipe: None }),
            Err(EventSendError::Size { bytes: actual }) if actual == bytes
        ));
        assert!(receiver.is_empty());
        assert_eq!(*dropped.lock().unwrap(), [7]);
    }

    #[test]
    fn large_http_events_wait_for_an_empty_lane_and_report_the_absolute_limit() {
        use crate::ingress::IngressResponseHead;
        let budget = EventBudget::new(8192);
        let (sender, receiver) = budget.channel();
        sender
            .try_send(Event::Ingress(IngressEvent::RequestPull))
            .unwrap();
        let head = |size| {
            Event::Ingress(IngressEvent::Head(IngressResponseHead {
                status: 200,
                fields: vec![IngressField {
                    name: "x-large".into(),
                    value: vec![b'x'; size],
                }],
            }))
        };
        futures::executor::block_on(async {
            let mut large = std::pin::pin!(sender.send(head(24 * 1024)));
            assert!(futures::poll!(&mut large).is_pending());
            assert!(matches!(
                receiver.try_recv(),
                Ok(Event::Ingress(IngressEvent::RequestPull))
            ));
            large.await.unwrap();
            assert!(matches!(
                sender.try_send(Event::Ingress(IngressEvent::RequestPull)),
                Err(EventSendError::Full(_))
            ));
            assert!(matches!(
                receiver.try_recv(),
                Ok(Event::Ingress(IngressEvent::Head(_)))
            ));
            assert!(matches!(
                sender
                    .send(head(crate::Limits::default().packet_bytes))
                    .await,
                Err(EventSendError::Size { .. })
            ));
            sender
                .try_send(Event::Ingress(IngressEvent::RequestPull))
                .unwrap();
        });
    }

    #[test]
    fn full_ordinary_credit_leaves_authority_and_settlement_available() {
        let budget = EventBudget::slots(1);
        let (first, ordinary) = budget.channel();
        let (second, control) = budget.channel();
        first
            .try_send(Event::Ingress(IngressEvent::RequestPull))
            .unwrap();
        assert!(matches!(
            second.try_send(Event::Ingress(IngressEvent::RequestPull)),
            Err(EventSendError::Full(_))
        ));
        futures::executor::block_on(async {
            let (reply, _receive) = oneshot::channel();
            second
                .send_authority(Event::Host {
                    id: super::super::request_id(),
                    packet: r#"{"operation":"context.check"}"#.into(),
                    asynchronous: false,
                    coded: false,
                    reply,
                })
                .await
                .unwrap();
            second.send(Event::Done(Ok("null".into()))).await.unwrap();
            assert!(matches!(control.try_recv(), Ok(Event::Host { .. })));
            assert!(matches!(control.try_recv(), Ok(Event::Done(Ok(_)))));
        });
        ordinary.try_recv().unwrap();
        second
            .try_send(Event::Ingress(IngressEvent::RequestPull))
            .unwrap();
    }
}
