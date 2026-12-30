use std::time::Duration;

use protocol::ServerMessage;
use tokio::{
    sync::mpsc::{self, error::TrySendError},
    time::timeout,
};
use tokio_tungstenite::tungstenite::Utf8Bytes;

use super::inbox::Inbox;

/// Creates a connection's outbox:
/// holding at most `capacity` messages of at most `max_message_bytes` each, with `wait` limit per send.
pub(super) fn channel(
    capacity: usize,
    max_message_bytes: usize,
    wait: Duration,
) -> (Outbox, Inbox) {
    let (tx, rx) = mpsc::channel(capacity);

    (
        Outbox {
            tx,
            max_message_bytes,
            wait,
        },
        Inbox::new(rx, max_message_bytes),
    )
}

/// Why a message didn't join the outbox.
#[derive(Debug, thiserror::Error)]
pub(super) enum PushError {
    #[error("the outbox has no room")]
    Full,

    #[error("the outbox had no room within its wait")]
    TimedOut,

    #[error("the connection has ended")]
    Closed,

    #[error("serializing a message")]
    Unserializable(#[source] serde_json::Error),

    #[error("the message is {size} bytes, over the limit of {max}")]
    TooLarge { size: usize, max: usize },
}

/// Where messages for one connection wait to be sent, FIFO.
/// It holds a bounded number of messages, each of a bounded size.
#[derive(Debug, Clone)]
pub(super) struct Outbox {
    tx: mpsc::Sender<Utf8Bytes>,

    /// The largest message it takes.
    max_message_bytes: usize,

    /// Bounds how long a single send can wait for a room.
    wait: Duration,
}

impl Outbox {
    /// Serializes `msg` and queues it, waiting for room up to the outbox's wait.
    ///
    /// # Errors
    ///
    /// Returns an error if:
    /// - `msg` can't be serialized;
    /// - `msg` is over the size limit;
    /// - the outbox has no room within its wait;
    /// - the connection has ended;
    pub(super) async fn send(&self, msg: &ServerMessage) -> Result<(), PushError> {
        self.send_serialized(serialize(msg)?).await
    }

    /// Serializes and queues `msgs` in order, waiting for room up to the outbox's wait for all of them.
    /// They may be more than the outbox holds: the writer makes room as the socket takes earlier ones.
    ///
    /// # Errors
    ///
    /// Returns an error if:
    /// - a message can't be serialized;
    /// - a message is over the size limit, before any of them is queued;
    /// - the outbox has no room for all of them within its wait;
    /// - the connection has ended;
    pub(super) async fn send_all(&self, msgs: &[ServerMessage]) -> Result<(), PushError> {
        let serialized = msgs.iter().map(serialize).collect::<Result<Vec<_>, _>>()?;

        self.send_all_serialized(serialized).await
    }

    /// Queues already serialized messages in order, waiting for room up to the outbox's wait for all of them.
    /// They may be more than the outbox holds: the writer makes room as the socket takes earlier ones.
    ///
    /// # Errors
    ///
    /// Returns an error if:
    /// - a message is over the size limit, before any of them is queued;
    /// - the outbox has no room for all of them within its wait;
    /// - the connection has ended;
    pub(super) async fn send_all_serialized(&self, msgs: Vec<Utf8Bytes>) -> Result<(), PushError> {
        let serialized = msgs
            .into_iter()
            .map(|msg| self.within_limit(msg))
            .collect::<Result<Vec<_>, _>>()?;

        timeout(self.wait, async {
            for msg in serialized {
                self.tx.send(msg).await.map_err(|_| PushError::Closed)?;
            }

            Ok(())
        })
        .await
        .map_err(|_| PushError::TimedOut)?
    }

    /// Queues an already serialized message, waiting for room up to the outbox's wait.
    ///
    /// # Errors
    ///
    /// Returns an error if:
    /// - `serialized` is over the size limit;
    /// - the outbox has no room within its wait;
    /// - the connection has ended;
    pub(super) async fn send_serialized(&self, serialized: Utf8Bytes) -> Result<(), PushError> {
        let serialized = self.within_limit(serialized)?;

        timeout(self.wait, self.tx.send(serialized))
            .await
            .map_err(|_| PushError::TimedOut)?
            .map_err(|_| PushError::Closed)
    }

    /// Queues an already serialized message if there's room, without waiting.
    ///
    /// # Errors
    ///
    /// Returns an error if:
    /// - `serialized` is over the size limit;
    /// - the outbox is full;
    /// - the connection has ended;
    pub(super) fn try_send_serialized(&self, serialized: Utf8Bytes) -> Result<(), PushError> {
        self.tx
            .try_send(self.within_limit(serialized)?)
            .map_err(|e| match e {
                TrySendError::Full(_) => PushError::Full,
                TrySendError::Closed(_) => PushError::Closed,
            })
    }

    /// The most messages the outbox holds.
    pub(super) fn max_capacity(&self) -> usize {
        self.tx.max_capacity()
    }

