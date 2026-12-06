use jose::verifying::VerifyError;
use tracing::debug;

use super::Ctx;
use crate::{
    auth::session::{RenewError, Session},
    server::{
        auth_state::AuthState,
        connection::ConnId,
        exit::Exit,
        protocol::{OutgoingMessage, ToStatusCode},
    },
};

pub(super) async fn auth(token: &str, ctx: &mut Ctx<'_>) -> Result<(), Exit> {
    match ctx.auth_state {
        AuthState::WaitingRoom | AuthState::PendingToken(_) => {
            let keys = ctx.keyring.current();

            match Session::authenticate(token, &keys) {
                Ok(session) => {
                    *ctx.auth_state = AuthState::Authenticated {
                        session,
                        pending_token: None,
                        conn_id: ConnId::new(),
                    };

                    ctx.outbox.send(&OutgoingMessage::AuthSuccess).await?;

                    Ok(())
                }
                Err(VerifyError::UnknownKey) => {
                    *ctx.auth_state = AuthState::PendingToken(String::from(token));
                    ctx.keyring.request_refresh();
                    ctx.outbox.send(&OutgoingMessage::AuthPending).await?;

                    Ok(())
                }
                Err(e) => Err(Exit::close(
                    e.to_status_code(),
                    anyhow::Error::from(e).context("auth token rejected"),
                )),
            }
        }
        AuthState::Authenticated {
            session,
            pending_token,
            ..
        } => {
            let keys = ctx.keyring.current();

            match session.renew(token, &keys) {
                Ok(()) => {
                    *pending_token = None;
                    ctx.outbox.send(&OutgoingMessage::AuthSuccess).await?;
                }
                Err(RenewError::Verify(VerifyError::UnknownKey)) => {
                    *pending_token = Some(String::from(token));
                    ctx.keyring.request_refresh();
                    ctx.outbox.send(&OutgoingMessage::AuthPending).await?;
                }
                Err(e) => {
                    debug!("renewal rejected: {e}");
                    ctx.outbox
                        .send(&OutgoingMessage::AuthError {
                            code: e.to_status_code().code(),
                        })
                        .await?;
                }
            }

            Ok(())
        }
    }
}
