use std::panic::AssertUnwindSafe;

use anyhow::anyhow;
use futures_util::FutureExt;
use protocol::StatusCode;
use tokio::{net::TcpStream, time::Instant};
use tokio_tungstenite::tungstenite::Message;
use tokio_util::{bytes::Bytes, sync::CancellationToken};
use tracing::{debug, error};

use crate::{
    auth::jwks::Keyring,
    config::ServerConfig,
    server::{
        auth_state::AuthState,
        channels::registry::Registry,
        exit::Exit,
        inbox::Inbox,
        outbox::{self, Outbox},
        router::{self, Ctx},
        transport::{Reader, Transport, Writer},
    },
};

pub(super) async fn handle_connection(
    stream: TcpStream,
    config: &'static ServerConfig,
    keyring: &mut Keyring,
    registry: &Registry,
    shutdown_token: CancellationToken,
) -> anyhow::Result<()> {
    let Some((reader, mut writer)) =
        Transport::accept(stream, config, shutdown_token.clone()).await?
    else {
        // shutdown started during the handshake: nothing to serve
        return Ok(());
    };

    debug!("connection opened");

    let exit = connection_loop(
        reader,
        &mut writer,
        config,
        keyring,
        registry,
        shutdown_token,
    )
    .await;

    let outcome = match exit {
        Exit::ClientClosed => Ok(()),
        Exit::Drop(e) => Err(e),
        Exit::Close { code, cause } => {
            if let Err(e) = writer.close(code).await {
                debug!("{e:#}");
            }

            cause.map_or(Ok(()), Err)
        }
    };

    debug!("connection closed");

    outcome
}

async fn connection_loop(
    reader: Reader,
    writer: &mut Writer,
    config: &'static ServerConfig,
    keyring: &mut Keyring,
    registry: &Registry,
    shutdown_token: CancellationToken,
) -> Exit {
    let mut auth_state = AuthState::WaitingRoom;
    let (outbox, inbox) = outbox::channel(
        config.max_outbox_messages(),
        config.max_outgoing_message_bytes(),
        config.send_timeout(),
    );

    let outcome = AssertUnwindSafe(async {
        tokio::select! {
            exit = reader_loop(reader, config, keyring, registry, &outbox, &mut auth_state, shutdown_token) => exit,
            exit = writer_loop(writer, inbox, config) => exit,
        }
    })
    .catch_unwind()
    .await;

    // on every way out of either loop, a panic included
    if let AuthState::Authenticated {
        session, conn_id, ..
    } = &auth_state
    {
        registry
            .leave_all(session.app_id(), session.user_id(), conn_id)
            .await;
    }

    outcome.unwrap_or_else(|_| {
        let e = anyhow!("connection task panicked");
        error!("{e:#}");
        Exit::Drop(e)
    })
}

/// Handles incoming messages and key changes from [`Keyring::changed`].
/// Ends on timeouts, shutdown or when handling a message or a key change fails.
async fn reader_loop(
    mut reader: Reader,
    config: &'static ServerConfig,
    keyring: &mut Keyring,
    registry: &Registry,
    outbox: &Outbox,
    auth_state: &mut AuthState,
    shutdown_token: CancellationToken,
) -> Exit {
    let mut peer_is_silent_since = Instant::now();
    let deadline = Instant::now() + config.waiting_room_timeout();

    // drops current connection
    let drop_connection_token = CancellationToken::new();

    loop {
        tokio::select! {
            () = shutdown_token.cancelled() => break Exit::restart(),
            () = drop_connection_token.cancelled() => {
                break Exit::Drop(anyhow!("an update found the outbox full: the client reads too slowly"))
            }
            () = tokio::time::sleep_until(peer_is_silent_since + config.peer_timeout()) => {
                break Exit::Drop(anyhow!("peer timed out, no data or pong"))
            }
            () = tokio::time::sleep_until(match &*auth_state {
                AuthState::WaitingRoom | AuthState::PendingToken(_) => deadline,
                AuthState::Authenticated { session, .. } => session.expires_at(),
            }) => break match &*auth_state {
                AuthState::WaitingRoom => Exit::close(
                    StatusCode::AuthTimeout,
                    anyhow!("no auth message within the waiting room's time limit")
                ),
                // the client did send a token: it's its key that wasn't found in time
                AuthState::PendingToken(_) => Exit::close(
                    StatusCode::UnknownKey,
                    anyhow!("the token's key wasn't found within the waiting room's time limit")
                ),
                AuthState::Authenticated { .. } => Exit::close(
                    StatusCode::TokenExpired,
                    anyhow!("token expired without a renewal")
                ),
            },
            incoming = reader.recv() => {
                match incoming {
                    Ok(Some(msg)) => {
                        let mut ctx = Ctx::new(&mut *auth_state, keyring, registry, outbox, &drop_connection_token);
                        if let Err(exit) = router::route(msg, &mut ctx).await {
                            break exit;
                        }
                    },
                    Ok(None) => {}, // ping/pong/close
                    Err(exit) => break exit,
                }

                peer_is_silent_since = Instant::now();
            }
            Some(keys) = keyring.changed() => {
                let started_at = Instant::now();
                let mut ctx = Ctx::new(&mut *auth_state, keyring, registry, outbox, &drop_connection_token);

                if let Err(e) = router::keys_changed(&mut ctx, &keys).await {
                    break e;
                }

                // compensate spent time on the key rotation,
                // if it takes too long we shall not disconnect the client it isn't their fault
                peer_is_silent_since += started_at.elapsed();
            }
        }
    }
}

