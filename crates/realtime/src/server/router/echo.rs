use anyhow::anyhow;
use tokio_tungstenite::tungstenite::Message;

use crate::server::{
    exit::Exit,
    protocol::{OutgoingMessage, StatusCode},
    router::{Ctx, authenticated},
};

pub(super) fn echo(raw_msg: Message, ctx: &Ctx<'_>) -> Result<(), Exit> {
    authenticated(ctx.auth_state)?;

    match raw_msg {
        Message::Text(text) => {
            ctx.reply(&OutgoingMessage::Echo {
                data: text.to_string(),
            });

            Ok(())
        }
        // the protocol is JSON text: a binary frame is a bug in the client
        _ => Err(Exit::close(
            StatusCode::UnsupportedData,
            anyhow!("peer sent a binary message"),
        )),
    }
}
