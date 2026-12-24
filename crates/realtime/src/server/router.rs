mod auth;
mod channel;

use anyhow::anyhow;
use jose::verifying::KeySet;
use protocol::{ClientMessage, ServerMessage, StatusCode};
use tokio_util::sync::CancellationToken;
use tracing::debug;

use crate::{
    auth::{jwks::Keyring, session::Session},
    server::{
        auth_state::AuthState, channels::registry::Registry, codes::ToStatusCode,
        connection::ConnId, exit::Exit, outbox::Outbox,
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

    /// Where replies wait to be sent to the client.
    pub(super) outbox: &'a Outbox,

    /// Cancelled to drop the connection from outside its task.
    pub(super) drop_connection_token: &'a CancellationToken,
}

impl<'a> Ctx<'a> {
    pub(super) const fn new(
        auth_state: &'a mut AuthState,
        keyring: &'a Keyring,
        registry: &'a Registry,
        outbox: &'a Outbox,
        drop_connection_token: &'a CancellationToken,
    ) -> Self {
        Self {
            auth_state,
            keyring,
            registry,
            outbox,
            drop_connection_token,
        }
    }
}

pub(super) async fn route(msg: ClientMessage, ctx: &mut Ctx<'_>) -> Result<(), Exit> {
    match msg {
        ClientMessage::Auth { token } => auth::auth(&token, ctx).await,
        ClientMessage::Join { channel } => channel::join(channel, ctx).await,
        ClientMessage::Leave { channel } => channel::leave(channel, ctx).await,
        ClientMessage::PresenceSet {
            channel,
            payload,
            epoch,
        } => channel::set_presence(channel, payload, epoch, ctx).await,
        ClientMessage::PresencePatch {
            channel,
            payload,
            epoch,
        } => channel::patch_presence(channel, payload, epoch, ctx).await,
    }
}

pub(super) async fn keys_changed(ctx: &mut Ctx<'_>, keys: &KeySet) -> Result<(), Exit> {
    match &mut *ctx.auth_state {
        AuthState::WaitingRoom => Ok(()),
        AuthState::PendingToken(token) => match Session::authenticate(token, keys) {
            Ok(session) => {
                *ctx.auth_state = AuthState::Authenticated {
                    session,
                    pending_token: None,
                    conn_id: ConnId::new(),
                };
                ctx.outbox.send(&ServerMessage::AuthSuccess).await?;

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
                    ctx.outbox.send(&ServerMessage::AuthSuccess).await?;

                    return Ok(());
                }
                Some(Err(e)) => {
                    debug!("pending renewal rejected: {e}");

                    Some(ServerMessage::AuthError {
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
                ctx.outbox.send(&reply).await?;
            }

            Ok(())
        }
    }
}