/// Sends whatever `inbox` holds to the socket, FIFO,
/// with messages that are already waiting batched together by [`Inbox::next_frame`].
/// A due ping goes out ahead of them.
/// Ends only when a [`Writer::send`] call fails.
async fn writer_loop(writer: &mut Writer, mut inbox: Inbox, config: &'static ServerConfig) -> Exit {
    let period = config.ping_interval();
    let mut ping_interval = tokio::time::interval_at(Instant::now() + period, period);
    ping_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    loop {
        tokio::select! {
            // prioritize pings over inbox
            biased;

            // pings keep a silent connection alive:
            // the peer's pongs work as a heartbeat in `reader_loop`
            _ = ping_interval.tick() => {
                if let Err(e) = writer.send(Message::Ping(Bytes::new())).await {
                    break Exit::from(e);
                }
            }
            Some(text) = inbox.next_frame() => {
                if let Err(e) = writer.send(Message::Text(text)).await {
                    break Exit::from(e);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use cfg::load_config;
    use futures_util::StreamExt;
    use tokio::{
        net::{TcpListener, TcpStream},
        time::timeout,
    };
    use tokio_tungstenite::tungstenite::{Message, Utf8Bytes};
    use tokio_util::sync::CancellationToken;

    use super::writer_loop;
    use crate::{
        config::ServerConfig,
        server::{outbox, transport::Transport},
    };

    /// Messages of 60 KiB each, about 15 MiB in all: more than the socket buffers hold.
    const MESSAGES: usize = 256;
    const MESSAGE_BYTES: usize = 60 * 1024;

    /// How many messages reach the client between a ping falling due during a stalled send and the ping itself,
    /// past the ones already sent by then.
    async fn messages_ahead_of_due_ping(config: &'static ServerConfig) -> usize {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let (client, server) = tokio::join!(
            async {
                let stream = TcpStream::connect(addr).await.unwrap();
                tokio_tungstenite::client_async(format!("ws://{addr}"), stream)
                    .await
                    .unwrap()
            },
            async {
                let (stream, _) = listener.accept().await.unwrap();
                Transport::accept(stream, config, CancellationToken::new())
                    .await
                    .unwrap()
                    .unwrap()
            },
        );
        let (mut client, _) = client;
        let (_reader, mut writer) = server;

        // two messages don't fit in one frame, so each goes out alone
        let (outbox, inbox) = outbox::channel(
            MESSAGES,
            config.max_outgoing_message_bytes(),
            config.send_timeout(),
        );
        let text = Utf8Bytes::from("x".repeat(MESSAGE_BYTES));
        for _ in 0..MESSAGES {
            outbox.try_send_serialized(text.clone()).unwrap();
        }

        let mut writer_loop = std::pin::pin!(writer_loop(&mut writer, inbox, config));

        // nobody reads: the socket buffers fill, and a send stalls
        assert!(
            timeout(Duration::from_millis(200), &mut writer_loop)
                .await
                .is_err(),
            "the writer ended"
        );
        assert!(outbox.queued() > 0, "no send stalled");

        // the inbox takes one message ahead of the frame being sent, to see if they fit together
        let sent = MESSAGES - outbox.queued() - 1;

        // the clock moves without the writer running, then runs on its own again:
        // a paused clock would jump to the send timeout as soon as the test waits for the socket
        tokio::time::pause();
        tokio::time::advance(config.ping_interval()).await;
        tokio::time::resume();

        let received = async {
            let mut received = 0;

            loop {
                match client.next().await.unwrap().unwrap() {
                    Message::Text(_) => received += 1,
                    Message::Ping(_) => break received,
                    other => panic!("expected a message or a ping, got {other:?}"),
                }
            }
        };

        tokio::select! {
            _ = writer_loop => panic!("the writer ended"),
            received = received => received - sent,
        }
    }

    #[tokio::test]
    async fn ping_due_during_stalled_send_goes_out_right_after_it() {
        let config: &'static ServerConfig = Box::leak(Box::new(
            testkit::with_test_env!(
                &[
                    ("SERVER_MAX_MESSAGE_KIB", "64"),
                    ("SERVER_PING_INTERVAL_SECS", "1"),
                ],
                || load_config("SERVER")
            )
            .unwrap(),
        ));

        // a ping picked at random would go first about half of the time
        for round in 0..10 {
            assert_eq!(
                messages_ahead_of_due_ping(config).await,
                0,
                "messages went out ahead of the ping in round {round}"
            );
        }
    }
}
