#![allow(clippy::unwrap_used, clippy::expect_used)]
mod helpers;

use futures_util::{SinkExt, StreamExt};
use helpers::{TestClient, TestServer, assert_accepted, assert_rejected, to_message};
use protocol::{
    ClientMessage, JoinRefusal, MAX_CHANNEL_NAME_BYTES, PresenceOwner, PresenceRefusal,
    ServerMessage,
};
use serde_json::json;
use std::time::{Duration, Instant};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    time::timeout,
};
use tokio_tungstenite::tungstenite::{
    Message,
    client::IntoClientRequest,
    http::HeaderValue,
    protocol::frame::{
        Frame,
        coding::{CloseCode, Data, OpCode},
    },
};

const LIMIT: Duration = Duration::from_secs(5);

/// A channel of the test app: its name, its id as `joined` sets it, and the NATS subject the node follows.
const CANVAS: &str = "canvas:42";
const CANVAS_ID: &str = "T0nMGF0mGukMGIjoa3GBYQ";
const CANVAS_SUBJECT: &str = "ch.app.T0nMGF0mGukMGIjoa3GBYQ";

/// Large enough for a few replies to fill the socket buffers of a client that doesn't read,
/// before the message rate limit slows the client down.
const LARGE_MESSAGES: [(&str, &str); 2] = [
    ("SERVER_MAX_FRAME_KIB", "64"),
    ("SERVER_MAX_MESSAGE_KIB", "64"),
];

/// The longest channel name a `join` carries within the message limit of `LARGE_MESSAGES`.
fn name_filling_join() -> String {
    let envelope = to_message(&ClientMessage::Join {
        channel: String::new(),
    })
    .len();

    "x".repeat(64 * 1024 - envelope)
}

/// The `join_refused` of a `join` naming `channel`, a name over `MAX_CHANNEL_NAME_BYTES`.
fn name_too_long(channel: &str) -> Message {
    to_message(&ServerMessage::JoinRefused {
        channel: channel.to_owned(),
        code: JoinRefusal::ChannelNameTooLong,
        message: format!("channel name is over {MAX_CHANNEL_NAME_BYTES} bytes limit"),
    })
}

/// Presence ceiling 1 KiB.
const ONE_KIB_PRESENCES: [(&str, &str); 1] = [("CHANNEL_MAX_STATE_KIB", "1")];

/// The `presence_refused` of a write growing the presence to `size` bytes, over the 1 KiB ceiling.
/// `presence` is the value the node holds, `None` while it holds none.
fn presence_refused(
    channel: &str,
    size: usize,
    epoch: u32,
    presence: Option<&serde_json::Value>,
) -> Message {
    to_message(&ServerMessage::PresenceRefused {
        channel: channel.to_owned(),
        code: PresenceRefusal::LimitExceeded,
        message: format!("presence is {size} bytes, over the limit of 1024"),
        epoch,
        presence: serde_json::value::to_raw_value(&presence).unwrap(),
    })
}

/// Connects and authenticates.
async fn client(server: &TestServer) -> TestClient {
    let mut ws = server.connect().await.unwrap();
    server.authenticate(&mut ws).await;

    TestClient::new(ws)
}

#[tokio::test]
async fn text_other_than_a_defined_message_closes_the_connection() {
    for text in [
        r#"{"type":"echo","data":"hello"}"#,
        r#"{"type":"join"}"#,
        r#"{"channel":"canvas:42","type":"join"}"#,
        "hello",
    ] {
        let server = TestServer::start().await;
        let mut ws = client(&server).await;

        ws.send(Message::text(text)).await;

        match ws.next().await {
            Message::Close(Some(frame)) => {
                assert_eq!(frame.code, CloseCode::Unsupported, "{text}");
                assert_eq!(frame.reason.as_str(), "unsupported message", "{text}");
            }
            other => panic!("{text}: expected a close frame, got {other:?}"),
        }
    }
}

#[tokio::test]
async fn join_replies_with_the_channel_id() {
    let server = TestServer::start().await;
    let mut ws = client(&server).await;

    ws.send(to_message(&ClientMessage::Join {
        channel: CANVAS.to_owned(),
    }))
    .await;

    assert_eq!(
        ws.next().await,
        to_message(&ServerMessage::Joined {
            channel: CANVAS.to_owned(),
            id: CANVAS_ID.to_owned()
        })
    );
}

#[tokio::test]
async fn join_times_out_when_nats_cannot_process_subscription() {
    let server = TestServer::start_with(&[("NATS_SUBSCRIBE_TIMEOUT_SECS", "0.5")]).await;
    let mut ws = client(&server).await;
    let nats = &server.nats.as_ref().unwrap().container;

    // The socket still accepts writes while the server cannot answer PING.
    nats.pause().await.unwrap();
    ws.send(to_message(&ClientMessage::Join {
        channel: CANVAS.to_owned(),
    }))
    .await;

    ws.assert_dropped().await;
    nats.unpause().await.unwrap();
}

