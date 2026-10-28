use anyhow::anyhow;
use jose::verifying::{KeySet, VerifyError};
use tokio_tungstenite::tungstenite::Message;
use tracing::debug;

use crate::{
    auth::{
        jwks::Keyring,
        session::{RenewError, Session},
    },
    server::{
        auth_state::AuthState,
        exit::Exit,
        protocol::{IncomingMessage, OutgoingMessage, StatusCode, ToStatusCode},
    },
};

pub(super) struct Ctx<'a> {
    pub(super) auth_state: &'a mut AuthState,
    pub(super) keyring: &'a Keyring,
}

pub(super) fn route(msg: IncomingMessage, ctx: &mut Ctx<'_>) -> Result<OutgoingMessage, Exit> {
    match msg {
        IncomingMessage::Auth { token } => auth(&token, ctx),
        IncomingMessage::Unrecognized(raw_msg) => echo(raw_msg, ctx),
    }
}

pub(super) fn keys_changed(
    ctx: &mut Ctx<'_>,
    keys: &KeySet,
) -> Result<Option<OutgoingMessage>, Exit> {
    match &mut *ctx.auth_state {
        AuthState::WaitingRoom => Ok(None),
        AuthState::PendingToken(token) => match Session::authenticate(token, keys) {
            Ok(session) => {
                *ctx.auth_state = AuthState::Authenticated((session, None));

                Ok(Some(OutgoingMessage::AuthSuccess))
            }
            Err(e) => Err(Exit::close(
                e.to_status_code(),
                anyhow::Error::from(e).context("auth token rejected"),
            )),
        },
        AuthState::Authenticated((session, pending_token)) => {
            let reply = match pending_token
                .take()
                .map(|token| session.renew(&token, keys))
            {
                Some(Ok(())) => return Ok(Some(OutgoingMessage::AuthSuccess)),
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

            Ok(reply)
        }
    }
}

fn authenticated(ctx: &Ctx<'_>) -> anyhow::Result<(), Exit> {
    if matches!(ctx.auth_state, AuthState::Authenticated(_)) {
        return Ok(());
    }

    Err(Exit::close(
        StatusCode::PolicyViolation,
        anyhow!("peer sent a message other than auth before authenticating"),
    ))
}

fn auth(token: &str, ctx: &mut Ctx<'_>) -> Result<OutgoingMessage, Exit> {
    match ctx.auth_state {
        AuthState::WaitingRoom | AuthState::PendingToken(_) => {
            let keys = ctx.keyring.current();

            match Session::authenticate(token, &keys) {
                Ok(session) => {
                    *ctx.auth_state = AuthState::Authenticated((session, None));

                    Ok(OutgoingMessage::AuthSuccess)
                }
                Err(VerifyError::UnknownKey) => {
                    *ctx.auth_state = AuthState::PendingToken(String::from(token));
                    ctx.keyring.request_refresh();

                    Ok(OutgoingMessage::AuthPending)
                }
                Err(e) => Err(Exit::close(
                    e.to_status_code(),
                    anyhow::Error::from(e).context("auth token rejected"),
                )),
            }
        }
        AuthState::Authenticated((session, pending_token)) => {
            let keys = ctx.keyring.current();

            match session.renew(token, &keys) {
                Ok(()) => {
                    *pending_token = None;

                    Ok(OutgoingMessage::AuthSuccess)
                }
                Err(RenewError::Verify(VerifyError::UnknownKey)) => {
                    *pending_token = Some(String::from(token));
                    ctx.keyring.request_refresh();

                    Ok(OutgoingMessage::AuthPending)
                }
                Err(e) => {
                    debug!("renewal rejected: {e}");

                    Ok(OutgoingMessage::AuthError {
                        code: e.to_status_code().code(),
                    })
                }
            }
        }
    }
}

fn echo(raw_msg: Message, ctx: &Ctx<'_>) -> Result<OutgoingMessage, Exit> {
    authenticated(ctx)?;

    match raw_msg {
        Message::Text(text) => Ok(OutgoingMessage::Echo {
            data: text.to_string(),
        }),
        // the protocol is JSON text: a binary frame is a bug in the client
        _ => Err(Exit::close(
            StatusCode::UnsupportedData,
            anyhow!("peer sent a binary message"),
        )),
    }
}
