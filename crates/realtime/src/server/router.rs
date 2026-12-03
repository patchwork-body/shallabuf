mod auth;
mod channel;
mod echo;

use anyhow::anyhow;
use jose::verifying::KeySet;
use tokio_tungstenite::tungstenite::Utf8Bytes;
use tokio_util::sync::CancellationToken;
use tracing::debug;

use crate::{
    auth::{jwks::Keyring, session::Session},
    server::{
        auth_state::AuthState,
        channels::registry::Registry,
        conn_id::ConnId,
        connection::Outbox,
        exit::Exit,
        protocol::{IncomingMessage, OutgoingMessage, StatusCode, ToStatusCode},
    },
};

fn authenticated(auth_state: &AuthState) -> Result<(&Session, &ConnId), Exit> {
    match auth_state {
        AuthState::Authenticated {
            session, conn_id, ..
        } => Ok((session, conn_id)),
        AuthState::WaitingRoom | AuthState::PendingToken(_) => Err(Exit::close(
            StatusCode::PolicyViolation,
            anyhow!("peer sent a message other than auth before authenticating"),
        )),
    }
}

pub(super) struct Ctx<'a> {
    pub(super) auth_state: &'a mut AuthState,

    /// The node's signing keys, for verifying tokens.
    pub(super) keyring: &'a Keyring,

    /// The channels this node follows.
    pub(super) registry: &'a Registry,

    /// Response messages queue.
    pub(super) outbox: Outbox,

    /// Drops this connection.
    pub(super) disconnect_token: CancellationToken,
}

impl<'a> Ctx<'a> {
    pub(super) const fn new(
        auth_state: &'a mut AuthState,
        keyring: &'a Keyring,
        registry: &'a Registry,
        outbox: Outbox,
        disconnect_token: CancellationToken,
    ) -> Self {
        Self {
            auth_state,
            keyring,
            registry,
            outbox,
            disconnect_token,
        }
    }

    pub(super) fn reply(&self, msg: &OutgoingMessage) {
        let queued = match serde_json::to_string(msg) {
            Ok(json) => self
                .outbox
                .try_send(Utf8Bytes::from(json))
                .map_err(|e| anyhow!("queueing a reply: {e}")),

            Err(e) => Err(anyhow!(e).context("serializing a reply")),
        };

        if let Err(e) = queued {
            debug!("disconnecting: {e:#}");
            self.disconnect_token.cancel();
        }
    }
}

pub(super) async fn route(msg: IncomingMessage, ctx: &mut Ctx<'_>) -> Result<(), Exit> {
    match msg {
        IncomingMessage::Auth { token } => auth::auth(&token, ctx),
        IncomingMessage::Join { channel } => channel::join(channel, ctx).await,
        IncomingMessage::Leave { channel } => channel::leave(channel, ctx).await,
        IncomingMessage::PresenceSet { .. } => Err(Exit::ClientClosed),
        IncomingMessage::Unrecognized(raw_msg) => echo::echo(raw_msg, ctx),
    }
}

pub(super) fn keys_changed(ctx: &mut Ctx<'_>, keys: &KeySet) -> Result<(), Exit> {
    match &mut *ctx.auth_state {
        AuthState::WaitingRoom => Ok(()),
        AuthState::PendingToken(token) => match Session::authenticate(token, keys) {
            Ok(session) => {
                *ctx.auth_state = AuthState::Authenticated {
                    session,
                    pending_token: None,
                    conn_id: ConnId::new(),
                };
                ctx.reply(&OutgoingMessage::AuthSuccess);

                Ok(())
            }
            Err(e) => Err(Exit::close(
                e.to_status_code(),
                anyhow::Error::from(e).context("auth token rejected"),
            )),
        },
        AuthState::Authenticated {
            session,
            pending_token,
            ..
        } => {
            let reply = match pending_token
                .take()
                .map(|token| session.renew(&token, keys))
            {
                Some(Ok(())) => {
                    ctx.reply(&OutgoingMessage::AuthSuccess);
                    return Ok(());
                }
                Some(Err(e)) => {
                    debug!("pending renewal rejected: {e}");

                    Some(OutgoingMessage::AuthError {
                        code: e.to_status_code().code(),
                    })
                }
                None => None,
            };

            if let Err(e) = session.revalidate(keys) {
                return Err(Exit::close(
                    e.to_status_code(),
                    anyhow!("the key that signed the session's token was removed"),
                ));
            }

            if let Some(reply) = reply {
                ctx.reply(&reply);
            }

            Ok(())
        }
    }
}
