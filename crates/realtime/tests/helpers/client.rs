use futures_util::{SinkExt, StreamExt};
use realtime::server::protocol::{IncomingMessage, OutgoingMessage};
use serde::Serialize;
use serde_json::Value;
use std::time::Duration;
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::Message;

use super::server::Client;

const REPLY_TIMEOUT: Duration = Duration::from_secs(5);

/// How long a client must hear nothing for a test to conclude nothing is coming.
const QUIET: Duration = Duration::from_millis(300);

/// A connection to the node, with a method for each request a client makes.
pub(crate) struct TestClient {
    ws: Client,
}

impl TestClient {
    pub(crate) fn new(ws: Client) -> Self {
        Self { ws }
    }

    /// Joins the channel `name`, waits for `joined`, and returns the channel's id.
    pub(crate) async fn join(&mut self, name: &str) -> String {
        self.send(to_message(&IncomingMessage::Join {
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
            to_message(&OutgoingMessage::Joined {
                channel: name.to_owned(),
                _as: id.clone(),
            })
        );

        id
    }

    /// Leaves `channel`, and waits for `left`.
    pub(crate) async fn leave(&mut self, channel: &str) {
        self.send(to_message(&IncomingMessage::Leave {
            channel: channel.to_owned(),
        }))
        .await;

        assert_eq!(
            self.next().await,
            to_message(&OutgoingMessage::Left {
                channel: channel.to_owned(),
            })
        );
    }

    /// Writes `payload`, a JSON object, as the connection's presence in `channel`.
    /// The node answers only a refusal.
    pub(crate) async fn set_presence(&mut self, channel: &str, payload: Value) {
        let Value::Object(payload) = payload else {
            panic!("a presence is a JSON object, got {payload}");
        };

        self.send(to_message(&IncomingMessage::PresenceSet {
            channel: channel.to_owned(),
            payload,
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

    /// The next message from the node.
    pub(crate) async fn next(&mut self) -> Message {
        timeout(REPLY_TIMEOUT, self.ws.next())
            .await
            .expect("no message from the node")
            .expect("the connection closed")
            .unwrap()
    }

    /// Asserts the node drops the connection without a close frame.
    pub(crate) async fn assert_dropped(&mut self) {
        let next = timeout(REPLY_TIMEOUT, async {
            loop {
                match self.ws.next().await {
                    Some(Ok(Message::Ping(_) | Message::Pong(_))) => {}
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
        if let Ok(msg) = timeout(QUIET, self.ws.next()).await {
            panic!("expected nothing more, got {msg:?}");
        }
    }
}

/// `msg` as the text message that carries it.
pub(crate) fn to_message(msg: &impl Serialize) -> Message {
    Message::text(serde_json::to_string(msg).unwrap())
}
