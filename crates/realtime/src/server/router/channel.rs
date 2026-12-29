use anyhow::anyhow;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use protocol::{
    JoinRefusal, MAX_CHANNEL_NAME_BYTES, PresenceOwner, PresenceRefusal, ServerMessage, StatusCode,
};
use sha2::{Digest, Sha256};

use serde_json::value::RawValue;

use super::{Ctx, authenticated};

use crate::server::{
    channels::registry::{JoinError, WritePresenceError},
    exit::Exit,
};

/// Length of a channel id: 128 bits in base64url without padding.
const CHANNEL_ID_LEN: usize = 22;

pub(super) async fn join(channel: String, ctx: &Ctx<'_>) -> Result<(), Exit> {
    let (session, conn_id) = authenticated(ctx.auth_state)?;

    if channel.is_empty() {
        ctx.outbox
            .send(&ServerMessage::JoinRefused {
                channel,
                code: JoinRefusal::InvalidChannelName,
                message: "channel name is empty".to_owned(),
            })
            .await?;

        return Ok(());
    }

    if channel.len() > MAX_CHANNEL_NAME_BYTES {
        ctx.outbox
            .send(&ServerMessage::JoinRefused {
                channel,
                code: JoinRefusal::ChannelNameTooLong,
                message: format!("channel name is over {MAX_CHANNEL_NAME_BYTES} bytes limit"),
            })
            .await?;

        return Ok(());
    }

    let hash = Sha256::digest(channel.as_bytes());
    let id = URL_SAFE_NO_PAD.encode(&hash[..16]); // == `CHANNEL_ID_LEN`

    let joined = ServerMessage::Joined {
        channel: channel.clone(),
        id: id.clone(),
    };

    let snapshot = match ctx
        .registry
        .join(
            session.app_id(),
            session.user_id(),
            &id,
            *conn_id,
            ctx.outbox.clone(),
            ctx.drop_connection_token.clone(),
        )
        .await
    {
        Ok(snapshot) => snapshot,
        Err(e) => {
            return match e {
                // a repeat join: `joined` again, without a snapshot
                JoinError::AlreadyJoined => {
                    ctx.outbox.send(&joined).await?;
                    Ok(())
                }
                JoinError::Full => {
                    ctx.outbox
                        .send(&ServerMessage::JoinRefused {
                            channel,
                            code: JoinRefusal::LimitExceeded,
                            message: e.to_string(),
                        })
                        .await?;

                    Ok(())
                }
                // Redis or NATS failing is the node's problem, not the client's: drop it, so it reconnects elsewhere
                JoinError::Uncounted(_) | JoinError::Unsubscribed(_) | JoinError::Unread(_) => {
                    Err(Exit::Drop(anyhow!(e).context("joining a channel")))
                }
            };
        }
    };

    // nothing about the channel comes before its `joined`
    let mut msgs = vec![joined];

    msgs.extend(
        snapshot
            .into_iter()
            .map(|presence| ServerMessage::PresenceArrived {
                channel: id.clone(),
                from: PresenceOwner {
                    user_id: presence.record.user_id,
                    conn_id: presence.conn_id.to_string(),
                },
                payload: presence.record.payload,
            }),
    );

    ctx.outbox.send_all(&msgs).await?;

    ctx.registry
        .start_receiving(session.app_id(), &id, conn_id)
        .await
        // the client reads too slowly to take the channel's updates behind its snapshot
        .map_err(|e| Exit::Drop(e.context("starting to receive a channel")))?;

    Ok(())
}

pub(super) async fn leave(channel: String, ctx: &Ctx<'_>) -> Result<(), Exit> {
    let (session, conn_id) = authenticated(ctx.auth_state)?;
    assert_channel_id(&channel)?;

    ctx.registry
        .leave(session.app_id(), session.user_id(), &channel, conn_id)
        .await;

    // behind every update already queued for the channel: nothing about it follows `left`
    ctx.outbox.send(&ServerMessage::Left { channel }).await?;

    Ok(())
}

pub(super) async fn set_presence(
    channel: String,
    payload: Box<RawValue>,
    epoch: u32,
    ctx: &Ctx<'_>,
) -> Result<(), Exit> {
    let (session, conn_id) = authenticated(ctx.auth_state)?;
    assert_channel_id(&channel)?;

    if let Err(e) = ctx
        .registry
        .set_presence(
            session.app_id(),
            session.user_id(),
            &channel,
            conn_id,
            payload,
            epoch,
        )
        .await
    {
        let message = e.to_string();

        let reply = match e {
            WritePresenceError::NotAMember => ServerMessage::NotAMember { channel },
            WritePresenceError::TooLarge {
                epoch, presence, ..
            } => ServerMessage::PresenceRefused {
                channel,
                code: PresenceRefusal::LimitExceeded,
                message,
                epoch,
                presence: presence.unwrap_or_else(|| RawValue::NULL.to_owned()),
            },
            WritePresenceError::FutureEpoch { .. } => {
                return Err(Exit::close(
                    StatusCode::UnsupportedData,
                    anyhow!(e).context("setting a presence"),
                ));
            }
            // `Storage` or `Bus` failing is the node's problem, not the client's: drop it, so it reconnects elsewhere
            WritePresenceError::EpochExhausted
            | WritePresenceError::Unstored(_)
            | WritePresenceError::Unpublished(_) => {
                return Err(Exit::Drop(anyhow!(e).context("setting a presence")));
            }
        };

        ctx.outbox.send(&reply).await?;
    }

    Ok(())
}

pub(super) async fn patch_presence(
    channel: String,
    patch: Box<RawValue>,
    epoch: u32,
    ctx: &Ctx<'_>,
) -> Result<(), Exit> {
    let (session, conn_id) = authenticated(ctx.auth_state)?;
    assert_channel_id(&channel)?;

    if let Err(e) = ctx
        .registry
        .patch_presence(
            session.app_id(),
            session.user_id(),
            &channel,
            conn_id,
            patch,
            epoch,
        )
        .await
    {
        let message = e.to_string();

        let reply = match e {
            WritePresenceError::NotAMember => ServerMessage::NotAMember { channel },
            WritePresenceError::TooLarge {
                epoch, presence, ..
            } => ServerMessage::PresenceRefused {
                channel,
                code: PresenceRefusal::LimitExceeded,
                message,
                epoch,
                presence: presence.unwrap_or_else(|| RawValue::NULL.to_owned()),
            },
            WritePresenceError::FutureEpoch { .. } => {
                return Err(Exit::close(
                    StatusCode::UnsupportedData,
                    anyhow!(e).context("patching a presence"),
                ));
            }
            // `Storage` or `Bus` failing is the node's problem, not the client's: drop it, so it reconnects elsewhere
            WritePresenceError::EpochExhausted
            | WritePresenceError::Unstored(_)
            | WritePresenceError::Unpublished(_) => {
                return Err(Exit::Drop(anyhow!(e).context("patching a presence")));
            }
        };

        ctx.outbox.send(&reply).await?;
    }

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
    fn id_is_22_characters_of_base64url() {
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