    /// `serialized`, if it's within the size limit.
    fn within_limit(&self, serialized: Utf8Bytes) -> Result<Utf8Bytes, PushError> {
        if serialized.len() > self.max_message_bytes {
            return Err(PushError::TooLarge {
                size: serialized.len(),
                max: self.max_message_bytes,
            });
        }

        Ok(serialized)
    }
}
fn serialize(msg: &ServerMessage) -> Result<Utf8Bytes, PushError> {
    serde_json::to_string(msg)
        .map(Utf8Bytes::from)
        .map_err(PushError::Unserializable)
}

/// How many messages are currently queued
#[cfg(test)]
impl Outbox {
    pub(super) fn queued(&self) -> usize {
        self.tx.max_capacity() - self.tx.capacity()
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use protocol::ServerMessage;

    use super::{PushError, channel};

    const MAX_MESSAGE_BYTES: usize = 64;

    #[test]
    fn try_send_fails_at_once_when_full() {
        let (outbox, _inbox) = channel(1, MAX_MESSAGE_BYTES, Duration::from_mins(1));

        assert!(outbox.try_send_serialized("a".into()).is_ok());
        assert!(matches!(
            outbox.try_send_serialized("b".into()),
            Err(PushError::Full)
        ));
    }

    #[tokio::test]
    async fn send_serializes_message() {
        let (outbox, mut inbox) = channel(1, MAX_MESSAGE_BYTES, Duration::from_mins(1));

        outbox.send(&ServerMessage::AuthSuccess).await.unwrap();

        assert_eq!(
            inbox.recv().await.unwrap().as_str(),
            serde_json::to_string(&ServerMessage::AuthSuccess).unwrap()
        );
    }

    #[tokio::test(start_paused = true)]
    async fn send_fails_once_its_wait_runs_out() {
        let (outbox, _inbox) = channel(1, MAX_MESSAGE_BYTES, Duration::from_millis(50));
        outbox.try_send_serialized("a".into()).unwrap();

        assert!(matches!(
            outbox.send_serialized("b".into()).await,
            Err(PushError::TimedOut)
        ));
    }

    #[tokio::test(start_paused = true)]
    async fn send_all_queues_more_than_outbox_holds_as_room_is_made() {
        let (outbox, mut inbox) = channel(1, MAX_MESSAGE_BYTES, Duration::from_mins(1));
        let msgs = [ServerMessage::AuthSuccess, ServerMessage::AuthPending];

        let reader = tokio::spawn(async move {
            let first = inbox.recv().await.unwrap();
            let second = inbox.recv().await.unwrap();

            (first, second)
        });

        outbox.send_all(&msgs).await.unwrap();

        let (first, second) = reader.await.unwrap();
        assert_eq!(
            (first.as_str(), second.as_str()),
            (
                serde_json::to_string(&msgs[0]).unwrap().as_str(),
                serde_json::to_string(&msgs[1]).unwrap().as_str()
            )
        );
    }

    #[tokio::test(start_paused = true)]
    async fn send_all_has_one_wait_for_all_messages() {
        let (outbox, mut inbox) = channel(1, MAX_MESSAGE_BYTES, Duration::from_millis(50));
        let msgs = [
            ServerMessage::AuthSuccess,
            ServerMessage::AuthPending,
            ServerMessage::AuthSuccess,
        ];

        // frees a slot every 30ms: each message fits its own wait, all three don't fit one
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_millis(30)).await;

                if inbox.recv().await.is_none() {
                    break;
                }
            }
        });

        assert!(matches!(
            outbox.send_all(&msgs).await,
            Err(PushError::TimedOut)
        ));
    }

    #[test]
    fn sending_to_ended_connection_fails() {
        let (outbox, inbox) = channel(1, MAX_MESSAGE_BYTES, Duration::from_mins(1));
        drop(inbox);

        assert!(matches!(
            outbox.try_send_serialized("a".into()),
            Err(PushError::Closed)
        ));
    }

    #[tokio::test]
    async fn message_over_size_limit_is_refused() {
        let (outbox, mut inbox) = channel(4, MAX_MESSAGE_BYTES, Duration::from_mins(1));
        let over = "x".repeat(MAX_MESSAGE_BYTES + 1);

        assert!(matches!(
            outbox.try_send_serialized(over.clone().into()),
            Err(PushError::TooLarge { .. })
        ));
        assert!(matches!(
            outbox.send_serialized(over.into()).await,
            Err(PushError::TooLarge { .. })
        ));
        assert!(inbox.try_recv().is_err());
    }

    #[tokio::test]
    async fn send_all_queues_nothing_when_one_message_is_over_size_limit() {
        let (outbox, mut inbox) = channel(4, MAX_MESSAGE_BYTES, Duration::from_mins(1));
        let msgs = [
            ServerMessage::AuthSuccess,
            ServerMessage::AuthError { code: 4000 },
            ServerMessage::Left {
                channel: "x".repeat(MAX_MESSAGE_BYTES),
            },
        ];

        assert!(matches!(
            outbox.send_all(&msgs).await,
            Err(PushError::TooLarge { .. })
        ));
        assert!(inbox.try_recv().is_err());
    }
}
