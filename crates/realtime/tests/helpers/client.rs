use futures_util::{SinkExt, StreamExt};
use protocol::{ClientMessage, ServerMessage};
use serde::Serialize;
use serde_json::{Value, value::RawValue};
use std::{collections::VecDeque, time::Duration};
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::Message;

use super::server::Client;

const REPLY_TIMEOUT: Duration = Duration::from_secs(5);

/// How long a client must hear nothing for a test to conclude nothing is coming.
const QUIET: Duration = Duration::from_millis(300);

/// A connection to the node, with a method for each request a client makes.
pub(crate) struct TestClient {
    ws: Client,

    /// The messages of a batch not read yet.
    pending: VecDeque<Message>,
}

impl TestClient {
    pub(crate) fn new(ws: Client) -> Self {
        Self {
            ws,
            pending: VecDeque::new(),
        }
    }

    /// Joins the channel `name`, waits for `joined`, and returns the channel's id.
    /// The channel's presences, if any, follow it unread.
    pub(crate) async fn join(&mut self, name: &str) -> String {
        self.send(to_message(&ClientMessage::Join {
            channel: name.to_owned(),
        }))
        .await;

        let reply = self.next().await;
        let id = reply
            .to_text()
            .ok()
            .and_then(|text| serde_json::from_str::<Value>(text).ok())
            .and_then(|joined| joined["as"].as_str().map(str::to_owned))
            .unwrap_or_else(|| panic!("expected `joined`, got {reply:?}"));

        assert_eq!(
            reply,
            to_message(&ServerMessage::Joined {
                channel: name.to_owned(),
                id: id.clone(),
            })
        );

        id
    }

    /// Reads the next `count` messages, each a `presence_arrived`, in the order they came:
    /// the snapshot that follows `joined`.
    pub(crate) async fn presences_arrived(&mut self, count: usize) -> Vec<Value> {
        let mut presences = Vec::with_capacity(count);

        for _ in 0..count {
            let msg = self.next().await;
            let arrived = msg
                .to_text()
                .ok()
                .and_then(|text| serde_json::from_str::<Value>(text).ok())
                .filter(|arrived| arrived["type"] == "presence_arrived")
                .unwrap_or_else(|| panic!("expected `presence_arrived`, got {msg:?}"));

            presences.push(arrived);
        }

        presences
    }

    /// Leaves `channel`, and waits for `left`.
    pub(crate) async fn leave(&mut self, channel: &str) {
        self.send(to_message(&ClientMessage::Leave {
            channel: channel.to_owned(),
        }))
        .await;

        assert_eq!(
            self.next().await,
            to_message(&ServerMessage::Left {
                channel: channel.to_owned(),
            })
        );
    }

    /// [`Self::set_presence_at`], at epoch 0.
    pub(crate) async fn set_presence(&mut self, channel: &str, payload: Value) {
        self.set_presence_at(channel, payload, 0).await;
    }

    /// Writes `payload`, a JSON object, as the connection's presence in `channel`, at `epoch`.
    /// The node answers only a refusal.
    pub(crate) async fn set_presence_at(&mut self, channel: &str, payload: Value, epoch: u32) {
        assert!(
            payload.is_object(),
            "a presence is a JSON object, got {payload}"
        );

        self.send(to_message(&ClientMessage::PresenceSet {
            channel: channel.to_owned(),
            payload: serde_json::value::to_raw_value(&payload).unwrap(),
            epoch,
        }))
        .await;
    }

    /// [`Self::patch_presence_at`], at epoch 0.
    pub(crate) async fn patch_presence(&mut self, channel: &str, payload: Value) {
        self.patch_presence_at(channel, payload, 0).await;
    }

    /// Merges `payload`, a JSON object, into the connection's presence in `channel`, at `epoch`.
    /// The node answers only a refusal.
    pub(crate) async fn patch_presence_at(&mut self, channel: &str, payload: Value, epoch: u32) {
        assert!(
            payload.is_object(),
            "a patch is a JSON object, got {payload}"
        );

        self.send(to_message(&ClientMessage::PresencePatch {
            channel: channel.to_owned(),
            payload: serde_json::value::to_raw_value(&payload).unwrap(),
            epoch,
        }))
        .await;
    }

    /// Closes the connection, and drops it.
    pub(crate) async fn close(mut self) {
        self.ws.close(None).await.unwrap();
    }

    /// Sends `msg` as it is, including messages the protocol doesn't define.
    pub(crate) async fn send(&mut self, msg: Message) {
        self.ws.send(msg).await.unwrap();
    }

    /// The next message from the node, read one at a time out of a batch.
    pub(crate) async fn next(&mut self) -> Message {
        if let Some(msg) = self.pending.pop_front() {
            return msg;
        }

        let frame = self.next_frame().await;

        // a batch is a JSON array of messages, each kept exactly as the node wrote it
        let Some(batch) = frame
            .to_text()
            .ok()
            .filter(|text| text.starts_with('['))
            .and_then(|text| serde_json::from_str::<Vec<Box<RawValue>>>(text).ok())
        else {
            return frame;
        };

        self.pending
            .extend(batch.iter().map(|msg| Message::text(msg.get().to_owned())));

        self.pending.pop_front().expect("an empty batch")
    }

    /// The next WebSocket message from the node, a batch as a whole.
    pub(crate) async fn next_frame(&mut self) -> Message {
        assert!(self.pending.is_empty(), "a batch is still being read");

        timeout(REPLY_TIMEOUT, self.ws.next())
            .await
            .expect("no message from the node")
            .expect("the connection closed")
            .unwrap()
    }

    /// Asserts the node drops the connection without a close frame.
    pub(crate) async fn assert_dropped(&mut self) {
        self.assert_dropped_skipping(false).await;
    }

    /// Asserts the node drops the connection without a close frame,
    /// whether or not the messages it queued before reach the client first.
    pub(crate) async fn assert_dropped_after_queued(&mut self) {
        self.assert_dropped_skipping(true).await;
    }

    async fn assert_dropped_skipping(&mut self, queued: bool) {
        let next = timeout(REPLY_TIMEOUT, async {
            loop {
                match self.ws.next().await {
                    Some(Ok(Message::Ping(_) | Message::Pong(_))) => {}
                    Some(Ok(Message::Text(_))) if queued => {}
                    other => break other,
                }
            }
        })
        .await
        .expect("the connection was never dropped");

        assert!(
            matches!(next, None | Some(Err(_))),
            "expected the connection to be dropped, got {next:?}"
        );
    }

    /// Asserts the node sends nothing more for a while.
    pub(crate) async fn assert_nothing_more(&mut self) {
        assert!(
            self.pending.is_empty(),
            "expected nothing more, got {:?}",
            self.pending
        );

        if let Ok(msg) = timeout(QUIET, self.ws.next()).await {
            panic!("expected nothing more, got {msg:?}");
        }
    }
}

/// `msg` as the text message that carries it.
pub(crate) fn to_message(msg: &impl Serialize) -> Message {
    Message::text(serde_json::to_string(msg).unwrap())
}
