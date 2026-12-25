use anyhow::{Context, Error};
use async_nats::connection::State;
use futures_util::{SinkExt, StreamExt};
use jose::{claims::Claims, signing::SigningKey};
use protocol::{ClientMessage, ServerMessage};
use realtime::{
    auth::jwks,
    config::Config,
    nats,
    server::{Bus, NodeId, RedisStorage, Registry, WsServer},
};
use serde_json::Value;
use std::{collections::HashMap, net::SocketAddr, sync::Arc, time::Duration};
use testkit::jwks::gen_signing_key;
use tokio::{net::TcpStream, task::JoinHandle, time::timeout};
use tokio_tungstenite::{
    MaybeTlsStream, WebSocketStream,
    tungstenite::{Error as WsError, Message, http::StatusCode},
};
use tokio_util::sync::CancellationToken;

use super::{client::to_message, jwks::serve_jwks_once, nats::TestNats, redis::TestRedis};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const FREE_SLOT_TIMEOUT: Duration = Duration::from_secs(5);
const REPLY_TIMEOUT: Duration = Duration::from_secs(5);
const NATS_NOTICE_TIMEOUT: Duration = Duration::from_secs(10);

pub(crate) type Client = WebSocketStream<MaybeTlsStream<TcpStream>>;

pub(crate) struct TestServer {
    pub addr: SocketAddr,
    pub config: &'static Config,
    pub shutdown: CancellationToken,
    pub handle: JoinHandle<Result<(), Error>>,
    redis: Option<TestRedis>,

    /// Signs the tokens the node accepts: its JWK is the one the node fetched.
    signing_key: SigningKey,

    pub(crate) nats: Option<TestNats>,
    nats_client: async_nats::Client,
}

impl TestServer {
    pub(crate) async fn start() -> Self {
        Self::start_with(&[]).await
    }

    pub(crate) async fn start_with(overrides: &[(&str, &str)]) -> Self {
        let signing_key = gen_signing_key();
        let jwks_url = serve_jwks_once(&signing_key.jwk);
        let nats_server = TestNats::start().await;
        let redis_server = TestRedis::start().await;
        let mut env = vec![
            ("AUTH_JWKS_URL", jwks_url.as_str()),
            ("NATS_URL", nats_server.url.as_str()),
            ("REDIS_URL", redis_server.url.as_str()),
        ];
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

        let (nats, _) = nats::connect(&config.nats).await.unwrap();
        let nats_client = nats.clone();
        let storage = Arc::new(
            RedisStorage::connect(config, NodeId::random())
                .await
                .unwrap(),
        );
        let bus = Bus::new(nats, &config.nats);
        let registry = Registry::new(bus, storage, config, shutdown.clone());

        let handle = tokio::spawn({
            let shutdown = shutdown.clone();

            async move { server.run(&keyring, &registry, shutdown.clone()).await }
        });

        Self {
            addr,
            config,
            shutdown,
            handle,
            signing_key,
            nats: Some(nats_server),
            nats_client,
            redis: Some(redis_server),
        }
    }

    /// Stops the node's Redis and removes it, returning once it's gone.
    pub(crate) async fn remove_redis(&mut self) {
        self.redis
            .take()
            .expect("Redis already removed")
            .remove()
            .await;
    }

    /// Stops the node's NATS and removes it, returning once the node's client has noticed.
    pub(crate) async fn remove_nats(&mut self) {
        self.nats
            .take()
            .expect("NATS already removed")
            .remove()
            .await;

        // returns only once the node itself knows: its client is the one that notices the connection drop
        timeout(NATS_NOTICE_TIMEOUT, async {
            while self.nats_client.connection_state() == State::Connected {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the node never noticed NATS was gone");
    }

    /// The presences Redis holds for the test app's channel `channel_id`, by connection id,
    /// e.g. `{"Ab3kQ9…": {"revision": 1, "user_id": "user", "payload": {"x": 1}}}`.
    pub(crate) async fn stored_presences(&self, channel_id: &str) -> HashMap<String, Value> {
        self.redis()
            .hash(&presence_key(channel_id))
            .await
            .into_iter()
            .map(|(conn_id, presence)| (conn_id, serde_json::from_str(&presence).unwrap()))
            .collect()
    }

    /// How long each presence of the test app's channel `channel_id` has left, by connection id,
    /// e.g. `{"Ab3kQ9…": 29.8s}`.
    pub(crate) async fn presence_ttls(&self, channel_id: &str) -> HashMap<String, Duration> {
        self.redis().field_ttls(&presence_key(channel_id)).await
    }

    /// The node's Redis, for what tests read from it or make it do.
    pub(crate) fn redis(&self) -> &TestRedis {
        self.redis.as_ref().expect("Redis was removed")
    }

    /// Publishes `payload` on `subject` as another node would, returning once it's sent.
    pub(crate) async fn publish(&self, subject: &str, payload: &str) {
        self.nats_client
            .publish(subject.to_owned(), payload.to_owned().into())
            .await
            .unwrap();

        self.nats_client.flush().await.unwrap();
    }

    /// Waits until NATS holds `expected` subscriptions on `subject`: the node subscribes and unsubscribes asynchronously.
    pub(crate) async fn wait_for_subscriptions(&self, subject: &str, expected: usize) {
        let nats = self.nats.as_ref().expect("NATS was removed");
        let mut count = nats.subscriptions(subject).await;

        let reached = timeout(NATS_NOTICE_TIMEOUT, async {
            while count != expected {
                tokio::time::sleep(Duration::from_millis(20)).await;
                count = nats.subscriptions(subject).await;
            }
        })
        .await;

        assert!(
            reached.is_ok(),
            "expected {expected} subscriptions on {subject}, NATS holds {count}"
        );
    }

    /// A token the node accepts.
    pub(crate) fn token(&self) -> String {
        let claims = Claims::new("app", "user");

        self.signing_key.sign(&claims).unwrap()
    }

    /// Sends `auth` with a token the node accepts, and waits for `auth_success`.
    pub(crate) async fn authenticate(&self, ws: &mut Client) {
        ws.send(to_message(&ClientMessage::Auth {
            token: self.token(),
        }))
        .await
        .unwrap();

        assert_eq!(
            next_reply(ws).await,
            to_message(&ServerMessage::AuthSuccess)
        );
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

/// The Redis key of the test app's channel `channel_id`, holding its presences,
/// e.g. `ch.app.T0nMGF0mGukMGIjoa3GBYQ`.
fn presence_key(channel_id: &str) -> String {
    format!("ch.app.{channel_id}")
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
