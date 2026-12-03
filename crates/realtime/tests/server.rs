#![allow(clippy::unwrap_used, clippy::expect_used)]
mod helpers;

use futures_util::{SinkExt, StreamExt};
use helpers::{Client, TestServer, assert_accepted, assert_rejected, echo};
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

/// How long a client must hear nothing for a test to conclude nothing is coming.
const QUIET: Duration = Duration::from_millis(300);

/// `canvas:42` in the test app: its id, as `joined` gives it, and the NATS subject the node follows.
const CANVAS_ID: &str = "T0nMGF0mGukMGIjoa3GBYQ";
const CANVAS_SUBJECT: &str = "ch.app.T0nMGF0mGukMGIjoa3GBYQ";

/// Joins `canvas:42`, and waits for `joined`.
async fn join_canvas(ws: &mut Client) {
    ws.send(Message::text(r#"{"type":"join","channel":"canvas:42"}"#))
        .await
        .unwrap();

    assert_eq!(
        next_message(ws).await,
        Message::text(format!(
            r#"{{"type":"joined","channel":"canvas:42","as":"{CANVAS_ID}"}}"#
        ))
    );
}

/// Leaves `canvas:42`, and waits for `left`.
async fn leave_canvas(ws: &mut Client) {
    ws.send(Message::text(format!(
        r#"{{"type":"leave","channel":"{CANVAS_ID}"}}"#
    )))
    .await
    .unwrap();

    assert_eq!(
        next_message(ws).await,
        Message::text(format!(r#"{{"type":"left","channel":"{CANVAS_ID}"}}"#))
    );
}

/// The next message from the node, within `LIMIT`.
async fn next_message(ws: &mut Client) -> Message {
    timeout(LIMIT, ws.next())
        .await
        .expect("no message from the node")
        .expect("the connection closed")
        .unwrap()
}

/// Asserts the node sends nothing more for a while.
async fn assert_nothing_more(ws: &mut Client) {
    if let Ok(msg) = timeout(QUIET, ws.next()).await {
        panic!("expected nothing more, got {msg:?}");
    }
}

#[tokio::test]
async fn echoes_text() {
    let server = TestServer::start().await;
    let mut ws = server.connect().await.unwrap();
    server.authenticate(&mut ws).await;

    ws.send(Message::text("hello")).await.unwrap();
    let msg = timeout(LIMIT, ws.next()).await.unwrap().unwrap().unwrap();

    assert_eq!(msg, echo("hello"));
}

#[tokio::test]
async fn join_replies_with_the_channel_id() {
    let server = TestServer::start().await;
    let mut ws = server.connect().await.unwrap();
    server.authenticate(&mut ws).await;

    ws.send(Message::text(r#"{"type":"join","channel":"canvas:42"}"#))
        .await
        .unwrap();

    let msg = timeout(LIMIT, ws.next()).await.unwrap().unwrap().unwrap();

    assert_eq!(
        msg,
        Message::text(r#"{"type":"joined","channel":"canvas:42","as":"T0nMGF0mGukMGIjoa3GBYQ"}"#)
    );
}

#[tokio::test]
async fn joining_a_new_channel_while_nats_is_away_fails_at_once() {
    // long enough that a join waiting for NATS can't be mistaken for one that failed at once
    let mut server = TestServer::start_with(&[("NATS_SUBSCRIBE_TIMEOUT_SECS", "30")]).await;
    let mut ws = server.connect().await.unwrap();
    server.authenticate(&mut ws).await;

    server.remove_nats().await;

    ws.send(Message::text(r#"{"type":"join","channel":"canvas:42"}"#))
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
    let mut alice = server.connect().await.unwrap();
    let mut bob = server.connect().await.unwrap();
    server.authenticate(&mut alice).await;
    server.authenticate(&mut bob).await;
    join_canvas(&mut alice).await;
    join_canvas(&mut bob).await;

    server.publish(CANVAS_SUBJECT, r#"{"n":1}"#).await;

    for ws in [&mut alice, &mut bob] {
        assert_eq!(next_message(ws).await, Message::text(r#"{"n":1}"#));
        assert_nothing_more(ws).await;
    }
}

#[tokio::test]
async fn members_of_a_channel_share_the_node_s_subscription() {
    let server = TestServer::start().await;
    let mut alice = server.connect().await.unwrap();
    let mut bob = server.connect().await.unwrap();
    server.authenticate(&mut alice).await;
    server.authenticate(&mut bob).await;

    join_canvas(&mut alice).await;
    join_canvas(&mut bob).await;

    server.wait_for_subscriptions(CANVAS_SUBJECT, 1).await;
}

#[tokio::test]
async fn nothing_about_a_channel_follows_left() {
    let server = TestServer::start().await;
    let mut ws = server.connect().await.unwrap();
    server.authenticate(&mut ws).await;
    join_canvas(&mut ws).await;

    leave_canvas(&mut ws).await;
    server.publish(CANVAS_SUBJECT, r#"{"n":1}"#).await;

    assert_nothing_more(&mut ws).await;
}

#[tokio::test]
async fn leaving_a_channel_never_joined_is_answered_with_left() {
    let server = TestServer::start().await;
    let mut ws = server.connect().await.unwrap();
    server.authenticate(&mut ws).await;

    leave_canvas(&mut ws).await;
}

#[tokio::test]
async fn the_last_member_leaving_ends_the_subscription() {
    let server = TestServer::start().await;
    let mut ws = server.connect().await.unwrap();
    server.authenticate(&mut ws).await;
    join_canvas(&mut ws).await;
    server.wait_for_subscriptions(CANVAS_SUBJECT, 1).await;

    leave_canvas(&mut ws).await;
    server.wait_for_subscriptions(CANVAS_SUBJECT, 0).await;

    // the channel can be joined again, on a fresh subscription
    join_canvas(&mut ws).await;
    server.publish(CANVAS_SUBJECT, r#"{"n":1}"#).await;

    assert_eq!(next_message(&mut ws).await, Message::text(r#"{"n":1}"#));
}

#[tokio::test]
async fn closing_a_connection_leaves_its_channels() {
    let server = TestServer::start().await;
    let mut alice = server.connect().await.unwrap();
    let mut bob = server.connect().await.unwrap();
    server.authenticate(&mut alice).await;
    server.authenticate(&mut bob).await;
    join_canvas(&mut alice).await;
    join_canvas(&mut bob).await;

    alice.close(None).await.unwrap();
    drop(alice);

    server.publish(CANVAS_SUBJECT, r#"{"n":1}"#).await;
    assert_eq!(next_message(&mut bob).await, Message::text(r#"{"n":1}"#));

    // if alice were still a member, bob leaving wouldn't end the subscription
    leave_canvas(&mut bob).await;
    server.wait_for_subscriptions(CANVAS_SUBJECT, 0).await;
}

#[tokio::test]
async fn a_member_that_stops_reading_is_dropped_and_the_others_keep_receiving() {
    const MESSAGES: usize = 1000;

    let server = TestServer::start_with(&[
        ("SERVER_MAX_OUTBOX_MESSAGES", "32"),
        // only a full outbox may drop the slow member in time, not a write timing out
        ("SERVER_SEND_TIMEOUT_SECS", "60"),
    ])
    .await;

    let mut slow = server.connect().await.unwrap();
    let mut fast = server.connect().await.unwrap();
    server.authenticate(&mut slow).await;
    server.authenticate(&mut fast).await;
    join_canvas(&mut slow).await;
    join_canvas(&mut fast).await;

    let reader = tokio::spawn(async move {
        for received in 0..MESSAGES {
            match timeout(LIMIT, fast.next()).await {
                Ok(Some(Ok(Message::Text(_)))) => {}
                other => panic!("the fast member stopped receiving after {received}: {other:?}"),
            }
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

    // never read from: if it were still a member, the channel would outlive the fast member leaving
    leave_canvas(&mut fast).await;
    server.wait_for_subscriptions(CANVAS_SUBJECT, 0).await;

    drop(slow);
}

#[tokio::test]
async fn join_with_an_empty_name_is_refused() {
    let server = TestServer::start().await;
    let mut ws = server.connect().await.unwrap();
    server.authenticate(&mut ws).await;

    ws.send(Message::text(r#"{"type":"join","channel":""}"#))
        .await
        .unwrap();

    let msg = timeout(LIMIT, ws.next()).await.unwrap().unwrap().unwrap();

    assert_eq!(
        msg,
        Message::text(
            r#"{"type":"error","channel":"","code":"invalid_channel_name","message":"channel name is empty"}"#
        )
    );
}

#[tokio::test]
async fn join_before_authenticating_closes_with_policy_violation() {
    let server = TestServer::start().await;
    let mut ws = server.connect().await.unwrap();

    ws.send(Message::text(r#"{"type":"join","channel":"canvas:42"}"#))
        .await
        .unwrap();

    let msg = timeout(LIMIT, ws.next()).await.unwrap().unwrap().unwrap();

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
    let server = TestServer::start().await;
    let mut ws = server.connect().await.unwrap();
    server.authenticate(&mut ws).await;

    let (mut tx, _rx) = ws.split();

    // once our own send stalls, the server has stopped reading: it's stuck mid-echo
    let payload = "x".repeat(64 * 1024);
    let mut stalled = false;

    for _ in 0..1000 {
        if timeout(
            Duration::from_millis(200),
            tx.send(Message::text(payload.clone())),
        )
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
    let server = TestServer::start_with(&[(
        "SERVER_SEND_TIMEOUT_SECS",
        &send_timeout.as_secs_f64().to_string(),
    )])
    .await;

    let mut ws = server.connect().await.unwrap();
    server.authenticate(&mut ws).await;

    let (mut tx, mut rx) = ws.split();

    // once our own send stalls, the server has stopped reading: it's stuck mid-echo
    let payload = "x".repeat(64 * 1024);
    let mut stalled = false;

    for _ in 0..1000 {
        if timeout(
            Duration::from_millis(200),
            tx.send(Message::text(payload.clone())),
        )
        .await
        .is_err()
        {
            stalled = true;
            break;
        }
    }

    assert!(stalled, "buffers never filled; server never got stuck");

    // don't read yet: draining now would unstick the server's send and it'd (rightly) keep us
    tokio::time::sleep(send_timeout * 2).await;

    // buffered echoes may still arrive, but the stream must end, and without a close frame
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
    let server = TestServer::start().await;

    // hold the drain open: a client that stops reading makes its close frame wait `close_timeout`
    let mut ws = server.connect().await.unwrap();
    server.authenticate(&mut ws).await;

    let (mut tx, _rx) = ws.split();
    let payload = "x".repeat(64 * 1024);
    let mut stalled = false;

    for _ in 0..1000 {
        if timeout(
            Duration::from_millis(200),
            tx.send(Message::text(payload.clone())),
        )
        .await
        .is_err()
        {
            stalled = true;
            break;
        }
    }

    assert!(stalled, "buffers never filled; server never got stuck");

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

/// Frame limit 1 KiB, message limit 2 KiB.
const SMALL_LIMITS: [(&str, &str); 2] = [
    ("SERVER_MAX_FRAME_KIB", "1"),
    ("SERVER_MAX_MESSAGE_KIB", "2"),
];

#[tokio::test]
async fn message_at_the_limits_is_echoed() {
    let server = TestServer::start_with(&SMALL_LIMITS).await;

    let mut ws = server.connect().await.unwrap();
    server.authenticate(&mut ws).await;

    // two full frames make one full message
    ws.send(Message::Frame(Frame::message(
        vec![b'x'; 1024],
        OpCode::Data(Data::Text),
        false,
    )))
    .await
    .unwrap();

    ws.send(Message::Frame(Frame::message(
        vec![b'x'; 1024],
        OpCode::Data(Data::Continue),
        true,
    )))
    .await
    .unwrap();

    let msg = timeout(LIMIT, ws.next()).await.unwrap().unwrap().unwrap();

    assert_eq!(msg, echo(&"x".repeat(2048)));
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
const FAST_PINGS: [(&str, &str); 2] = [
    ("SERVER_PING_INTERVAL_SECS", "0.1"),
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
    ws.send(Message::text("still here")).await.unwrap();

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

    assert_eq!(msg, echo("still here"));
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
    // two tokens, one for `auth` and one for "first", then one per second:
    // the second message waits a full second to be read
    let server = TestServer::start_with(&[
        ("SERVER_MAX_MESSAGE_BURST", "2"),
        ("SERVER_MAX_MESSAGES_PER_SEC", "1"),
    ])
    .await;

    let token_interval = server.config.server.message_token_interval();
    let mut ws = server.connect().await.unwrap();
    server.authenticate(&mut ws).await;

    ws.send(Message::text("first")).await.unwrap();
    ws.send(Message::text("second")).await.unwrap();
    let msg = timeout(LIMIT, ws.next()).await.unwrap().unwrap().unwrap();
    assert_eq!(msg, echo("first"));

    // the server now waits for a token before reading "second"
    let started = Instant::now();
    server.shutdown.cancel();

    // an echo of "second" here would mean the client was never throttled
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
    let mut ws = server.connect().await.unwrap();
    server.authenticate(&mut ws).await;

    let started = Instant::now();
    for i in 0..burst + extra {
        ws.send(Message::text(i.to_string())).await.unwrap();
    }

    // every message comes back, in order: nothing dropped, nothing closed
    for i in 0..burst + extra {
        let msg = timeout(LIMIT, ws.next()).await.unwrap().unwrap().unwrap();
        assert_eq!(msg, echo(&i.to_string()));
    }

    // the burst goes through at once, each extra message waits for its own token
    let elapsed = started.elapsed();
    let throttled_for = token_interval * extra;
    assert!(
        elapsed >= throttled_for,
        "all echoed after {elapsed:?}, expected at least {throttled_for:?} of throttling"
    );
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
        ws.send(Message::text(i.to_string())).await.unwrap();
    }

    // reading also answers the server's pings
    let mut echoes = 0;
    timeout(LIMIT, async {
        while echoes < messages {
            match ws.next().await.expect("connection closed").unwrap() {
                Message::Ping(_) => {}
                msg => {
                    assert_eq!(msg, echo(&echoes.to_string()));
                    echoes += 1;
                }
            }
        }
    })
    .await
    .expect("not every message came back");

    // the client was throttled for longer than the peer timeout, and wasn't dropped
    let elapsed = started.elapsed();
    let peer_timeout = server.config.server.peer_timeout();
    assert!(
        elapsed > peer_timeout,
        "throttled for only {elapsed:?}, not past the {peer_timeout:?} peer timeout"
    );
}