#[tokio::test]
async fn update_from_another_node_immediately_after_joined_arrives() {
    let server = TestServer::start().await;
    let mut ws = client(&server).await;

    // A separate connection can publish before NATS processes the subscriber's commands.
    let publisher = async_nats::connect(server.config.nats.url()).await.unwrap();

    ws.join(CANVAS).await;
    publisher
        .publish(CANVAS_SUBJECT, r#"{"n":1}"#.into())
        .await
        .unwrap();

    assert_eq!(ws.next().await, Message::text(r#"{"n":1}"#));
}

#[tokio::test]
async fn joining_a_new_channel_while_nats_is_away_fails_at_once() {
    // long enough that a join waiting for NATS can't be mistaken for one that failed at once
    let mut server = TestServer::start_with(&[("NATS_SUBSCRIBE_TIMEOUT_SECS", "30")]).await;
    let mut ws = server.connect().await.unwrap();
    server.authenticate(&mut ws).await;

    server.remove_nats().await;

    ws.send(to_message(&ClientMessage::Join {
        channel: CANVAS.to_owned(),
    }))
    .await
    .unwrap();

    // dropped without a reply: past any pings, the stream ends or breaks
    let next = timeout(LIMIT, async {
        loop {
            match ws.next().await {
                Some(Ok(Message::Ping(_) | Message::Pong(_))) => {}
                other => break other,
            }
        }
    })
    .await
    .expect("the join waited for NATS");

    assert!(
        matches!(next, None | Some(Err(_))),
        "expected the connection to be dropped, got {next:?}"
    );
}

#[tokio::test]
async fn every_member_receives_a_published_message_once() {
    let server = TestServer::start().await;
    let mut alice = client(&server).await;
    let mut bob = client(&server).await;
    alice.join(CANVAS).await;
    bob.join(CANVAS).await;

    server.publish(CANVAS_SUBJECT, r#"{"n":1}"#).await;

    for ws in [&mut alice, &mut bob] {
        assert_eq!(ws.next().await, Message::text(r#"{"n":1}"#));
        ws.assert_nothing_more().await;
    }
}

#[tokio::test]
async fn members_of_a_channel_share_the_node_s_subscription() {
    let server = TestServer::start().await;
    let mut alice = client(&server).await;
    let mut bob = client(&server).await;

    alice.join(CANVAS).await;
    bob.join(CANVAS).await;

    server.wait_for_subscriptions(CANVAS_SUBJECT, 1).await;
}

#[tokio::test]
async fn nothing_about_a_channel_follows_left() {
    let server = TestServer::start().await;
    let mut ws = client(&server).await;
    let canvas = ws.join(CANVAS).await;

    ws.leave(&canvas).await;
    server.publish(CANVAS_SUBJECT, r#"{"n":1}"#).await;

    ws.assert_nothing_more().await;
}

#[tokio::test]
async fn leaving_a_channel_never_joined_is_answered_with_left() {
    let server = TestServer::start().await;
    let mut ws = client(&server).await;

    ws.leave(CANVAS_ID).await;
}

#[tokio::test]
async fn last_member_leaving_ends_the_subscription() {
    let server = TestServer::start().await;
    let mut ws = client(&server).await;
    let canvas = ws.join(CANVAS).await;
    server.wait_for_subscriptions(CANVAS_SUBJECT, 1).await;

    ws.leave(&canvas).await;
    server.wait_for_subscriptions(CANVAS_SUBJECT, 0).await;

    // the channel can be joined again, on a fresh subscription
    ws.join(CANVAS).await;
    server.publish(CANVAS_SUBJECT, r#"{"n":1}"#).await;

    assert_eq!(ws.next().await, Message::text(r#"{"n":1}"#));
}

#[tokio::test]
async fn closing_a_connection_leaves_its_channels() {
    let server = TestServer::start().await;
    let mut alice = client(&server).await;
    let mut bob = client(&server).await;
    alice.join(CANVAS).await;
    let canvas = bob.join(CANVAS).await;

    alice.close().await;

    server.publish(CANVAS_SUBJECT, r#"{"n":1}"#).await;
    assert_eq!(bob.next().await, Message::text(r#"{"n":1}"#));

    // if alice were still a member, bob leaving wouldn't end the subscription
    bob.leave(&canvas).await;
    server.wait_for_subscriptions(CANVAS_SUBJECT, 0).await;
}

#[tokio::test]
async fn member_that_stops_reading_never_holds_up_the_others() {
    const MESSAGES: usize = 1000;

    let server = TestServer::start_with(&[
        ("SERVER_MAX_OUTBOX_MESSAGES", "32"),
        // well within the 1000 updates' run, which is paced at a millisecond or more each
        ("SERVER_SEND_TIMEOUT_SECS", "0.5"),
    ])
    .await;

    let mut slow = client(&server).await;
    let mut fast = client(&server).await;
    slow.join(CANVAS).await;
    let canvas = fast.join(CANVAS).await;

    let reader = tokio::spawn(async move {
        for received in 0..MESSAGES {
            let msg = fast.next().await;
            assert!(
                matches!(msg, Message::Text(_)),
                "the fast member stopped receiving after {received}: {msg:?}"
            );
        }

        fast
    });

    // 16 MiB in all: more than the socket buffers hold for a member that doesn't read
    let padding = "x".repeat(16 * 1024);

    for n in 0..MESSAGES {
        server
            .publish(
                CANVAS_SUBJECT,
                &format!(r#"{{"n":{n},"padding":"{padding}"}}"#),
            )
            .await;

        // paced, so the member that reads keeps up
        tokio::time::sleep(Duration::from_millis(1)).await;
    }

    let mut fast = reader.await.unwrap();

    // dropped once a write to its socket timed out:
    // if it were still a member, the channel would outlive the fast member leaving
    fast.leave(&canvas).await;
    server.wait_for_subscriptions(CANVAS_SUBJECT, 0).await;

    drop(slow);
}

#[tokio::test]
async fn reader_that_stops_reading_is_dropped_once_outbox_is_full() {
    // far more than the socket buffers and a 2-message outbox take: about 30 MiB in all
    const UPDATES: usize = 500;

    let [max_frame, max_message] = LARGE_MESSAGES;
    let server =
        TestServer::start_with(&[max_frame, max_message, ("SERVER_MAX_OUTBOX_MESSAGES", "2")])
            .await;
    let mut ws = client(&server).await;
    ws.join(CANVAS).await;

    let padding = "x".repeat(60 * 1024);

    for n in 0..UPDATES {
        server
            .publish(
                CANVAS_SUBJECT,
                &format!(r#"{{"n":{n},"padding":"{padding}"}}"#),
            )
            .await;
    }

    // dropped well before its socket's send timeout:
    // if it were still a member, the channel would keep its subscription
    let started = Instant::now();
    server.wait_for_subscriptions(CANVAS_SUBJECT, 0).await;
    assert!(
        started.elapsed() < server.config.server.send_timeout(),
        "dropped only by the send timeout, after {:?}",
        started.elapsed()
    );

    drop(ws);
}

#[tokio::test]
async fn presence_set_gets_no_reply() {
    let server = TestServer::start().await;
    let mut ws = client(&server).await;
    let canvas = ws.join(CANVAS).await;

    ws.set_presence(&canvas, json!({"cursor": [1, 2]})).await;

    ws.assert_nothing_more().await;
}

#[tokio::test]
async fn presence_set_and_patched_is_stored_with_heartbeat_ttl() {
    let server = TestServer::start().await;
    let mut alice = client(&server).await;
    let mut bob = client(&server).await;
    let canvas = alice.join(CANVAS).await;
    bob.join(CANVAS).await;
    let ttl = server.config.channel.heartbeat_ttl();

    alice.set_presence(&canvas, json!({"x": 1})).await;
    // stored before it's published: once bob has it, Redis holds it
    bob.next().await;

    let ttls = server.presence_ttls(&canvas).await;
    assert_eq!(ttls.len(), 1, "{ttls:?}");
    assert!(ttls.values().all(|left| *left <= ttl), "{ttls:?}");

    // a patch is stored in full, and carries the TTL too
    alice.patch_presence(&canvas, json!({"x": 2})).await;
    bob.next().await;

    let ttls = server.presence_ttls(&canvas).await;
    assert_eq!(ttls.len(), 1, "{ttls:?}");
    assert!(ttls.values().all(|left| *left <= ttl), "{ttls:?}");
}

/// A heartbeat every 0.2 s and a TTL of 0.6 s: a presence nobody renews expires within a second.
const FAST_HEARTBEAT: [(&str, &str); 2] = [
    ("CHANNEL_HEARTBEAT_INTERVAL_SECS", "0.2"),
    ("CHANNEL_HEARTBEAT_TTL_SECS", "0.6"),
];

#[tokio::test]
async fn presence_outlives_its_ttl_while_its_connection_stays() {
    let server = TestServer::start_with(&FAST_HEARTBEAT).await;
    let mut alice = client(&server).await;
    let mut bob = client(&server).await;
    let canvas = alice.join(CANVAS).await;
    bob.join(CANVAS).await;

    alice.set_presence(&canvas, json!({"x": 1})).await;
    bob.next().await;

    // over twice the TTL, with no write: only heartbeats keep it
    tokio::time::sleep(Duration::from_millis(1500)).await;

    let stored: Vec<_> = server
        .stored_presences(&canvas)
        .await
        .into_values()
        .collect();
    assert_eq!(
        stored,
        [json!({"revision": 1, "user_id": "user", "payload": {"x": 1}})]
    );
}

#[tokio::test]
async fn presence_lost_from_redis_is_written_back() {
    let server = TestServer::start_with(&FAST_HEARTBEAT).await;
    let mut alice = client(&server).await;
    let mut bob = client(&server).await;
    let canvas = alice.join(CANVAS).await;
    bob.join(CANVAS).await;

    alice.set_presence(&canvas, json!({"x": 1})).await;
    bob.next().await;

    server.redis().flush().await;
    assert!(server.stored_presences(&canvas).await.is_empty());

    // the next heartbeat finds it missing, and writes it back from the node's memory
    tokio::time::sleep(Duration::from_millis(500)).await;

    let stored: Vec<_> = server
        .stored_presences(&canvas)
        .await
        .into_values()
        .collect();
    assert_eq!(
        stored,
        [json!({"revision": 1, "user_id": "user", "payload": {"x": 1}})]
    );
    assert_eq!(server.presence_ttls(&canvas).await.len(), 1);
}

#[tokio::test]
async fn presence_of_connection_that_left_is_not_written_back() {
    let server = TestServer::start_with(&FAST_HEARTBEAT).await;
    let mut alice = client(&server).await;
    let mut bob = client(&server).await;
    let canvas = alice.join(CANVAS).await;
    bob.join(CANVAS).await;

    alice.set_presence(&canvas, json!({"x": 1})).await;
    bob.next().await;
    alice.leave(&canvas).await;

    // several heartbeats: bob's connection is still in the channel, alice's isn't
    tokio::time::sleep(Duration::from_millis(800)).await;

    assert!(server.stored_presences(&canvas).await.is_empty());
}

/// Listener cap 1.
const ONE_LISTENER: [(&str, &str); 1] = [("CHANNEL_MAX_LISTENERS", "1")];

/// The `join_refused` of a join into a channel at its listener cap.
fn channel_full(channel: &str) -> Message {
    to_message(&ServerMessage::JoinRefused {
        channel: channel.to_owned(),
        code: JoinRefusal::LimitExceeded,
        message: "channel has as many listeners as it holds".to_owned(),
    })
}

#[tokio::test]
async fn join_over_listener_cap_is_refused() {
    let server = TestServer::start_with(&ONE_LISTENER).await;
    let mut alice = client(&server).await;
    let mut bob = client(&server).await;
    alice.join(CANVAS).await;

    bob.send(to_message(&ClientMessage::Join {
        channel: CANVAS.to_owned(),
    }))
    .await;

    assert_eq!(bob.next().await, channel_full(CANVAS));
    // refused, not dropped: its other channels still work
    bob.join("board:7").await;
    bob.assert_nothing_more().await;
}

#[tokio::test]
async fn listeners_on_other_nodes_count_against_cap() {
    let server = TestServer::start_with(&ONE_LISTENER).await;
    let mut ws = client(&server).await;

    // another node's count, as it writes it
    server
        .redis()
        .set_field(&format!("{CANVAS_SUBJECT}:listeners"), "other-node", "1")
        .await;

    ws.send(to_message(&ClientMessage::Join {
        channel: CANVAS.to_owned(),
    }))
    .await;

    assert_eq!(ws.next().await, channel_full(CANVAS));
}

#[tokio::test]
async fn repeat_join_into_full_channel_is_joined() {
    let server = TestServer::start_with(&ONE_LISTENER).await;
    let mut ws = client(&server).await;
    ws.join(CANVAS).await;

    // a repeat join takes no slot
    ws.join(CANVAS).await;

    ws.assert_nothing_more().await;
}

/// The listener counts of the test app's channel `canvas`, every node's, smallest first,
/// read from `ch.app.<canvas>:listeners`, e.g. `[2]` for two connections on the test node.
async fn listeners_counts(server: &TestServer, canvas: &str) -> Vec<usize> {
    let mut counts: Vec<usize> = server
        .redis()
        .hash(&format!("ch.app.{canvas}:listeners"))
        .await
        .into_values()
        .map(|count| count.parse().unwrap())
        .collect();

    counts.sort_unstable();
    counts
}

#[tokio::test]
async fn listeners_count_follows_joins_and_leaves() {
    let server = TestServer::start().await;
    let mut alice = client(&server).await;
    let mut bob = client(&server).await;

    let canvas = alice.join(CANVAS).await;
    assert_eq!(listeners_counts(&server, &canvas).await, [1]);

    bob.join(CANVAS).await;
    assert_eq!(listeners_counts(&server, &canvas).await, [2]);

    // answered only once the count is stored
    alice.leave(&canvas).await;
    assert_eq!(listeners_counts(&server, &canvas).await, [1]);

    bob.close().await;
    timeout(LIMIT, async {
        while listeners_counts(&server, &canvas).await != [0] {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("closed connection still counted");
}

#[tokio::test]
async fn listeners_count_outlives_its_ttl_while_node_follows_channel() {
    let server = TestServer::start_with(&FAST_HEARTBEAT).await;
    let mut ws = client(&server).await;
    // a silent listener: counted, with no presence to renew
    let canvas = ws.join(CANVAS).await;

    tokio::time::sleep(Duration::from_millis(1500)).await;

    assert_eq!(listeners_counts(&server, &canvas).await, [1]);
    let ttl = server.config.channel.heartbeat_ttl();
    let ttls = server
        .redis()
        .field_ttls(&format!("ch.app.{canvas}:listeners"))
        .await;
    assert!(ttls.values().all(|left| *left <= ttl), "{ttls:?}");
}

#[tokio::test]
async fn listeners_count_lost_from_redis_is_written_back() {
    let server = TestServer::start_with(&FAST_HEARTBEAT).await;
    let mut ws = client(&server).await;
    let canvas = ws.join(CANVAS).await;

    server.redis().flush().await;
    assert!(listeners_counts(&server, &canvas).await.is_empty());

    // the next heartbeat writes it again from the node's memory
    tokio::time::sleep(Duration::from_millis(500)).await;

    assert_eq!(listeners_counts(&server, &canvas).await, [1]);
}

#[tokio::test]
async fn set_presence_message_sent_to_every_member_but_its_sender() {
    let server = TestServer::start().await;
    let mut alice = client(&server).await;
    // every test client is the same user: bob is another connection of alice's user
    let mut bob = client(&server).await;
    let canvas = alice.join(CANVAS).await;
    bob.join(CANVAS).await;

    alice.set_presence(&canvas, json!({"cursor": [1, 2]})).await;

    let arrived = bob.next().await;

    // stored before it's published: the only presence in the channel is alice's
    let alice_id = server
        .stored_presences(&canvas)
        .await
        .into_keys()
        .next()
        .unwrap();

    assert_eq!(
        arrived,
        to_message(&ServerMessage::PresenceArrived {
            channel: canvas,
            from: PresenceOwner {
                user_id: "user".to_owned(),
                conn_id: alice_id,
            },
            payload: serde_json::value::to_raw_value(&json!({"cursor": [1, 2]})).unwrap(),
        })
    );

    alice.assert_nothing_more().await;
    bob.assert_nothing_more().await;
}

#[tokio::test]
async fn presence_stored_in_redis() {
    let server = TestServer::start().await;
    let mut ws = client(&server).await;
    let canvas = ws.join(CANVAS).await;

    ws.set_presence(&canvas, json!({"cursor": [1, 2]})).await;
    // answered only after the write before it: a connection handles one message at a time
    ws.leave(&format!("{:022}", 0)).await;

    let stored: Vec<_> = server
        .stored_presences(&canvas)
        .await
        .into_values()
        .collect();
    assert_eq!(
        stored,
        [json!({"revision": 1, "user_id": "user", "payload": {"cursor": [1, 2]}})]
    );
}

#[tokio::test]
async fn every_presence_set_increments_the_revision() {
    let server = TestServer::start().await;
    let mut ws = client(&server).await;
    let canvas = ws.join(CANVAS).await;

    ws.set_presence(&canvas, json!({"n": 1})).await;
    ws.set_presence(&canvas, json!({"n": 2})).await;
    // answered only after the writes before it: a connection handles one message at a time
    ws.leave(&format!("{:022}", 0)).await;

    let stored: Vec<_> = server
        .stored_presences(&canvas)
        .await
        .into_values()
        .collect();
    assert_eq!(
        stored,
        [json!({"revision": 2, "user_id": "user", "payload": {"n": 2}})]
    );
}

#[tokio::test]
async fn joining_a_channel_again_keeps_the_presence() {
    let server = TestServer::start().await;
    let mut ws = client(&server).await;
    let canvas = ws.join(CANVAS).await;
    ws.set_presence(&canvas, json!({"n": 1})).await;

    ws.join(CANVAS).await;
    ws.set_presence(&canvas, json!({"n": 2})).await;
    // answered only after the write before it: a connection handles one message at a time
    ws.leave(&format!("{:022}", 0)).await;

    // a presence started over by the second join would be back at revision 1
    let stored: Vec<_> = server
        .stored_presences(&canvas)
        .await
        .into_values()
        .collect();

    assert_eq!(
        stored,
        [json!({"revision": 2, "user_id": "user", "payload": {"n": 2}})]
    );
}

#[tokio::test]
async fn joining_sends_joined_then_every_presence() {
    let server = TestServer::start().await;
    let mut alice = client(&server).await;
    let mut bob = client(&server).await;
    let canvas = alice.join(CANVAS).await;
    bob.join(CANVAS).await;
    alice.set_presence(&canvas, json!({"n": 1})).await;
    bob.set_presence(&canvas, json!({"n": 2})).await;
    // answered only after the writes before them: a connection handles one message at a time
    alice.leave(&format!("{:022}", 0)).await;
    bob.leave(&format!("{:022}", 0)).await;
    let mut carol = client(&server).await;

    carol.join(CANVAS).await;
    let mut snapshot = carol.presences_arrived(2).await;

    let mut expected: Vec<_> = server
        .stored_presences(&canvas)
        .await
        .into_iter()
        .map(|(conn_id, record)| {
            json!({
                "type": "presence_arrived",
                "channel": canvas,
                "from": {"userId": "user", "connId": conn_id},
                "payload": record["payload"],
            })
        })
        .collect();

    let by_conn_id = |msg: &serde_json::Value| msg["from"]["connId"].to_string();
    snapshot.sort_by_key(by_conn_id);
    expected.sort_by_key(by_conn_id);

    assert_eq!(snapshot, expected);
    carol.assert_nothing_more().await;
}

#[tokio::test]
async fn snapshot_larger_than_the_outbox_arrives_in_full() {
    const MEMBERS: usize = 6;

    let server = TestServer::start_with(&[
        ("SERVER_MAX_OUTBOX_MESSAGES", "2"),
        ("SERVER_MAX_FRAME_KIB", "2"),
        ("SERVER_MAX_MESSAGE_KIB", "2"),
        ("CHANNEL_MAX_STATE_KIB", "1"),
    ])
    .await;
    // open until the snapshot is read: closing a connection deletes its presence
    let mut members = Vec::new();

    for n in 0..MEMBERS {
        let mut ws = client(&server).await;
        let canvas = ws.join(CANVAS).await;
        ws.presences_arrived(n).await;
        // three of them pass the outgoing cap: the snapshot takes more WebSocket messages than the outbox holds
        ws.set_presence(&canvas, json!({ "n": n, "pad": "x".repeat(900) }))
            .await;
        // answered only after the write before it: a connection handles one message at a time
        ws.leave(&format!("{:022}", 0)).await;
        members.push(ws);
    }

    let mut ws = client(&server).await;
    ws.join(CANVAS).await;
    ws.presences_arrived(MEMBERS).await;

    ws.assert_nothing_more().await;
    drop(members);
}

#[tokio::test]
async fn joining_a_channel_again_sends_no_snapshot() {
    let server = TestServer::start().await;
    let mut alice = client(&server).await;
    let canvas = alice.join(CANVAS).await;
    alice.set_presence(&canvas, json!({"n": 1})).await;
    // answered only after the write before it: a connection handles one message at a time
    alice.leave(&format!("{:022}", 0)).await;
    let mut bob = client(&server).await;
    bob.join(CANVAS).await;
    bob.presences_arrived(1).await;

    bob.join(CANVAS).await;

    bob.assert_nothing_more().await;
}

#[tokio::test]
async fn updates_queued_before_a_reply_come_before_it() {
    let server = TestServer::start().await;
    let mut ws = client(&server).await;
    ws.join(CANVAS).await;

    // holds the node in joining the board, while the canvas update waits in the outbox
    server.redis().pause(Duration::from_secs(1)).await;
    ws.send(to_message(&ClientMessage::Join {
        channel: "board:7".to_owned(),
    }))
    .await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    server.publish(CANVAS_SUBJECT, r#"{"n":1}"#).await;

    assert_eq!(ws.next().await, Message::text(r#"{"n":1}"#));
    let joined: serde_json::Value =
        serde_json::from_str(ws.next().await.to_text().unwrap()).unwrap();
    assert_eq!(joined["type"], "joined");
    ws.assert_nothing_more().await;
}

#[tokio::test]
async fn updates_published_while_snapshot_is_read_follow_it() {
    let server = TestServer::start().await;
    let mut alice = client(&server).await;
    let canvas = alice.join(CANVAS).await;
    alice.set_presence(&canvas, json!({"n": 1})).await;
    // answered only after the write before it: a connection handles one message at a time
    alice.leave(&format!("{:022}", 0)).await;
    let mut bob = client(&server).await;

    // holds the node's listener count write, and the snapshot read behind it, with bob already in the channel
    server.redis().pause_writes(Duration::from_secs(1)).await;
    bob.send(to_message(&ClientMessage::Join {
        channel: CANVAS.to_owned(),
    }))
    .await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    server.publish(CANVAS_SUBJECT, r#"{"n":2}"#).await;

    assert_eq!(
        bob.next().await,
        to_message(&ServerMessage::Joined {
            channel: CANVAS.to_owned(),
            id: canvas,
        })
    );
    let arrived: serde_json::Value =
        serde_json::from_str(bob.next().await.to_text().unwrap()).unwrap();
    assert_eq!(arrived["type"], "presence_arrived");
    assert_eq!(bob.next().await, Message::text(r#"{"n":2}"#));
    bob.assert_nothing_more().await;
}

#[tokio::test]
async fn updates_overflowing_outbox_behind_snapshot_drop_connection() {
    const OUTBOX: usize = 2;

    let server = TestServer::start_with(&[("SERVER_MAX_OUTBOX_MESSAGES", "2")]).await;
    let mut ws = client(&server).await;

    // holds the node's listener count write, and the snapshot read behind it, with the connection already in the channel
    server.redis().pause_writes(Duration::from_secs(1)).await;
    ws.send(to_message(&ClientMessage::Join {
        channel: CANVAS.to_owned(),
    }))
    .await;
    server.wait_for_subscriptions(CANVAS_SUBJECT, 1).await;

    // one more than the outbox holds, all held behind the snapshot
    for n in 0..=OUTBOX {
        server
            .publish(CANVAS_SUBJECT, &format!(r#"{{"n":{n}}}"#))
            .await;
    }

    ws.assert_dropped_after_queued().await;
}

/// Message limit 2 KiB, the least that holds a 1 KiB presence and its envelope,
/// so the outgoing cap is 2 KiB plus the envelope.
const TWO_KIB_MESSAGES: [(&str, &str); 3] = [
    ("SERVER_MAX_FRAME_KIB", "2"),
    ("SERVER_MAX_MESSAGE_KIB", "2"),
    ("CHANNEL_MAX_STATE_KIB", "1"),
];

const TWO_KIB_OUTGOING_CAP: usize = 2048 + protocol::MAX_ENVELOPE_BYTES;

/// A JSON object of exactly `len` bytes.
fn update_of(len: usize) -> String {
    let envelope = r#"{"padding":""}"#.len();

    format!(r#"{{"padding":"{}"}}"#, "x".repeat(len - envelope))
}

#[tokio::test]
async fn update_over_outgoing_cap_is_skipped() {
    let server = TestServer::start_with(&TWO_KIB_MESSAGES).await;
    let mut ws = client(&server).await;
    ws.join(CANVAS).await;

    server
        .publish(CANVAS_SUBJECT, &update_of(TWO_KIB_OUTGOING_CAP + 1))
        .await;
    server.publish(CANVAS_SUBJECT, r#"{"n":1}"#).await;

    assert_eq!(ws.next().await, Message::text(r#"{"n":1}"#));
    ws.assert_nothing_more().await;
}

#[tokio::test]
async fn update_at_outgoing_cap_arrives() {
    let server = TestServer::start_with(&TWO_KIB_MESSAGES).await;
    let mut ws = client(&server).await;
    ws.join(CANVAS).await;

    // over the 2 KiB a client may send, as a reply carrying a full request is
    let update = update_of(TWO_KIB_OUTGOING_CAP);
    server.publish(CANVAS_SUBJECT, &update).await;

    assert_eq!(ws.next().await, Message::text(update));
    ws.assert_nothing_more().await;
}

#[tokio::test]
async fn presences_are_batched_within_outgoing_cap() {
    const MEMBERS: usize = 6;

    let server = TestServer::start_with(&TWO_KIB_MESSAGES).await;
    // open until the presences are read: closing a connection deletes its presence
    let mut members = Vec::new();

    for n in 0..MEMBERS {
        let mut ws = client(&server).await;
        let canvas = ws.join(CANVAS).await;
        ws.presences_arrived(n).await;
        // about a third of the outgoing cap once sent as a `presence_arrived`
        ws.set_presence(&canvas, json!({ "n": n, "pad": "x".repeat(900) }))
            .await;
        // answered only after the write before it: a connection handles one message at a time
        ws.leave(&format!("{:022}", 0)).await;
        members.push(ws);
    }

    let mut ws = client(&server).await;
    ws.send(to_message(&ClientMessage::Join {
        channel: CANVAS.to_owned(),
    }))
    .await;

    let mut batches = Vec::new();
    let mut received = Vec::new();

    while received.len() < 1 + MEMBERS {
        let frame = ws.next_frame().await;
        let text = frame.to_text().unwrap().to_owned();

        assert!(
            text.len() <= TWO_KIB_OUTGOING_CAP,
            "{} bytes: {text}",
            text.len()
        );

        match serde_json::from_str::<serde_json::Value>(&text).unwrap() {
            serde_json::Value::Array(msgs) => {
                batches.push(msgs.len());
                received.extend(msgs);
            }
            msg => received.push(msg),
        }
    }

    assert!(
        batches.iter().any(|&len| len > 1),
        "no message shared a batch: {batches:?}"
    );
    assert_eq!(received[0]["type"], "joined");
    assert!(
        received[1..]
            .iter()
            .all(|msg| msg["type"] == "presence_arrived"),
        "{received:?}"
    );
    ws.assert_nothing_more().await;

    // closed only now: closing a member sends its `presence_departed` to every other member
    drop(members);
}

#[tokio::test]
async fn joining_while_redis_is_away_drops_the_connection() {
    let mut server = TestServer::start_with(&[("REDIS_TIMEOUT_SECS", "1")]).await;
    let mut ws = client(&server).await;

    server.remove_redis().await;
    ws.send(to_message(&ClientMessage::Join {
        channel: CANVAS.to_owned(),
    }))
    .await;

    ws.assert_dropped().await;
}

#[tokio::test]
async fn leaving_a_channel_deletes_the_presence() {
    let server = TestServer::start().await;
    let mut alice = client(&server).await;
    let mut bob = client(&server).await;
    let canvas = alice.join(CANVAS).await;
    bob.join(CANVAS).await;
    alice.set_presence(&canvas, json!({"n": 1})).await;
    bob.set_presence(&canvas, json!({"n": 2})).await;
    // answered only after the write before it: a connection handles one message at a time
    bob.leave(&format!("{:022}", 0)).await;

    // answered only once the presence is deleted
    alice.leave(&canvas).await;

    let stored: Vec<_> = server
        .stored_presences(&canvas)
        .await
        .into_values()
        .collect();

    assert_eq!(
        stored,
        [json!({"revision": 1, "user_id": "user", "payload": {"n": 2}})]
    );
}

#[tokio::test]
async fn closing_a_connection_deletes_its_presences() {
    let server = TestServer::start_with(&ONE_SLOT).await;
    let mut ws = client(&server).await;
    let canvas = ws.join(CANVAS).await;
    let board = ws.join("board:7").await;
    ws.set_presence(&canvas, json!({"n": 1})).await;
    ws.set_presence(&board, json!({"n": 1})).await;

    // answered only after the writes before it: a connection handles one message at a time
    ws.leave(&format!("{:022}", 0)).await;
    assert_eq!(server.stored_presences(&canvas).await.len(), 1);
    assert_eq!(server.stored_presences(&board).await.len(), 1);

    ws.close().await;

    // the slot frees once the connection's task ends, after it has left its channels
    server.connect_when_free().await.unwrap();

    assert!(server.stored_presences(&canvas).await.is_empty());
    assert!(server.stored_presences(&board).await.is_empty());
}

#[tokio::test]
async fn leaving_while_redis_is_away_is_answered_with_left() {
    let mut server = TestServer::start_with(&[("REDIS_TIMEOUT_SECS", "1")]).await;
    let mut ws = client(&server).await;
    let canvas = ws.join(CANVAS).await;
    ws.set_presence(&canvas, json!({"n": 1})).await;
    // answered only after the write before it: a connection handles one message at a time
    ws.leave(&format!("{:022}", 0)).await;

    server.remove_redis().await;

    ws.leave(&canvas).await;
}

#[tokio::test]
async fn leaving_sends_presence_departed_to_other_members() {
    let server = TestServer::start().await;
    let mut alice = client(&server).await;
    let mut bob = client(&server).await;
    let canvas = alice.join(CANVAS).await;
    bob.join(CANVAS).await;
    alice.set_presence(&canvas, json!({"n": 1})).await;
    let arrived = bob.presences_arrived(1).await;

    alice.leave(&canvas).await;

    assert_eq!(
        bob.next().await,
        to_message(&ServerMessage::PresenceDeparted {
            channel: canvas,
            from: PresenceOwner {
                user_id: "user".to_owned(),
                conn_id: arrived[0]["from"]["connId"].as_str().unwrap().to_owned(),
            },
        })
    );
    bob.assert_nothing_more().await;
}

#[tokio::test]
async fn closing_connection_sends_presence_departed_to_other_members() {
    let server = TestServer::start().await;
    let mut alice = client(&server).await;
    let mut bob = client(&server).await;
    let canvas = alice.join(CANVAS).await;
    bob.join(CANVAS).await;
    alice.set_presence(&canvas, json!({"n": 1})).await;
    let arrived = bob.presences_arrived(1).await;

    alice.close().await;

    assert_eq!(
        bob.next().await,
        to_message(&ServerMessage::PresenceDeparted {
            channel: canvas,
            from: PresenceOwner {
                user_id: "user".to_owned(),
                conn_id: arrived[0]["from"]["connId"].as_str().unwrap().to_owned(),
            },
        })
    );
    bob.assert_nothing_more().await;
}

#[tokio::test]
async fn member_without_presence_leaves_without_departing() {
    let server = TestServer::start().await;
    let mut alice = client(&server).await;
    let mut bob = client(&server).await;
    let canvas = alice.join(CANVAS).await;
    bob.join(CANVAS).await;

    alice.leave(&canvas).await;

    bob.assert_nothing_more().await;
}

#[tokio::test]
async fn leaving_while_nats_is_away_is_answered_with_left() {
    let mut server = TestServer::start().await;
    let mut ws = client(&server).await;
    let canvas = ws.join(CANVAS).await;
    ws.set_presence(&canvas, json!({"n": 1})).await;
    // answered only after the write before it: a connection handles one message at a time
    ws.leave(&format!("{:022}", 0)).await;

    server.remove_nats().await;

    ws.leave(&canvas).await;
}

#[tokio::test]
async fn set_presence_without_redis_drops_connection() {
    let mut server = TestServer::start_with(&[("REDIS_TIMEOUT_SECS", "1")]).await;
    let mut ws = client(&server).await;
    let canvas = ws.join(CANVAS).await;

    server.remove_redis().await;
    ws.set_presence(&canvas, json!({"n": 1})).await;

    ws.assert_dropped().await;
}

#[tokio::test]
async fn first_presence_not_broadcast_is_deleted_with_its_connection() {
    let mut server = TestServer::start_with(&ONE_SLOT).await;
    let mut ws = client(&server).await;
    let canvas = ws.join(CANVAS).await;

    server.remove_nats().await;
    ws.set_presence(&canvas, json!({"n": 1})).await;
    ws.assert_dropped().await;
    // the slot frees once the connection's task ends, after it has left its channels
    server.connect_when_free().await.unwrap();

    assert!(server.stored_presences(&canvas).await.is_empty());
}

#[tokio::test]
async fn closing_connection_sends_presence_departed_in_every_channel() {
    let server = TestServer::start().await;
    let mut alice = client(&server).await;
    let mut bob = client(&server).await;
    let canvas = alice.join(CANVAS).await;
    let board = alice.join("board:7").await;
    bob.join(CANVAS).await;
    bob.join("board:7").await;
    alice.set_presence(&canvas, json!({"n": 1})).await;
    alice.set_presence(&board, json!({"n": 1})).await;
    let arrived = bob.presences_arrived(2).await;
    let conn_id = arrived[0]["from"]["connId"].as_str().unwrap();

    alice.close().await;

    // departures from different channels have no order between them
    let mut departed = vec![bob.next().await, bob.next().await];
    departed.sort_by_key(|msg| msg.to_text().unwrap().to_owned());
    let mut expected: Vec<_> = [canvas, board]
        .into_iter()
        .map(|channel| {
            to_message(&ServerMessage::PresenceDeparted {
                channel,
                from: PresenceOwner {
                    user_id: "user".to_owned(),
                    conn_id: conn_id.to_owned(),
                },
            })
        })
        .collect();

    expected.sort_by_key(|msg| msg.to_text().unwrap().to_owned());

    assert_eq!(departed, expected);
    bob.assert_nothing_more().await;
}

#[tokio::test]
async fn presence_set_in_a_channel_not_joined_is_refused() {
    let server = TestServer::start().await;
    let mut ws = client(&server).await;

    ws.set_presence(CANVAS_ID, json!({"cursor": [1, 2]})).await;

    assert_eq!(
        ws.next().await,
        to_message(&ServerMessage::NotAMember {
            channel: CANVAS_ID.to_owned(),
        })
    );
}

#[tokio::test]
async fn presence_set_with_a_payload_other_than_an_object_closes_the_connection() {
    let server = TestServer::start().await;
    let mut ws = client(&server).await;
    let canvas = ws.join(CANVAS).await;

    ws.send(Message::text(format!(
        r#"{{"type":"presence_set","channel":"{canvas}","payload":[1,2],"epoch":0}}"#
    )))
    .await;

    match ws.next().await {
        Message::Close(Some(frame)) => assert_eq!(frame.code, CloseCode::Unsupported),
        other => panic!("expected a close frame, got {other:?}"),
    }
}

#[tokio::test]
async fn channel_must_be_an_id_that_join_assigns() {
    for request in [
        format!(r#"{{"type":"leave","channel":"{CANVAS}"}}"#),
        format!(r#"{{"type":"presence_set","channel":"{CANVAS}","payload":{{}},"epoch":0}}"#),
        format!(r#"{{"type":"presence_patch","channel":"{CANVAS}","payload":{{}},"epoch":0}}"#),
    ] {
        let server = TestServer::start().await;
        let mut ws = client(&server).await;
        ws.join(CANVAS).await;

        // the name, where the id from `joined` belongs
        ws.send(Message::text(request.as_str())).await;

        match ws.next().await {
            Message::Close(Some(frame)) => {
                assert_eq!(frame.code, CloseCode::Unsupported, "{request}");
            }
            other => panic!("{request}: expected a close frame, got {other:?}"),
        }
    }
}

#[tokio::test]
async fn presence_set_over_the_size_limit_is_refused() {
    let server = TestServer::start_with(&ONE_KIB_PRESENCES).await;
    let mut ws = client(&server).await;
    let canvas = ws.join(CANVAS).await;

    let oversized = json!({"padding": "x".repeat(1024)});
    let size = oversized.to_string().len();
    ws.set_presence(&canvas, oversized).await;

    // a refused first write moves the epoch on too, and there's no value to hold yet
    assert_eq!(ws.next().await, presence_refused(&canvas, size, 1, None));
}

#[tokio::test]
async fn refused_patch_moves_epoch_and_older_writes_are_ignored() {
    let server = TestServer::start_with(&ONE_KIB_PRESENCES).await;
    let mut alice = client(&server).await;
    let mut bob = client(&server).await;
    let canvas = alice.join(CANVAS).await;
    bob.join(CANVAS).await;

    alice.set_presence(&canvas, json!({"x": 1})).await;
    bob.presences_arrived(1).await;
    alice.patch_presence(&canvas, json!({"x": 2})).await;

    // sent together, as a client does before it hears of the refusal
    let pad = "x".repeat(1024);
    alice.patch_presence(&canvas, json!({"pad": pad})).await;
    alice.patch_presence(&canvas, json!({"x": 3})).await;

    let size = json!({"x": 2, "pad": pad}).to_string().len();
    assert_eq!(
        alice.next().await,
        presence_refused(&canvas, size, 1, Some(&json!({"x": 2})))
    );

    alice.patch_presence_at(&canvas, json!({"x": 4}), 1).await;

    // `{"x": 3}` came from epoch 0, after the refusal moved it on: never applied
    for expected in [json!({"x": 2}), json!({"x": 4})] {
        let msg = bob.next().await;
        let patched: serde_json::Value = serde_json::from_str(msg.to_text().unwrap()).unwrap();

        assert_eq!(patched["type"], "presence_patched", "{msg:?}");
        assert_eq!(patched["payload"], expected, "{msg:?}");
    }
    bob.assert_nothing_more().await;
    alice.assert_nothing_more().await;
}

#[tokio::test]
async fn write_from_later_epoch_closes_connection() {
    for patch in [false, true] {
        let server = TestServer::start().await;
        let mut ws = client(&server).await;
        let canvas = ws.join(CANVAS).await;

        // no refusal ever gave out epoch 1
        if patch {
            ws.patch_presence_at(&canvas, json!({"x": 1}), 1).await;
        } else {
            ws.set_presence_at(&canvas, json!({"x": 1}), 1).await;
        }

        match ws.next().await {
            Message::Close(Some(frame)) => assert_eq!(frame.code, CloseCode::Unsupported),
            other => panic!("patch: {patch}: expected a close frame, got {other:?}"),
        }
    }
}

/// `RawValue` accepts this object, but parsing it for the merge exceeds Serde's recursion limit.
fn deep_patch() -> serde_json::Value {
    let mut nested = json!(0);
    for _ in 0..130 {
        nested = serde_json::Value::Array(vec![nested]);
    }
    json!({"x": nested})
}

#[tokio::test]
async fn deep_patch_from_earlier_epoch_is_ignored() {
    let server = TestServer::start_with(&ONE_KIB_PRESENCES).await;
    let mut ws = client(&server).await;
    let canvas = ws.join(CANVAS).await;

    let oversized = json!({"padding": "x".repeat(1024)});
    let size = oversized.to_string().len();
    ws.set_presence(&canvas, oversized.clone()).await;
    assert_eq!(ws.next().await, presence_refused(&canvas, size, 1, None));

    ws.patch_presence(&canvas, deep_patch()).await;

    // The next refusal proves the stale patch left both the epoch and the value alone.
    ws.set_presence_at(&canvas, oversized, 1).await;
    assert_eq!(ws.next().await, presence_refused(&canvas, size, 2, None));
}

#[tokio::test]
async fn deep_patch_from_later_epoch_closes_with_1003() {
    let server = TestServer::start().await;
    let mut ws = client(&server).await;
    let canvas = ws.join(CANVAS).await;

    ws.patch_presence_at(&canvas, deep_patch(), 1).await;

    match ws.next().await {
        Message::Close(Some(frame)) => assert_eq!(frame.code, CloseCode::Unsupported),
        other => panic!("expected a close frame with code 1003, got {other:?}"),
    }
}

#[tokio::test]
async fn repeated_join_keeps_epoch() {
    let server = TestServer::start_with(&ONE_KIB_PRESENCES).await;
    let mut alice = client(&server).await;
    let mut bob = client(&server).await;
    let canvas = alice.join(CANVAS).await;
    bob.join(CANVAS).await;

    let oversized = json!({"padding": "x".repeat(1024)});
    let size = oversized.to_string().len();
    alice.set_presence(&canvas, oversized).await;
    assert_eq!(alice.next().await, presence_refused(&canvas, size, 1, None));

    alice.join(CANVAS).await;
    // at epoch 1: a `join` that reset the epoch to 0 would close the connection
    alice.set_presence_at(&canvas, json!({"x": 1}), 1).await;

    let arrived = bob.presences_arrived(1).await;
    assert_eq!(arrived[0]["payload"], json!({"x": 1}));
    alice.assert_nothing_more().await;
}

#[tokio::test]
async fn oversized_write_to_channel_not_joined_is_not_a_member() {
    let server = TestServer::start_with(&ONE_KIB_PRESENCES).await;
    let mut ws = client(&server).await;

    ws.set_presence(CANVAS_ID, json!({"padding": "x".repeat(1024)}))
        .await;

    assert_eq!(
        ws.next().await,
        to_message(&ServerMessage::NotAMember {
            channel: CANVAS_ID.to_owned(),
        })
    );
}

/// The id of the only connection with a presence in `channel`.
async fn only_presence_owner(server: &TestServer, channel: &str) -> String {
    server
        .stored_presences(channel)
        .await
        .into_keys()
        .next()
        .unwrap()
}

#[tokio::test]
async fn presence_patch_sent_as_written_to_every_member_but_its_sender() {
    let server = TestServer::start().await;
    let mut alice = client(&server).await;
    let mut bob = client(&server).await;
    let canvas = alice.join(CANVAS).await;
    bob.join(CANVAS).await;
    alice.set_presence(&canvas, json!({"x": 1, "y": 2})).await;
    bob.presences_arrived(1).await;

    alice
        .patch_presence(&canvas, json!({"x": 3, "z": null}))
        .await;

    let patched = bob.next().await;
    let alice_id = only_presence_owner(&server, &canvas).await;

    // the patch itself, not the merged value
    assert_eq!(
        patched,
        to_message(&ServerMessage::PresencePatched {
            channel: canvas,
            from: PresenceOwner {
                user_id: "user".to_owned(),
                conn_id: alice_id,
            },
            payload: serde_json::value::to_raw_value(&json!({"x": 3, "z": null})).unwrap(),
        })
    );

    alice.assert_nothing_more().await;
    bob.assert_nothing_more().await;
}

#[tokio::test]
async fn first_presence_patch_arrives_as_merged_value() {
    let server = TestServer::start().await;
    let mut alice = client(&server).await;
    let mut bob = client(&server).await;
    let canvas = alice.join(CANVAS).await;
    bob.join(CANVAS).await;

    alice
        .patch_presence(&canvas, json!({"a": {"b": null, "c": 1}, "d": null}))
        .await;

    let arrived = bob.next().await;
    let alice_id = only_presence_owner(&server, &canvas).await;

    // members hold no value to merge it into: they get the whole presence, without its nulls
    assert_eq!(
        arrived,
        to_message(&ServerMessage::PresenceArrived {
            channel: canvas,
            from: PresenceOwner {
                user_id: "user".to_owned(),
                conn_id: alice_id,
            },
            payload: serde_json::value::to_raw_value(&json!({"a": {"c": 1}})).unwrap(),
        })
    );

    bob.assert_nothing_more().await;
}

#[tokio::test]
async fn patched_presence_stored_in_redis_with_next_revision() {
    let server = TestServer::start().await;
    let mut ws = client(&server).await;
    let canvas = ws.join(CANVAS).await;

    ws.set_presence(&canvas, json!({"a": 1, "b": 2})).await;
    ws.patch_presence(&canvas, json!({"a": null, "c": 3})).await;
    // answered only after the writes before it: a connection handles one message at a time
    ws.leave(&format!("{:022}", 0)).await;

    let stored: Vec<_> = server
        .stored_presences(&canvas)
        .await
        .into_values()
        .collect();

    assert_eq!(
        stored,
        [json!({"revision": 2, "user_id": "user", "payload": {"b": 2, "c": 3}})]
    );
}

#[tokio::test]
async fn snapshot_after_patches_holds_merged_value() {
    let server = TestServer::start().await;
    let mut alice = client(&server).await;
    let canvas = alice.join(CANVAS).await;
    alice.set_presence(&canvas, json!({"a": 1, "b": 2})).await;
    alice.patch_presence(&canvas, json!({"a": null})).await;
    alice.patch_presence(&canvas, json!({"c": {"d": 4}})).await;
    // answered only after the writes before it: a connection handles one message at a time
    alice.leave(&format!("{:022}", 0)).await;
    let mut carol = client(&server).await;

    carol.join(CANVAS).await;
    let snapshot = carol.presences_arrived(1).await;

    assert_eq!(snapshot[0]["payload"], json!({"b": 2, "c": {"d": 4}}));
    carol.assert_nothing_more().await;
}

#[tokio::test]
async fn presence_patch_in_channel_not_joined_is_refused() {
    let server = TestServer::start().await;
    let mut ws = client(&server).await;

    ws.patch_presence(CANVAS_ID, json!({"cursor": [1, 2]}))
        .await;

    assert_eq!(
        ws.next().await,
        to_message(&ServerMessage::NotAMember {
            channel: CANVAS_ID.to_owned(),
        })
    );
}

#[tokio::test]
async fn presence_patch_with_payload_other_than_object_closes_connection() {
    let server = TestServer::start().await;
    let mut ws = client(&server).await;
    let canvas = ws.join(CANVAS).await;

    ws.send(Message::text(format!(
        r#"{{"type":"presence_patch","channel":"{canvas}","payload":[1,2],"epoch":0}}"#
    )))
    .await;

    match ws.next().await {
        Message::Close(Some(frame)) => assert_eq!(frame.code, CloseCode::Unsupported),
        other => panic!("expected a close frame, got {other:?}"),
    }
}

#[tokio::test]
async fn small_patch_growing_presence_over_size_limit_is_refused() {
    let server = TestServer::start_with(&ONE_KIB_PRESENCES).await;
    let mut alice = client(&server).await;
    let mut bob = client(&server).await;
    let canvas = alice.join(CANVAS).await;
    bob.join(CANVAS).await;

    let padding = "x".repeat(1000);
    alice
        .set_presence(&canvas, json!({"padding": padding}))
        .await;
    bob.presences_arrived(1).await;

    let more = "x".repeat(20);
    let size = json!({"padding": padding, "more": more}).to_string().len();
    alice.patch_presence(&canvas, json!({"more": more})).await;

    assert_eq!(
        alice.next().await,
        presence_refused(&canvas, size, 1, Some(&json!({"padding": padding})))
    );

    // the presence keeps its previous value, here and for every member
    alice.leave(&format!("{:022}", 0)).await;

    let stored: Vec<_> = server
        .stored_presences(&canvas)
        .await
        .into_values()
        .collect();

    assert_eq!(
        stored,
        [json!({"revision": 1, "user_id": "user", "payload": {"padding": padding}})]
    );
    bob.assert_nothing_more().await;
}

#[tokio::test]
async fn join_with_an_empty_name_is_refused() {
    let server = TestServer::start().await;
    let mut ws = client(&server).await;

    ws.send(to_message(&ClientMessage::Join {
        channel: String::new(),
    }))
    .await;

    assert_eq!(
        ws.next().await,
        to_message(&ServerMessage::JoinRefused {
            channel: String::new(),
            code: JoinRefusal::InvalidChannelName,
            message: "channel name is empty".to_owned()
        })
    );
}

#[tokio::test]
async fn join_at_name_limit_joins() {
    let server = TestServer::start().await;
    let mut ws = client(&server).await;

    ws.join(&"x".repeat(MAX_CHANNEL_NAME_BYTES)).await;
}

#[tokio::test]
async fn join_over_name_limit_is_refused_and_other_channels_keep_working() {
    let server = TestServer::start().await;
    let mut ws = client(&server).await;
    ws.join(CANVAS).await;

    let name = "x".repeat(MAX_CHANNEL_NAME_BYTES + 1);
    ws.send(to_message(&ClientMessage::Join {
        channel: name.clone(),
    }))
    .await;

    assert_eq!(ws.next().await, name_too_long(&name));

    server.publish(CANVAS_SUBJECT, r#"{"n":1}"#).await;

    assert_eq!(ws.next().await, Message::text(r#"{"n":1}"#));
    ws.assert_nothing_more().await;
}

#[tokio::test]
async fn join_at_message_limit_is_refused_as_too_long() {
    let server = TestServer::start_with(&LARGE_MESSAGES).await;
    let mut ws = client(&server).await;

    let name = name_filling_join();
    ws.send(to_message(&ClientMessage::Join {
        channel: name.clone(),
    }))
    .await;

    assert_eq!(ws.next().await, name_too_long(&name));
    ws.assert_nothing_more().await;
}

#[tokio::test]
async fn name_limit_counts_bytes_not_characters() {
    let server = TestServer::start().await;
    let mut ws = client(&server).await;

    // "é" is 2 bytes of UTF-8
    let at_limit = "é".repeat(MAX_CHANNEL_NAME_BYTES / 2);
    ws.join(&at_limit).await;

    let over_limit = "é".repeat(MAX_CHANNEL_NAME_BYTES / 2 + 1);
    ws.send(to_message(&ClientMessage::Join {
        channel: over_limit.clone(),
    }))
    .await;

    assert_eq!(ws.next().await, name_too_long(&over_limit));
}

#[tokio::test]
async fn join_before_authenticating_closes_with_policy_violation() {
    let server = TestServer::start().await;
    let mut ws = TestClient::new(server.connect().await.unwrap());

    ws.send(to_message(&ClientMessage::Join {
        channel: CANVAS.to_owned(),
    }))
    .await;

    let msg = ws.next().await;
    let Message::Close(Some(frame)) = msg else {
        panic!("expected a close frame, got {msg:?}");
    };

    assert_eq!(frame.code, CloseCode::Policy);
}

#[tokio::test]
async fn shutdown_sends_restart_and_returns_ok() {
    let server = TestServer::start().await;
    let mut ws = server.connect().await.unwrap();

    server.shutdown.cancel();

    match timeout(LIMIT, ws.next()).await.unwrap().unwrap().unwrap() {
        Message::Close(Some(frame)) => assert_eq!(frame.code, CloseCode::Restart),
        other => panic!("expected close frame, got {other:?}"),
    }

    timeout(LIMIT, server.handle)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn stalled_handshake_does_not_block_shutdown() {
    let server = TestServer::start().await;
    let mut stalled = TcpStream::connect(server.addr).await.unwrap();
    stalled
        .write_all(b"GET / HTTP/1.1\r\nHost: localhost\r\n")
        .await
        .unwrap(); // headers never finished

    // accept() is FIFO: once this round-trips, `stalled` has been accepted and is mid-handshake
    let mut ws = server.connect().await.unwrap();
    ws.send(Message::text("sync")).await.unwrap();
    timeout(LIMIT, ws.next()).await.unwrap().unwrap().unwrap();

    server.shutdown.cancel();

    timeout(LIMIT, server.handle)
        .await
        .unwrap()
        .expect("shutdown hung")
        .unwrap();

    // pre-upgrade there's no close frame to send; the socket is just dropped
    let mut buf = [0u8; 64];
    let n = timeout(LIMIT, stalled.read(&mut buf))
        .await
        .unwrap()
        .unwrap_or(0);

    assert_eq!(
        n,
        0,
        "expected bare EOF, got {:?}",
        String::from_utf8_lossy(&buf[..n])
    );
}

#[tokio::test]
async fn stalled_handshake_is_dropped_after_timeout() {
    let handshake_timeout = Duration::from_millis(200);
    let server = TestServer::start_with(&[(
        "SERVER_HANDSHAKE_TIMEOUT_SECS",
        &handshake_timeout.as_secs_f64().to_string(),
    )])
    .await;

    let started = Instant::now();
    let mut stalled = TcpStream::connect(server.addr).await.unwrap();
    stalled
        .write_all(b"GET / HTTP/1.1\r\nHost: localhost\r\n")
        .await
        .unwrap(); // headers never finished

    // pre-upgrade there's no close frame to send; the socket is just dropped
    let mut buf = [0u8; 64];
    let n = timeout(LIMIT, stalled.read(&mut buf))
        .await
        .expect("stalled handshake was never dropped")
        .unwrap_or(0);
    let elapsed = started.elapsed();

    assert_eq!(
        n,
        0,
        "expected bare EOF, got {:?}",
        String::from_utf8_lossy(&buf[..n])
    );
    assert!(
        elapsed >= handshake_timeout,
        "dropped after {elapsed:?}, before the {handshake_timeout:?} timeout"
    );
}

#[tokio::test]
async fn non_reading_client_does_not_block_shutdown() {
    let server = TestServer::start_with(&LARGE_MESSAGES).await;
    let mut ws = server.connect().await.unwrap();
    server.authenticate(&mut ws).await;

    let (mut tx, _rx) = ws.split();

    // once our own send stalls, the server has stopped reading: it's stuck mid-reply
    // a `join` at the 64 KiB message limit, answered by a `join_refused` echoing its name
    let request = to_message(&ClientMessage::Join {
        channel: name_filling_join(),
    });
    let mut stalled = false;

    for _ in 0..1000 {
        if timeout(Duration::from_millis(200), tx.send(request.clone()))
            .await
            .is_err()
        {
            stalled = true;
            break;
        }
    }

    assert!(stalled, "buffers never filled; server never got stuck");

    server.shutdown.cancel();

    timeout(LIMIT, server.handle)
        .await
        .unwrap()
        .expect("shutdown hung")
        .unwrap();
}

#[tokio::test]
async fn non_reading_client_is_dropped_after_send_timeout() {
    let send_timeout = Duration::from_millis(500);
    let send_timeout_secs = send_timeout.as_secs_f64().to_string();
    let [max_frame, max_message] = LARGE_MESSAGES;
    let server = TestServer::start_with(&[
        max_frame,
        max_message,
        ("SERVER_SEND_TIMEOUT_SECS", &send_timeout_secs),
    ])
    .await;

    let mut ws = server.connect().await.unwrap();
    server.authenticate(&mut ws).await;

    let (mut tx, mut rx) = ws.split();

    // once our own send stalls, the server has stopped reading: it's stuck mid-reply
    // a `join` at the 64 KiB message limit, answered by a `join_refused` echoing its name
    let request = to_message(&ClientMessage::Join {
        channel: name_filling_join(),
    });
    let mut stuck = false;

    for _ in 0..1000 {
        if !matches!(
            timeout(Duration::from_millis(200), tx.send(request.clone())).await,
            Ok(Ok(()))
        ) {
            stuck = true;
            break;
        }
    }

    assert!(stuck, "buffers never filled; server never got stuck");

    // don't read yet: draining now would unstick the server's send and it'd (rightly) keep us
    tokio::time::sleep(send_timeout * 2).await;

    // buffered replies may still arrive, but the stream must end, and without a close frame
    let dropped = timeout(LIMIT, async {
        while let Some(Ok(msg)) = rx.next().await {
            assert!(
                !msg.is_close(),
                "stuck client shouldn't get a close frame, got {msg:?}"
            );
        }
    })
    .await;

    assert!(dropped.is_ok(), "server never dropped the connection");
}

#[tokio::test]
async fn new_connections_are_refused_while_draining() {
    let server = TestServer::start_with(&LARGE_MESSAGES).await;

    // hold the drain open: a client that stops reading makes its close frame wait `close_timeout`
    let mut ws = server.connect().await.unwrap();
    server.authenticate(&mut ws).await;

    let (mut tx, _rx) = ws.split();
    // a `join` at the 64 KiB message limit, answered by a `join_refused` echoing its name
    let request = to_message(&ClientMessage::Join {
        channel: name_filling_join(),
    });
    let mut stuck = false;

    for _ in 0..1000 {
        if !matches!(
            timeout(Duration::from_millis(200), tx.send(request.clone())).await,
            Ok(Ok(()))
        ) {
            stuck = true;
            break;
        }
    }

    assert!(stuck, "buffers never filled; server never got stuck");

    server.shutdown.cancel();

    // the accept loop sees the cancel almost at once; the drain then takes `close_timeout`
    let refused = timeout(Duration::from_millis(500), async {
        loop {
            match TcpStream::connect(server.addr).await {
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::ConnectionRefused | std::io::ErrorKind::ConnectionReset
                    ) =>
                {
                    break;
                }
                Err(e) => panic!("unexpected connect error: {e}"),
                // accepted into the backlog: the listening socket is still open
                Ok(_) => tokio::time::sleep(Duration::from_millis(10)).await,
            }
        }
    })
    .await;

    assert!(
        !server.handle.is_finished(),
        "drain already over; nothing was checked during it"
    );
    assert!(
        refused.is_ok(),
        "new connections still land in the backlog while draining"
    );

    timeout(LIMIT, server.handle)
        .await
        .expect("shutdown hung")
        .unwrap()
        .unwrap();
}

/// Frame limit 1 KiB, message limit 2 KiB,
/// and a 1 KiB presence ceiling that leaves room for the envelope within the message limit.
const SMALL_LIMITS: [(&str, &str); 3] = [
    ("SERVER_MAX_FRAME_KIB", "1"),
    ("SERVER_MAX_MESSAGE_KIB", "2"),
    ("CHANNEL_MAX_STATE_KIB", "1"),
];

#[tokio::test]
async fn message_at_the_limits_is_answered() {
    let server = TestServer::start_with(&SMALL_LIMITS).await;

    let mut ws = server.connect().await.unwrap();
    server.authenticate(&mut ws).await;

    // a `presence_set` to a channel not joined, padded to exactly the 2 KiB message limit
    let presence_set = |padding: String| {
        Message::text(format!(
            r#"{{"type":"presence_set","channel":"{CANVAS_ID}","payload":{{"padding":"{padding}"}},"epoch":0}}"#
        ))
    };
    let padding = "x".repeat(2048 - presence_set(String::new()).len());
    let Message::Text(text) = presence_set(padding) else {
        unreachable!("presence_set is a text message");
    };
    let (first, second) = text.as_bytes().split_at(1024);

    // two full frames make one full message
    ws.send(Message::Frame(Frame::message(
        first.to_vec(),
        OpCode::Data(Data::Text),
        false,
    )))
    .await
    .unwrap();

    ws.send(Message::Frame(Frame::message(
        second.to_vec(),
        OpCode::Data(Data::Continue),
        true,
    )))
    .await
    .unwrap();

    let msg = timeout(LIMIT, ws.next()).await.unwrap().unwrap().unwrap();

    assert_eq!(
        msg,
        to_message(&ServerMessage::NotAMember {
            channel: CANVAS_ID.to_owned(),
        })
    );
}

#[tokio::test]
async fn oversized_frame_is_closed_as_too_big() {
    let server = TestServer::start_with(&SMALL_LIMITS).await;

    let mut ws = server.connect().await.unwrap();

    ws.send(Message::binary(vec![0; 1024 + 1])).await.unwrap();

    match timeout(LIMIT, ws.next()).await.unwrap().unwrap().unwrap() {
        Message::Close(Some(frame)) => assert_eq!(frame.code, CloseCode::Size),
        other => panic!("expected close frame, got {other:?}"),
    }
}

#[tokio::test]
async fn oversized_message_is_closed_as_too_big() {
    let server = TestServer::start_with(&SMALL_LIMITS).await;

    let mut ws = server.connect().await.unwrap();

    // every frame fits the frame limit; together they don't fit the message limit
    for (len, opcode, is_final) in [
        (1024, OpCode::Data(Data::Binary), false),
        (1024, OpCode::Data(Data::Continue), false),
        (1, OpCode::Data(Data::Continue), true),
    ] {
        ws.send(Message::Frame(Frame::message(
            vec![0; len],
            opcode,
            is_final,
        )))
        .await
        .unwrap();
    }

    match timeout(LIMIT, ws.next()).await.unwrap().unwrap().unwrap() {
        Message::Close(Some(frame)) => assert_eq!(frame.code, CloseCode::Size),
        other => panic!("expected close frame, got {other:?}"),
    }
}

const ONE_SLOT: [(&str, &str); 1] = [("SERVER_MAX_CONNECTIONS", "1")];

#[tokio::test]
async fn full_node_rejects_with_503() {
    let server = TestServer::start_with(&ONE_SLOT).await;
    let _ws = server.connect().await.unwrap();

    assert_rejected(server.connect().await);
}

#[tokio::test]
async fn closed_connection_frees_its_slot() {
    let server = TestServer::start_with(&ONE_SLOT).await;
    let mut ws = server.connect().await.unwrap();

    assert_rejected(server.connect().await);

    ws.close(None).await.unwrap();

    // the rejection above didn't take the slot either
    assert_accepted(server.connect_when_free().await);
}

#[tokio::test]
async fn stalled_handshake_holds_a_slot_until_timeout() {
    let handshake_timeout = Duration::from_millis(200);
    let server = TestServer::start_with(&[
        ONE_SLOT[0],
        (
            "SERVER_HANDSHAKE_TIMEOUT_SECS",
            &handshake_timeout.as_secs_f64().to_string(),
        ),
    ])
    .await;

    // accept() is FIFO: the silent connection is accepted first and takes the slot
    let _stalled = TcpStream::connect(server.addr).await.unwrap();

    assert_rejected(server.connect().await);

    let started = Instant::now();
    assert_accepted(server.connect_when_free().await);

    assert!(
        started.elapsed() < handshake_timeout + LIMIT / 2,
        "slot freed too late: {:?}",
        started.elapsed()
    );
}

#[tokio::test]
async fn stalled_rejection_does_not_block_shutdown() {
    let server = TestServer::start_with(&ONE_SLOT).await;
    let _ws = server.connect().await.unwrap();

    // the node is full: this one is being rejected, and never sends its request
    let _stalled = TcpStream::connect(server.addr).await.unwrap();
    assert_rejected(server.connect().await); // round-trips, so `_stalled` has been accepted

    server.shutdown.cancel();

    timeout(LIMIT, server.handle)
        .await
        .expect("shutdown hung")
        .unwrap()
        .unwrap();
}

/// Pings every 100ms, drops a peer that has been silent for 300ms.
const FAST_PINGS: [(&str, &str); 3] = [
    ("SERVER_PING_INTERVAL_SECS", "0.1"),
    ("SERVER_SEND_TIMEOUT_SECS", "0.15"),
    ("SERVER_PEER_TIMEOUT_SECS", "0.3"),
];

#[tokio::test]
async fn first_ping_comes_after_one_interval() {
    let server = TestServer::start_with(&FAST_PINGS).await;
    let started = Instant::now();
    let mut ws = server.connect().await.unwrap();
    let msg = timeout(LIMIT, ws.next()).await.unwrap().unwrap().unwrap();

    assert!(
        matches!(msg, Message::Ping(_)),
        "expected a ping, got {msg:?}"
    );

    assert!(
        started.elapsed() >= server.config.server.ping_interval(),
        "first ping came before one interval: {:?}",
        started.elapsed()
    );
}

#[tokio::test]
async fn client_answering_pings_stays_connected() {
    let server = TestServer::start_with(&FAST_PINGS).await;
    let mut ws = server.connect().await.unwrap();
    server.authenticate(&mut ws).await;
    let ping_pong_cycles = 4;

    let deadline =
        tokio::time::Instant::now() + server.config.server.peer_timeout() * ping_pong_cycles;
    let mut pings = 0;

    while let Ok(msg) = tokio::time::timeout_at(deadline, ws.next()).await {
        match msg.expect("connection closed").unwrap() {
            Message::Ping(_) => pings += 1,
            other => panic!("expected only pings, got {other:?}"),
        }
    }

    assert!(
        pings >= (ping_pong_cycles - 1),
        "expected regular pings, got {pings}"
    );

    // connection isn't closed bc ping/pong kept it alive
    ws.send(to_message(&ClientMessage::Leave {
        channel: CANVAS_ID.to_owned(),
    }))
    .await
    .unwrap();

    let msg = timeout(LIMIT, async {
        loop {
            match ws.next().await.expect("connection closed").unwrap() {
                Message::Ping(_) => {}
                other => break other,
            }
        }
    })
    .await
    .unwrap();

    assert_eq!(
        msg,
        to_message(&ServerMessage::Left {
            channel: CANVAS_ID.to_owned()
        })
    );
}

#[tokio::test]
async fn client_not_answering_pings_is_dropped_after_peer_timeout() {
    let server = TestServer::start_with(&[ONE_SLOT.as_slice(), &FAST_PINGS].concat()).await;
    let started = Instant::now();

    let mut ws = server.connect().await.unwrap();
    assert_accepted(server.connect_when_free().await);

    let freed_after = started.elapsed();
    let peer_timeout = server.config.server.peer_timeout();
    let double_peer_timeout = peer_timeout * 2;

    assert!(
        (peer_timeout..double_peer_timeout).contains(&freed_after),
        "expected the drop between {peer_timeout:?} and {double_peer_timeout:?}, got {freed_after:?}",
    );

    // check all the buffered messages, we shall not find a close frame among them
    let ended = timeout(LIMIT, async {
        while let Some(Ok(msg)) = ws.next().await {
            assert!(
                !msg.is_close(),
                "silent client shouldn't get a close frame, got {msg:?}"
            );
        }
    })
    .await;

    assert!(ended.is_ok(), "the silent client's stream never ended");
}

#[tokio::test]
async fn client_pausing_within_send_timeout_gets_every_reply() {
    // about 16 MiB, more than the socket buffers hold: the node's send stalls during the pause;
    // fewer than the outbox holds, so the node never waits for room in it
    const EXPECTED_REPLIES_COUNT: usize = 250;

    let join_message = to_message(&ClientMessage::Join {
        channel: name_filling_join(),
    });

    for (ping_interval, send_timeout, peer_timeout) in [("25", "10", "60"), ("0.5", "2", "3")] {
        let [max_frame, max_message] = LARGE_MESSAGES;
        let server = TestServer::start_with(&[
            max_frame,
            max_message,
            ("SERVER_MAX_MESSAGE_BURST", "1000"),
            ("SERVER_PING_INTERVAL_SECS", ping_interval),
            ("SERVER_SEND_TIMEOUT_SECS", send_timeout),
            ("SERVER_PEER_TIMEOUT_SECS", peer_timeout),
        ])
        .await;

        let mut ws = server.connect().await.unwrap();
        server.authenticate(&mut ws).await;

        for _ in 0..EXPECTED_REPLIES_COUNT {
            timeout(LIMIT, ws.send(join_message.clone()))
                .await
                .expect("the node stopped reading requests")
                .unwrap();
        }

        tokio::time::sleep(Duration::from_secs(1)).await;

        // reading also answers the server's pings
        let mut replies_count = 0;
        while replies_count < EXPECTED_REPLIES_COUNT {
            match timeout(LIMIT, ws.next()).await.expect("replies stalled") {
                Some(Ok(Message::Text(_))) => replies_count += 1,
                Some(Ok(Message::Ping(_))) => {}
                _ => break,
            }
        }

        assert_eq!(
            replies_count, EXPECTED_REPLIES_COUNT,
            "dropped with a ping every {ping_interval}s, a {send_timeout}s send timeout and a {peer_timeout}s peer timeout"
        );
    }
}

#[tokio::test]
async fn client_answering_pings_outlasts_request_longer_than_peer_timeout() {
    let server = TestServer::start_with(&FAST_PINGS).await;
    let request_time = server.config.server.peer_timeout() * 2;

    let mut ws = server.connect().await.unwrap();
    server.authenticate(&mut ws).await;

    // To find a satisfing number of rounds we need to use the formula:
    // M = (S / B) ^ N, or
    // N = ln(M) / ln(S / B), or

    //  where:
    //  - N = number of rounds
    //  - M = chance that the test misses the bug
    //  - S = starting branches from which the pong wins (2)
    //  - B = all branches in the select! (6)
    //
    //  2/6 could be simplified as 1/3
    //
    //  ┌────────┬─────────────────┬────────┐
    //  │ N      │ (S / B) ^ N     │ M      │
    //  ├────────┼─────────────────┼────────┤
    //  │ 1      │ 1/3             │ 33%    │
    //  ├────────┼─────────────────┼────────┤
    //  │ 2      │ (1/3)^2 = 1/9   │ 11%    │
    //  ├────────┼─────────────────┼────────┤
    //  │ 3      │ (1/3)^3 = 1/27  │ 4%     │
    //  ├────────┼─────────────────┼────────┤
    //  │ 5      │ (1/3)^5 = 1/243 │ 0.4%   │
    //  └────────┴─────────────────┴────────┘
    //
    // chance to miss the bug that less than 1% is good enough
    for round in 0..5 {
        // a `join` queries Redis, so it takes as long as the pause
        // double the time a server waits for the pong
        server.redis().pause(request_time).await;

        ws.send(to_message(&ClientMessage::Join {
            channel: format!("canvas:{round}"),
        }))
        .await
        .unwrap();

        // reading also answers the server's pings
        let mut pings = 0;
        let joined = timeout(LIMIT, async {
            loop {
                match ws.next().await {
                    Some(Ok(Message::Ping(_))) => pings += 1,
                    Some(Ok(msg @ Message::Text(_))) => break msg,
                    other => panic!("dropped in round {round} after {pings} pings: {other:?}"),
                }
            }
        })
        .await
        .expect("no reply to `join`");

        assert!(
            joined.to_text().unwrap().contains(r#""joined""#),
            "expected `joined`, got {joined:?}"
        );
        assert!(pings > 1, "the request was too short: {pings} pings");
    }
}

#[tokio::test]
async fn compression_is_never_negotiated() {
    let server = TestServer::start().await;
    let mut request = server.url().into_client_request().unwrap();
    request.headers_mut().insert(
        "Sec-WebSocket-Extensions",
        HeaderValue::from_static("permessage-deflate; client_max_window_bits"),
    );

    let (_ws, response) = timeout(LIMIT, tokio_tungstenite::connect_async(request))
        .await
        .unwrap()
        .unwrap();

    // the server accepts an extension by naming it in its response; it must name none
    assert_eq!(
        response.headers().get("Sec-WebSocket-Extensions"),
        None,
        "server accepted an extension"
    );
}

#[tokio::test]
async fn shutdown_reaches_a_throttled_client() {
    // two tokens, one for `auth` and one for the first `leave`, then one per second:
    // the second `leave` waits a full second to be read
    let server = TestServer::start_with(&[
        ("SERVER_MAX_MESSAGE_BURST", "2"),
        ("SERVER_MAX_MESSAGES_PER_SEC", "1"),
    ])
    .await;

    let token_interval = server.config.server.message_token_interval();
    let mut ws = server.connect().await.unwrap();
    server.authenticate(&mut ws).await;

    ws.send(to_message(&ClientMessage::Leave {
        channel: format!("{:022}", 1),
    }))
    .await
    .unwrap();
    ws.send(to_message(&ClientMessage::Leave {
        channel: format!("{:022}", 2),
    }))
    .await
    .unwrap();
    let msg = timeout(LIMIT, ws.next()).await.unwrap().unwrap().unwrap();
    assert_eq!(
        msg,
        to_message(&ServerMessage::Left {
            channel: format!("{:022}", 1)
        })
    );

    // the server now waits for a token before reading the second `leave`
    let started = Instant::now();
    server.shutdown.cancel();

    // an answer to the second `leave` here would mean the client was never throttled
    match timeout(LIMIT, ws.next()).await.unwrap().unwrap().unwrap() {
        Message::Close(Some(frame)) => assert_eq!(frame.code, CloseCode::Restart),
        other => panic!("expected close frame, got {other:?}"),
    }

    let elapsed = started.elapsed();
    assert!(
        elapsed < token_interval,
        "close arrived after {elapsed:?}: shutdown waited for the {token_interval:?} token"
    );
}

#[tokio::test]
async fn burst_above_the_limit_arrives_in_full_but_later() {
    let server = TestServer::start_with(&[
        ("SERVER_MAX_MESSAGE_BURST", "3"),
        ("SERVER_MAX_MESSAGES_PER_SEC", "20"),
    ])
    .await;

    let burst = server.config.server.max_message_burst();
    let token_interval = server.config.server.message_token_interval();
    let extra = 10;
    let mut ws = client(&server).await;

    let started = Instant::now();
    for i in 0..burst + extra {
        ws.send(to_message(&ClientMessage::Leave {
            channel: format!("{i:022}"),
        }))
        .await;
    }

    // every message is answered, in order: nothing dropped, nothing closed
    for i in 0..burst + extra {
        assert_eq!(
            ws.next().await,
            to_message(&ServerMessage::Left {
                channel: format!("{i:022}")
            })
        );
    }

    // the burst goes through at once, each extra message waits for its own token
    let elapsed = started.elapsed();
    let throttled_for = token_interval * extra;
    assert!(
        elapsed >= throttled_for,
        "all answered after {elapsed:?}, expected at least {throttled_for:?} of throttling"
    );
}

/// A `leave` of the channel `{n:022}`, an id no connection is in: answered with `left` alone.
fn leave(n: u32) -> ClientMessage {
    ClientMessage::Leave {
        channel: format!("{n:022}"),
    }
}

fn left(n: u32) -> Message {
    to_message(&ServerMessage::Left {
        channel: format!("{n:022}"),
    })
}

/// `msgs` as one WebSocket message: a JSON array.
fn batch(msgs: &[ClientMessage]) -> Message {
    Message::text(serde_json::to_string(msgs).unwrap())
}

#[tokio::test]
async fn client_batch_is_handled_in_order() {
    let server = TestServer::start().await;
    let mut ws = client(&server).await;

    ws.send(batch(&[leave(0), leave(1), leave(2)])).await;

    for n in 0..3 {
        assert_eq!(ws.next().await, left(n));
    }
    ws.assert_nothing_more().await;
}

#[tokio::test]
async fn client_batch_of_one_is_handled_as_its_message() {
    let server = TestServer::start().await;
    let mut ws = client(&server).await;

    ws.send(batch(&[ClientMessage::Join {
        channel: CANVAS.to_owned(),
    }]))
    .await;

    assert_eq!(
        ws.next().await,
        to_message(&ServerMessage::Joined {
            channel: CANVAS.to_owned(),
            id: CANVAS_ID.to_owned(),
        })
    );
    ws.assert_nothing_more().await;
}

#[tokio::test]
async fn invalid_client_batch_closes_connection_before_handling_any_of_it() {
    let valid = serde_json::to_string(&leave(0)).unwrap();

    for text in [
        "[]".to_owned(),
        format!(r#"[{valid},{{"type":"echo"}}]"#),
        format!("[{valid},[{valid}]]"),
        format!("[{valid},42]"),
    ] {
        let server = TestServer::start().await;
        let mut ws = client(&server).await;

        ws.send(Message::text(text.as_str())).await;

        // no `left` before the close: the valid `leave` isn't handled either
        match ws.next().await {
            Message::Close(Some(frame)) => {
                assert_eq!(frame.code, CloseCode::Unsupported, "{text}");
            }
            other => panic!("{text}: expected a close frame, got {other:?}"),
        }
    }
}

#[tokio::test]
async fn every_message_in_client_batch_costs_token() {
    let server = TestServer::start_with(&[
        ("SERVER_MAX_MESSAGE_BURST", "3"),
        ("SERVER_MAX_MESSAGES_PER_SEC", "20"),
    ])
    .await;

    let burst = server.config.server.max_message_burst();
    let token_interval = server.config.server.message_token_interval();
    let extra = 10;
    let mut ws = client(&server).await;

    let started = Instant::now();
    ws.send(batch(&(0..burst + extra).map(leave).collect::<Vec<_>>()))
        .await;

    for n in 0..burst + extra {
        assert_eq!(ws.next().await, left(n));
    }

    // one WebSocket message, yet each `leave` past the burst waits for its own token
    let elapsed = started.elapsed();
    let throttled_for = token_interval * extra;
    assert!(
        elapsed >= throttled_for,
        "all answered after {elapsed:?}, expected at least {throttled_for:?} of throttling"
    );
}

#[tokio::test]
async fn client_batch_over_message_limit_is_closed_as_too_big() {
    let server = TestServer::start_with(&SMALL_LIMITS).await;
    let mut ws = server.connect().await.unwrap();
    server.authenticate(&mut ws).await;

    // each `leave` is about 50 bytes; together they pass the 2 KiB message limit
    let Message::Text(text) = batch(&(0..60).map(leave).collect::<Vec<_>>()) else {
        unreachable!("a batch is a text message");
    };
    let frames: Vec<_> = text.as_bytes().chunks(1024).collect();

    // every frame fits the 1 KiB frame limit
    for (i, frame) in frames.iter().enumerate() {
        let opcode = if i == 0 {
            OpCode::Data(Data::Text)
        } else {
            OpCode::Data(Data::Continue)
        };

        ws.send(Message::Frame(Frame::message(
            frame.to_vec(),
            opcode,
            i == frames.len() - 1,
        )))
        .await
        .unwrap();
    }

    match timeout(LIMIT, ws.next()).await.unwrap().unwrap().unwrap() {
        Message::Close(Some(frame)) => assert_eq!(frame.code, CloseCode::Size),
        other => panic!("expected close frame, got {other:?}"),
    }
}

#[tokio::test]
async fn throttled_client_outlasting_the_peer_timeout_stays_connected() {
    // one read every 50 ms once throttled, well within the 0.3 s peer timeout,
    // and faster than the pings, whose pongs cost a token too
    let server = TestServer::start_with(
        &[
            FAST_PINGS.as_slice(),
            &[
                ("SERVER_MAX_MESSAGE_BURST", "1"),
                ("SERVER_MAX_MESSAGES_PER_SEC", "20"),
            ],
        ]
        .concat(),
    )
    .await;

    let messages = 21; // 20 throttled reads: 1 s, more than three peer timeouts
    let mut ws = server.connect().await.unwrap();
    server.authenticate(&mut ws).await;

    let started = Instant::now();
    for i in 0..messages {
        ws.send(to_message(&ClientMessage::Leave {
            channel: format!("{i:022}"),
        }))
        .await
        .unwrap();
    }

    // reading also answers the server's pings
    let mut answers = 0;
    timeout(LIMIT, async {
        while answers < messages {
            match ws.next().await.expect("connection closed").unwrap() {
                Message::Ping(_) => {}
                msg => {
                    assert_eq!(
                        msg,
                        to_message(&ServerMessage::Left {
                            channel: format!("{answers:022}")
                        })
                    );
                    answers += 1;
                }
            }
        }
    })
    .await
    .expect("not every message was answered");

    // the client was throttled for longer than the peer timeout, and wasn't dropped
    let elapsed = started.elapsed();
    let peer_timeout = server.config.server.peer_timeout();
    assert!(
        elapsed > peer_timeout,
        "throttled for only {elapsed:?}, not past the {peer_timeout:?} peer timeout"
    );
}
