use std::panic::AssertUnwindSafe;

use anyhow::anyhow;
use futures_util::FutureExt;
use tokio::{net::TcpStream, sync::mpsc, time::Instant};
use tokio_tungstenite::tungstenite::{Error as WsError, Message, Utf8Bytes, error::CapacityError};
use tokio_util::{bytes::Bytes, sync::CancellationToken};
use tracing::{debug, error};

use crate::{
    auth::jwks::Keyring,
    config::ServerConfig,
    server::{
        auth_state::AuthState,
        channels::registry::Registry,
        exit::Exit,
        protocol::{IncomingMessage, StatusCode},
        router::{self, Ctx},
        transport::Transport,
    },
};

/// Where messages for one connection wait to be sent.
pub(super) type Outbox = mpsc::Sender<Utf8Bytes>;

pub(super) async fn handle_connection(
    stream: TcpStream,
    config: &'static ServerConfig,
    keyring: &mut Keyring,
    registry: &Registry,
    shutdown_token: CancellationToken,
) -> anyhow::Result<()> {
    let Some(mut conn) = Transport::accept(stream, config, shutdown_token.clone()).await? else {
        return Ok(());
    };

    debug!("connection opened");

    let exit = connection_loop(&mut conn, config, keyring, registry, shutdown_token).await;

    let outcome = match exit {
        Exit::ClientClosed => Ok(()),
        Exit::Drop(e) => Err(e),
        Exit::Close { code, cause } => {
            if let Err(e) = conn.close(code).await {
                debug!("{e:#}");
            }

            cause.map_or(Ok(()), Err)
        }
    };

    debug!("connection closed");

    outcome
}

async fn connection_loop(
    conn: &mut Transport,
    config: &'static ServerConfig,
    keyring: &mut Keyring,
    registry: &Registry,
    shutdown_token: CancellationToken,
) -> Exit {
    let period = config.ping_interval();
    let mut ping_interval = tokio::time::interval_at(Instant::now() + period, period);
    ping_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut last_msg_received_at = Instant::now();
    let mut auth_state = AuthState::WaitingRoom;
    let deadline = Instant::now() + config.waiting_room_timeout();
    let (outbox, mut inbox) = mpsc::channel(config.max_outbox_messages());
    let disconnect_token = CancellationToken::new();

    let outcome = AssertUnwindSafe(async {
        loop {
            tokio::select! {
                () = shutdown_token.cancelled() => break Exit::restart(),
                _ = ping_interval.tick() => {
                    if let Err(e) = conn.send(Message::Ping(Bytes::new())).await {
                        break Exit::from(e);
                    }
                }
                () = tokio::time::sleep_until(last_msg_received_at + config.peer_timeout()) => {
                    break Exit::Drop(anyhow!("peer timed out, no data or pong"))
                }
                () = tokio::time::sleep_until(match &auth_state {
                    AuthState::WaitingRoom | AuthState::PendingToken(_) => deadline,
                    AuthState::Authenticated { session, .. } => session.expires_at(),
                }) => break match auth_state {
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
                Some(keys) = keyring.changed() => {
                    let mut ctx = Ctx::new(&mut auth_state, keyring, registry, outbox.clone(), disconnect_token.clone());

                    if let Err(e) = router::keys_changed(&mut ctx, &keys) {
                        break e;
                    }
                }
                // whoever cancels it logs why
                () = disconnect_token.cancelled() => {
                    break Exit::Drop(anyhow!("disconnected by the server"))
                }
                Some(text) = inbox.recv() => {
                    if let Err(e) = conn.send(Message::Text(text)).await {
                        break Exit::from(e);
                    }
                }
                msg = conn.recv() => {
                    let mut ctx = Ctx::new(&mut auth_state, keyring, registry, outbox.clone(), disconnect_token.clone());

                    if let Some(exit) = on_received(msg, &mut ctx, &mut last_msg_received_at).await {
                        break exit;
                    }
                }
            }
        }
    })
    .catch_unwind()
    .await;

    // on every way out of the loop, a panic included
    if let AuthState::Authenticated { session, conn_id, .. } = &auth_state {
        registry.leave_all(session.app_id(), conn_id).await;
    }

    outcome.unwrap_or_else(|_| {
        let e = anyhow!("connection task panicked");
        error!("{e:#}");
        Exit::Drop(e)
    })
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
