use anyhow::Context;
use futures_util::{
    SinkExt, StreamExt,
    stream::{SplitSink, SplitStream},
};
use tokio::net::TcpStream;
use tokio_tungstenite::{
    WebSocketStream,
    tungstenite::{
        Error as WsError, Message,
        handshake::server::{ErrorResponse, Request, Response},
        http,
        protocol::WebSocketConfig,
    },
};
use tokio_util::sync::CancellationToken;

use crate::{
    config::ServerConfig,
    server::{protocol::StatusCode, token_bucket::TokenBucket},
};

pub(super) async fn reject_connection(
    stream: TcpStream,
    config: &'static ServerConfig,
    shutdown_token: CancellationToken,
) -> anyhow::Result<()> {
    #[expect(
        clippy::result_large_err,
        reason = "tungstenite's `Callback` trait fixes the error type to `ErrorResponse`"
    )]
    let callback = |_: &Request, _: Response| -> Result<Response, ErrorResponse> {
        let mut response = ErrorResponse::new(None);
        *response.status_mut() = http::StatusCode::SERVICE_UNAVAILABLE;

        Err(response)
    };

    let handshake = tokio::select! {
        () = shutdown_token.cancelled() => return Ok(()),
        res = tokio::time::timeout(
            config.handshake_timeout(),
            tokio_tungstenite::accept_hdr_async(stream, callback),
        ) => res
            .context("handshake timed out")?
    };

    match handshake {
        Err(WsError::Http(_)) => Ok(()), // the 503 was sent, success
        Err(e) => Err(e).context("rejecting connection failed"), // routine failure: the client left, sent garbage, or wasn't a WebSocket client
        Ok(_) => anyhow::bail!("upgraded a connection that should have been rejected"), // emergency exit, shall never happen
    }
}

/// Why [`Writer::send`] didn't send.
#[derive(Debug, thiserror::Error)]
pub(super) enum SendError {
    #[error("shutting down")]
    Shutdown,

    #[error("send failed")]
    Failed(#[source] WsError),

    #[error("send timed out, peer not reading")]
    TimedOut,
}

/// An upgraded WebSocket connection, split in two halves that work at the same time:
/// a [`Reader`], whose every read is throttled,
/// and a [`Writer`], whose every write is bounded by a timeout.
pub(super) struct Transport;

/// The receiving half of a [`Transport`].
pub(super) struct Reader {
    stream: SplitStream<WebSocketStream<TcpStream>>,
    token_bucket: TokenBucket,
}

/// The sending half of a [`Transport`].
pub(super) struct Writer {
    sink: SplitSink<WebSocketStream<TcpStream>, Message>,
    config: &'static ServerConfig,
    shutdown_token: CancellationToken,
}

impl Transport {
    /// Runs the handshake within `handshake_timeout`; `None` if shutdown starts first.
    pub(super) async fn accept(
        stream: TcpStream,
        config: &'static ServerConfig,
        shutdown_token: CancellationToken,
    ) -> anyhow::Result<Option<(Reader, Writer)>> {
        let ws_config = WebSocketConfig::default()
            .max_frame_size(Some(config.max_frame_bytes()))
            .max_message_size(Some(config.max_message_bytes()));

        let ws = tokio::select! {
            () = shutdown_token.cancelled() => return Ok(None),
            res = tokio::time::timeout(
                config.handshake_timeout(),
                tokio_tungstenite::accept_async_with_config(stream, Some(ws_config)),
            ) => res
                .context("handshake timed out")?
                .context("handshake failed")?,
        };

        let token_bucket =
            TokenBucket::new(config.max_message_burst(), config.message_token_interval());

        let (sink, stream) = ws.split();

        Ok(Some((
            Reader {
                stream,
                token_bucket,
            },
            Writer {
                sink,
                config,
                shutdown_token,
            },
        )))
    }
}

impl Reader {
    /// The next frame from the peer, once the token bucket allows a read.
    pub(super) async fn recv(&mut self) -> Option<Result<Message, WsError>> {
        self.token_bucket.throttle(self.stream.next()).await
    }
}

impl Writer {
    /// Sends one message within `send_timeout`, unless shutdown starts first.
    pub(super) async fn send(&mut self, msg: Message) -> Result<(), SendError> {
        tokio::select! {
            () = self.shutdown_token.cancelled() => Err(SendError::Shutdown),
            res = tokio::time::timeout(self.config.send_timeout(), self.sink.send(msg)) => match res {
                Ok(res) => res.map_err(SendError::Failed),
                Err(_) => Err(SendError::TimedOut),
            },
        }
    }

    /// Sends a close frame with `code` within `close_timeout`.
    /// Doesn't race shutdown: on shutdown, this is how the client learns it's a restart.
    pub(super) async fn close(mut self, code: StatusCode) -> anyhow::Result<()> {
        tokio::time::timeout(
            self.config.close_timeout(),
            self.sink.send(Message::Close(Some(code.close_frame()))),
        )
        .await
        .context("close timed out, peer not reading")?
        .context("close failed")
    }
}
