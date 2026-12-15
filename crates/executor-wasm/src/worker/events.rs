//! Credit for queued Store events, with independent authority and settlement capacity.
use super::{Event, Failed};
use crate::ingress::{IngressEvent, IngressField, IngressResponseFrame};
use async_channel::{RecvError, SendError, TryRecvError, TrySendError};
use std::sync::Arc;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

const COMPLETION_TOO_LARGE: &str = "callback completion exceeds the Store event budget";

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
    permits: Arc<Semaphore>,
}

impl Credit {
    /// Tokio takes a u32 permit count and may have a lower platform limit.
    fn new(bytes: usize) -> Self {
        let bytes = bytes.min(Semaphore::MAX_PERMITS).min(u32::MAX as usize) as u32;
        Self {
            bytes,
            permits: Arc::new(Semaphore::new(bytes as usize)),
        }
    }

    /// Include envelope storage so empty events spend credit too.
    fn charge(&self, event: &Event) -> Option<u32> {
        let bytes = size_of::<Queued>().saturating_add(event.payload_bytes());
        u32::try_from(bytes)
            .ok()
            .filter(|bytes| *bytes <= self.bytes)
    }
}

impl EventBudget {
    /// Allow two maximum packets of ordinary payload to overlap while the driver drains.
    /// Each reserve carries a full packet independently of ordinary traffic.
    pub(crate) fn new(packet_bytes: usize) -> Self {
        let packet = packet_bytes.saturating_add(size_of::<Queued>());
        Self {
            ordinary: Credit::new(packet.saturating_add(packet)),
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
            ordinary: Credit::new(slots * size_of::<Queued>()),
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
    pub(crate) fn try_send(&self, event: Event) -> Result<(), TrySendError<Event>> {
        let credit = &self.budget.ordinary;
        let Some(bytes) = credit.charge(&event) else {
            return Err(TrySendError::Full(event));
        };
        let Ok(permit) = credit.permits.clone().try_acquire_many_owned(bytes) else {
            return Err(TrySendError::Full(event));
        };
        self.send
            .try_send(Queued(event, permit))
            .map_err(|error| TrySendError::Closed(error.into_inner().0))
    }

    /// Wait for ordinary credit or, for completion, the finalization reserve.
    pub(crate) async fn send(&self, event: Event) -> Result<(), SendError<Event>> {
        if matches!(event, Event::Done(_)) {
            let credit = &self.budget.finalization;
            let completion = if credit.charge(&event).is_some() {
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
    pub(crate) async fn send_authority(&self, event: Event) -> Result<(), SendError<Event>> {
        self.send_on(event, &self.budget.authority).await
    }

    /// Release guest-owned claims before publishing settlement.
    pub(crate) async fn send_finalization(&self, event: Event) -> Result<(), SendError<Event>> {
        self.send_on(event, &self.budget.finalization).await
    }

    /// Wait without retaining a permit after the exchange closes.
    async fn send_on(&self, event: Event, credit: &Credit) -> Result<(), SendError<Event>> {
        let Some(bytes) = credit.charge(&event) else {
            return Err(SendError(event));
        };
        let permit = tokio::select! {
            () = self.send.closed() => return Err(SendError(event)),
            permit = credit.permits.clone().acquire_many_owned(bytes) => permit,
        };
        let Ok(permit) = permit else {
            return Err(SendError(event));
        };
        self.send
            .try_send(Queued(event, permit))
            .map_err(|error| SendError(error.into_inner().0))
    }

    /// Publish terminal settlement after the Store's Tokio runtime has shut down.
    pub(crate) fn send_blocking(&self, event: Event) -> Result<(), SendError<Event>> {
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
    fn full_ordinary_credit_leaves_authority_and_settlement_available() {
        let budget = EventBudget::slots(1);
        let (first, ordinary) = budget.channel();
        let (second, control) = budget.channel();
        first
            .try_send(Event::Ingress(IngressEvent::RequestPull))
            .unwrap();
        assert!(matches!(
            second.try_send(Event::Ingress(IngressEvent::RequestPull)),
            Err(TrySendError::Full(_))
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
