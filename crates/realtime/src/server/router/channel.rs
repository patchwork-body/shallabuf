use anyhow::anyhow;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use sha2::{Digest, Sha256};

use serde_json::{Map, Value};

use super::{Ctx, authenticated};
use crate::server::{
    exit::Exit,
    protocol::{ErrorCode, OutgoingMessage},
};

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
    let id = URL_SAFE_NO_PAD.encode(&hash[..16]);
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

    if let Err(e) = ctx
        .registry
        .set_presence(session.app_id(), &channel, conn_id, payload)
        .await
    {
        ctx.reply(&OutgoingMessage::Error {
            channel,
            code: (&e).into(),
            message: e.to_string(),
        });
    }

    Ok(())
}
