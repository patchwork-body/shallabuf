mod conn_id;

use std::panic::AssertUnwindSafe;

use anyhow::anyhow;
use futures_util::FutureExt;
use tokio::{net::TcpStream, time::Instant};
use tokio_tungstenite::tungstenite::{Error as WsError, Message, error::CapacityError};
use tokio_util::{bytes::Bytes, sync::CancellationToken};
use tracing::{debug, error};

pub(super) use conn_id::ConnId;

use crate::{
    auth::jwks::Keyring,
    config::ServerConfig,
    server::{
        auth_state::AuthState,
        channels::registry::Registry,
        exit::Exit,
        outbox::{self, Inbox, Outbox},
        protocol::{IncomingMessage, StatusCode},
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
        config.max_message_bytes(),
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
    let mut last_msg_received_at = Instant::now();
    let deadline = Instant::now() + config.waiting_room_timeout();

    loop {
        tokio::select! {
            () = shutdown_token.cancelled() => break Exit::restart(),
            () = tokio::time::sleep_until(last_msg_received_at + config.peer_timeout()) => {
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
            msg = reader.recv() => {
                let mut ctx = Ctx::new(&mut *auth_state, keyring, registry, outbox);

                if let Some(exit) = on_received(msg, &mut ctx, &mut last_msg_received_at).await {
                    break exit;
                }
            }
            Some(keys) = keyring.changed() => {
                let mut ctx = Ctx::new(&mut *auth_state, keyring, registry, outbox);

                if let Err(e) = router::keys_changed(&mut ctx, &keys).await {
                    break e;
                }
            }
        }
    }
}

/// Sends whatever `inbox` holds to the socket, FIFO.
/// Ends only when a [`Writer::send`] call fails.
async fn writer_loop(writer: &mut Writer, mut inbox: Inbox, config: &'static ServerConfig) -> Exit {
    let period = config.ping_interval();
    let mut ping_interval = tokio::time::interval_at(Instant::now() + period, period);
    ping_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    loop {
        tokio::select! {
            // pings keep a silent connection alive:
            // the peer's pongs work as a heartbeat in `reader_loop`
            _ = ping_interval.tick() => {
                if let Err(e) = writer.send(Message::Ping(Bytes::new())).await {
                    break Exit::from(e);
                }
            }
            Some(text) = inbox.recv() => {
                if let Err(e) = writer.send(Message::Text(text)).await {
                    break Exit::from(e);
                }
            }
        }
    }
}

/// Handles whatever the client sent.
async fn on_received(
    msg: Option<Result<Message, WsError>>,
    ctx: &mut Ctx<'_>,
    last_msg_received_at: &mut Instant,
) -> Option<Exit> {
    match msg {
        Some(Ok(msg)) if msg.is_text() || msg.is_binary() => {
            *last_msg_received_at = Instant::now();

            let incoming_message = match &msg {
                Message::Text(text) => serde_json::from_str::<IncomingMessage>(text).ok(),
                _ => None,
            };

            match incoming_message {
                Some(incoming_message) => router::route(incoming_message, ctx).await.err(),
                None => Some(Exit::close(
                    StatusCode::UnsupportedData,
                    anyhow!("peer sent a message the protocol doesn't define"),
                )),
            }
        }
        // ping/pong/close: handled by tungstenite
        Some(Ok(_)) => {
            *last_msg_received_at = Instant::now();
            None
        }
        // over the frame or message limit
        Some(Err(e @ WsError::Capacity(CapacityError::MessageTooLong { .. }))) => {
            Some(Exit::close(
                StatusCode::MessageTooBig,
                anyhow::Error::from(e).context("peer exceeded size limit"),
            ))
        }
        // stream is broken: nothing to close
        Some(Err(e)) => Some(Exit::Drop(e.into())),
        None => Some(Exit::ClientClosed),
    }
}
