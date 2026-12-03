use anyhow::anyhow;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use sha2::{Digest, Sha256};

use serde_json::{Map, Value};

use super::{Ctx, authenticated};
use crate::server::{
    channels::registry::SetPresenceError,
    exit::Exit,
    protocol::{ErrorCode, OutgoingMessage, StatusCode},
};

/// Length of a channel id: 128 bits in base64url without padding.
const CHANNEL_ID_LEN: usize = 22;

pub(super) async fn join(channel: String, ctx: &Ctx<'_>) -> Result<(), Exit> {
    let (session, conn_id) = authenticated(ctx.auth_state)?;

    if channel.is_empty() {
        ctx.reply(&OutgoingMessage::Error {
            channel,
            code: ErrorCode::InvalidChannelName,
            message: "channel name is empty".to_owned(),
        });

        return Ok(());
    }

    let hash = Sha256::digest(channel.as_bytes());
    let id = URL_SAFE_NO_PAD.encode(&hash[..16]); // == `CHANNEL_ID_LEN`
    let joined = OutgoingMessage::Joined {
        channel,
        _as: id.clone(),
    };

    ctx.registry
        .join(
            session.app_id(),
            &id,
            *conn_id,
            ctx.outbox.clone(),
            ctx.disconnect_token.clone(),
            // once NATS has the subscription, and before any update can reach this connection
            || ctx.reply(&joined),
        )
        .await
        // NATS failing is the node's problem, not the client's: drop it, so it reconnects elsewhere
        .map_err(|e| Exit::Drop(anyhow!(e).context("joining a channel")))
}

pub(super) async fn leave(channel: String, ctx: &Ctx<'_>) -> Result<(), Exit> {
    let (session, conn_id) = authenticated(ctx.auth_state)?;
    assert_channel_id(&channel)?;

    ctx.registry
        .leave(session.app_id(), &channel, conn_id)
        .await;

    // behind every update already queued for the channel: nothing about it follows `left`
    ctx.reply(&OutgoingMessage::Left { channel });

    Ok(())
}

pub(super) async fn set_presence(
    channel: String,
    payload: Map<String, Value>,
    ctx: &Ctx<'_>,
) -> Result<(), Exit> {
    let (session, conn_id) = authenticated(ctx.auth_state)?;
    assert_channel_id(&channel)?;

    let Err(e) = ctx
        .registry
        .set_presence(
            session.app_id(),
            session.user_id(),
            &channel,
            conn_id,
            payload,
        )
        .await
    else {
        return Ok(());
    };

    let code = match &e {
        SetPresenceError::NotAMember => ErrorCode::NotAMember,
        SetPresenceError::TooLarge { .. } => ErrorCode::LimitExceeded,
        // Redis failing is the node's problem, not the client's: drop it, so it reconnects elsewhere
        SetPresenceError::Unstored(_) => {
            return Err(Exit::Drop(anyhow!(e).context("setting a presence")));
        }
    };

    ctx.reply(&OutgoingMessage::Error {
        channel,
        code,
        message: e.to_string(),
    });

    Ok(())
}

fn assert_channel_id(channel: &str) -> Result<(), Exit> {
    if is_channel_id(channel) {
        return Ok(());
    }

    Err(Exit::close(
        StatusCode::UnsupportedData,
        anyhow!("peer sent a channel id the node never gives out"),
    ))
}

/// Whether `channel` is 22 characters of base64url, the shape of every channel id.
fn is_channel_id(channel: &str) -> bool {
    channel.len() == CHANNEL_ID_LEN
        && channel
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

#[cfg(test)]
mod tests {
    use super::is_channel_id;

    #[test]
    fn an_id_is_22_characters_of_base64url() {
        assert!(is_channel_id("T0nMGF0mGukMGIjoa3GBYQ"));
        assert!(is_channel_id("abc-_ABC0123456789xyzA"));
    }

    #[test]
    fn anything_else_is_not_an_id() {
        for channel in [
            "",
            "canvas:42",
            "T0nMGF0mGukMGIjoa3GBY",
            "T0nMGF0mGukMGIjoa3GBYQA",
            "T0nMGF0mGukMGIjoa3GB+Q",
            "T0nMGF0mGukMGIjoa3GB/Q",
            "T0nMGF0mGukMGIjoa3GB=Q",
            "T0nMGF0mGukMGIjoa3GéQ",
        ] {
            assert!(!is_channel_id(channel), "{channel:?}");
        }
    }
}
