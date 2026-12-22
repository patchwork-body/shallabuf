use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Utf8Bytes;

/// The receiving end of an [`super::outbox::Outbox`].
#[derive(Debug)]
pub(super) struct Inbox {
    rx: mpsc::Receiver<Utf8Bytes>,

    /// The message that ended the last batch, sent first in the next WebSocket message.
    carry: Option<Utf8Bytes>,

    /// The largest WebSocket message a batch fills.
    max_message_bytes: usize,
}

impl Inbox {
    /// Batches what `rx` receives into WebSocket messages of at most `max_message_bytes`.
    pub(super) const fn new(rx: mpsc::Receiver<Utf8Bytes>, max_message_bytes: usize) -> Self {
        Self {
            rx,
            carry: None,
            max_message_bytes,
        }
    }

    /// The next WebSocket message to send, FIFO:
    /// the next queued message, together with whichever queued after it are already waiting.
    /// A lone message is sent as it is, a JSON object;
    /// several share a JSON array that never exceeds `max_message_bytes`.
    ///
    /// Cancel-safe:
    /// the one wait is for the first message,
    /// and the batch is built after it without waiting.
    pub(super) async fn next_frame(&mut self) -> Option<Utf8Bytes> {
        let carried_message = match self.carry.take() {
            Some(msg) => msg,
            None => self.rx.recv().await?,
        };

        let Ok(mut next_message) = self.rx.try_recv() else {
            // most often nothing else is waiting
            return Some(carried_message);
        };

        let mut batch = format!("[{}", carried_message.as_str());
        let mut batch_size = 1;

        loop {
            // batch + `,` + next_message + `]`
            let batched_message_size = batch.len() + 1 + next_message.len() + 1;

            if batched_message_size > self.max_message_bytes {
                // carry next_message to the next batch
                self.carry = Some(next_message);
                break;
            }

            batch.push(',');
            batch.push_str(next_message.as_str());
            batch_size += 1;

            let Ok(waiting) = self.rx.try_recv() else {
                break;
            };

            next_message = waiting;
        }

        if batch_size == 1 {
            return Some(carried_message);
        }

        batch.push(']');

        Some(Utf8Bytes::from(batch))
    }
}

/// Single messages, one at a time, for tests of what an outbox queues.
#[cfg(test)]
impl Inbox {
    pub(super) async fn recv(&mut self) -> Option<Utf8Bytes> {
        self.rx.recv().await
    }

    pub(super) fn try_recv(&mut self) -> Result<Utf8Bytes, mpsc::error::TryRecvError> {
        self.rx.try_recv()
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use futures_util::FutureExt;

    use crate::server::outbox::channel;

    const MAX_MESSAGE_BYTES: usize = 64;

    #[tokio::test]
    async fn lone_message_goes_out_bare() {
        let (outbox, mut inbox) = channel(4, MAX_MESSAGE_BYTES, Duration::from_mins(1));
        outbox.try_send_serialized(r#"{"n":0}"#.into()).unwrap();

        assert_eq!(inbox.next_frame().await.unwrap().as_str(), r#"{"n":0}"#);
    }

    #[tokio::test]
    async fn queued_messages_share_array_in_order() {
        let (outbox, mut inbox) = channel(4, MAX_MESSAGE_BYTES, Duration::from_mins(1));

        for n in 0..3 {
            outbox
                .try_send_serialized(format!(r#"{{"n":{n}}}"#).into())
                .unwrap();
        }

        assert_eq!(
            inbox.next_frame().await.unwrap().as_str(),
            r#"[{"n":0},{"n":1},{"n":2}]"#
        );
        assert!(inbox.rx.is_empty());
        assert!(inbox.carry.is_none());
    }

    #[tokio::test]
    async fn batch_stays_within_message_limit() {
        // `["aaa","bbb"]` takes 13 bytes: one more message can't join it
        let (outbox, mut inbox) = channel(4, 13, Duration::from_mins(1));

        for text in [r#""aaa""#, r#""bbb""#, r#""ccc""#] {
            outbox.try_send_serialized(text.into()).unwrap();
        }

        assert_eq!(
            inbox.next_frame().await.unwrap().as_str(),
            r#"["aaa","bbb"]"#
        );
        assert_eq!(inbox.next_frame().await.unwrap().as_str(), r#""ccc""#);
    }

    #[tokio::test]
    async fn message_at_limit_goes_out_alone() {
        let at_limit = format!(r#""{}""#, "x".repeat(MAX_MESSAGE_BYTES - 2));
        let (outbox, mut inbox) = channel(4, MAX_MESSAGE_BYTES, Duration::from_mins(1));
        outbox.try_send_serialized(at_limit.clone().into()).unwrap();
        outbox.try_send_serialized("0".into()).unwrap();

        assert_eq!(inbox.next_frame().await.unwrap().as_str(), at_limit);
        assert_eq!(inbox.next_frame().await.unwrap().as_str(), "0");
    }

    #[tokio::test]
    async fn cancelled_next_frame_loses_nothing() {
        let (outbox, mut inbox) = channel(4, MAX_MESSAGE_BYTES, Duration::from_mins(1));

        // waiting on an empty outbox, then dropped, as `select!` drops it when a ping goes first
        assert!(inbox.next_frame().now_or_never().is_none());

        outbox.try_send_serialized("0".into()).unwrap();
        outbox.try_send_serialized("1".into()).unwrap();

        assert_eq!(inbox.next_frame().await.unwrap().as_str(), "[0,1]");
    }

    #[tokio::test]
    async fn next_frame_ends_once_every_outbox_is_gone() {
        let (outbox, mut inbox) = channel(4, MAX_MESSAGE_BYTES, Duration::from_mins(1));
        drop(outbox);

        assert!(inbox.next_frame().await.is_none());
    }
}
