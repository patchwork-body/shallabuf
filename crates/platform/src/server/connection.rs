use anyhow::anyhow;
use tokio::{net::TcpStream, time::Instant};
use tokio_tungstenite::tungstenite::{Error as WsError, Message, error::CapacityError};
use tokio_util::{bytes::Bytes, sync::CancellationToken};
use tracing::debug;

use crate::{
    auth::jwks::Keyring,
    config::ServerConfig,
    server::{
        auth_state::AuthState,
        exit::Exit,
        protocol::{IncomingMessage, StatusCode},
        router::{self, Ctx},
        transport::Transport,
    },
};

pub(super) async fn handle_connection(
    stream: TcpStream,
    config: &'static ServerConfig,
    keyring: &mut Keyring,
    shutdown_token: CancellationToken,
) -> anyhow::Result<()> {
    let Some(mut conn) = Transport::accept(stream, config, shutdown_token.clone()).await? else {
        return Ok(());
    };

    debug!("connection opened");

    let period = config.ping_interval();
    let mut ping_interval = tokio::time::interval_at(Instant::now() + period, period);
    ping_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    let mut last_msg_received_at = Instant::now();
    let mut auth_state = AuthState::WaitingRoom;
    let deadline = Instant::now() + config.waiting_room_timeout();

    let exit = loop {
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
                AuthState::Authenticated((session, _)) => session.expires_at(),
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
                AuthState::Authenticated(_) => Exit::close(
                    StatusCode::TokenExpired,
                    anyhow!("token expired without a renewal")
                ),
            },
            Some(keys) = keyring.changed() => {
                let mut ctx = Ctx { auth_state: &mut auth_state, keyring };

                match router::keys_changed(&mut ctx, &keys) {
                    Ok(Some(reply)) => {
                        if let Err(e) = conn.send_json(&reply).await {
                            break Exit::from(e);
                        }
                    },
                    Ok(None) => {},
                    Err(e) => break e,
                }
            }

            msg = conn.recv() => match msg {
                Some(Ok(msg)) if msg.is_text() || msg.is_binary() => {
                    last_msg_received_at = Instant::now();

                    let incoming_message = match &msg {
                        Message::Text(text) => serde_json::from_str::<IncomingMessage>(text).ok(),
                        _ => None,
                    };

                    let incoming_message = incoming_message.unwrap_or(IncomingMessage::Unrecognized(msg));

                    let mut ctx = Ctx { auth_state: &mut auth_state, keyring };

                    match router::route(incoming_message, &mut ctx) {
                        Ok(reply) => {
                            if let Err(e) = conn.send_json(&reply).await {
                                break Exit::from(e);
                            }
                        },
                        Err(e) => break e,
                    }
                },
                // ping/pong/close: handled by tungstenite
                Some(Ok(_)) => {
                    last_msg_received_at = Instant::now();
                }
                // over the frame or message limit
                Some(Err(e @ WsError::Capacity(CapacityError::MessageTooLong { .. }))) => {
                    break Exit::close(StatusCode::MessageTooBig, anyhow::Error::from(e).context("peer exceeded size limit"));
                },
                // stream is broken: nothing to close
                Some(Err(e)) => break Exit::Drop(e.into()),
                None => break Exit::ClientClosed,
            }
        }
    };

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
