use std::sync::Arc;

use anyhow::Context;
use bootstrap::shutdown_listener;
use dotenvy::dotenv;
use realtime::{
    auth::jwks,
    config::Config,
    nats,
    server::{Bus, NodeId, RedisStorage, Registry, WsServer},
};
use tokio_util::sync::CancellationToken;
use tracing::{error, info};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    if let Err(e) = dotenv()
        && !e.not_found()
    {
        return Err(e).context("loading .env");
    }

    let _log_guard = bootstrap::init()?;
    info!(version = env!("CARGO_PKG_VERSION"), "starting");

    run().await.inspect_err(|e| error!("exiting: {e:#}"))
}

/// # Errors
///
/// Returns an error if:
/// - the config can't be loaded;
/// - the JWKS can't be fetched from the auth service;
/// - NATS can't be reached;
/// - Redis can't be reached;
/// - the server fails to start;
/// - the server encounters a fatal error while running;
async fn run() -> anyhow::Result<()> {
    let config: &'static Config = Box::leak(Box::new(Config::from_env()?));

    let jwks_client =
        jwks::Client::new(config.auth.jwks_url().clone()).context("building the JWKS client")?;

    let jwks = jwks_client.fetch().await.context("fetching the JWKS")?;
    info!(keys = jwks.keys.len(), max_age = ?jwks.max_age, "fetched the JWKS");

    let refresh_loop = jwks::RefreshLoop::new(jwks_client, jwks.keys);
    let (nats, nats_events) = nats::connect(&config.nats).await?;
    let nats_watcher = nats::ConnectionWatcher::new(nats_events);
    let node_id = NodeId::random();
    info!(%node_id, "node id, naming this node's field in every channel's listener counts");

    let storage = Arc::new(RedisStorage::connect(config, node_id).await?);
    let bus = Bus::new(nats, &config.nats);
    let keyring = refresh_loop.keyring();

    let shutdown_token = CancellationToken::new();
    let registry = Registry::new(bus, storage, config, shutdown_token.clone());
    let shutdown = shutdown_listener(shutdown_token.clone())?;
    let server = WsServer::bind(&config.server).await?;

    let ((), served, (), watched) = tokio::join!(
        shutdown,
        server.run(&keyring, &registry, shutdown_token.clone()),
        refresh_loop.run(
            jwks.max_age,
            config.auth.jwks_refresh_min_interval(),
            shutdown_token.clone()
        ),
        nats_watcher.run(config.nats.grace_period(), shutdown_token),
    );

    watched.and(served)
}
