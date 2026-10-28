use anyhow::{Context, Error};
use futures_util::{SinkExt, StreamExt};
use jose::{claims::Claims, signing::SigningKey};
use platform::{
    auth::jwks::{self, Keyring},
    config::Config,
    server::WsServer,
};
use testkit::jwks::gen_signing_key;
use std::{net::SocketAddr, time::Duration};
use tokio::{net::TcpStream, task::JoinHandle, time::timeout};
use tokio_tungstenite::{
    MaybeTlsStream, WebSocketStream,
    tungstenite::{Error as WsError, Message, http::StatusCode},
};
use tokio_util::sync::CancellationToken;

use super::jwks::serve_jwks_once;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const FREE_SLOT_TIMEOUT: Duration = Duration::from_secs(5);
const REPLY_TIMEOUT: Duration = Duration::from_secs(5);

pub(crate) type Client = WebSocketStream<MaybeTlsStream<TcpStream>>;

pub(crate) struct TestServer {
    pub addr: SocketAddr,
    pub config: &'static Config,
    pub shutdown: CancellationToken,
    pub handle: JoinHandle<Result<(), Error>>,
    pub _keyring: Keyring,

    /// Signs the tokens the node accepts: its JWK is the one the node fetched.
    signing_key: SigningKey,
}

impl TestServer {
    pub(crate) async fn start() -> Self {
        Self::start_with(&[]).await
    }

    pub(crate) async fn start_with(overrides: &[(&str, &str)]) -> Self {
        let signing_key = gen_signing_key();
        let jwks_url = serve_jwks_once(&signing_key.jwk);
        let mut env = vec![("AUTH_JWKS_URL", jwks_url.as_str())];
        env.extend_from_slice(overrides);

        let config = testkit::with_test_env!(&env, || Config::from_env().unwrap());
        let config: &'static Config = Box::leak(Box::new(config));

        let server = WsServer::bind(&config.server).await.unwrap();
        let addr = server.local_addr().unwrap();
        let jwks_client = jwks::Client::new(config.auth.jwks_url().clone())
            .context("building the JWKS client")
            .unwrap();

        let jwks = jwks_client
            .fetch()
            .await
            .context("fetching the JWKS")
            .unwrap();

        let refresh_loop = jwks::RefreshLoop::new(jwks_client, jwks.keys);
        let keyring = refresh_loop.keyring();
        let shutdown = CancellationToken::new();

        let handle = tokio::spawn({
            let keyring = keyring.clone();
            let shutdown = shutdown.clone();

            async move { server.run(&keyring, shutdown.clone()).await }
        });

        Self {
            addr,
            config,
            shutdown,
            handle,
            _keyring: keyring,
            signing_key,
        }
    }

    /// A token the node accepts.
    pub(crate) fn token(&self) -> String {
        let claims = Claims::builder("app".to_owned())
            .user_id(Some("user".to_owned()))
            .build();

        self.signing_key.sign(&claims).unwrap()
    }

    /// Sends `auth` with a token the node accepts, and waits for `auth_success`.
    pub(crate) async fn authenticate(&self, ws: &mut Client) {
        ws.send(auth(&self.token())).await.unwrap();

        assert_eq!(next_reply(ws).await, auth_success());
    }

    pub(crate) fn url(&self) -> String {
        format!("ws://{}", self.addr)
    }

    /// One WebSocket connect attempt, with the handshake response dropped.
    pub(crate) async fn connect(&self) -> Result<Client, WsError> {
        timeout(
            CONNECT_TIMEOUT,
            tokio_tungstenite::connect_async(self.url()),
        )
        .await
        .expect("connect timed out")
        .map(|(ws, _)| ws)
    }

    /// Connects, retrying while the node answers 503: a freed slot is released asynchronously.
    pub(crate) async fn connect_when_free(&self) -> Result<Client, WsError> {
        timeout(FREE_SLOT_TIMEOUT, async {
            loop {
                match self.connect().await {
                    Err(WsError::Http(response))
                        if response.status() == StatusCode::SERVICE_UNAVAILABLE =>
                    {
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                    other => return other,
                }
            }
        })
        .await
        .expect("slot never freed")
    }
}

/// The message that authenticates with `token`.
fn auth(token: &str) -> Message {
    Message::text(format!(r#"{{"type":"auth","token":"{token}"}}"#))
}

fn auth_success() -> Message {
    Message::text(r#"{"type":"auth_success"}"#)
}

/// The next message from the node, past any pings.
async fn next_reply(ws: &mut Client) -> Message {
    timeout(REPLY_TIMEOUT, async {
        loop {
            match ws.next().await.expect("connection closed").unwrap() {
                Message::Ping(_) => {}
                other => break other,
            }
        }
    })
    .await
    .expect("no reply")
}

/// What the node sends back for a text message carrying `data`.
pub(crate) fn echo(data: &str) -> Message {
    let data = serde_json::to_string(data).unwrap();

    Message::text(format!(r#"{{"type":"echo","data":{data}}}"#))
}

/// Asserts the node turned the client away with 503.
#[track_caller]
pub(crate) fn assert_rejected(connection: Result<Client, WsError>) {
    match connection {
        Err(WsError::Http(response)) => {
            assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        }
        other => panic!("expected 503, got {:?}", other.map(|_| ())),
    }
}

/// Asserts the node let the client in, and hands back the connection that holds the slot.
#[track_caller]
pub(crate) fn assert_accepted(connection: Result<Client, WsError>) -> Client {
    connection.unwrap_or_else(|e| panic!("expected to connect, got {e}"))
}
