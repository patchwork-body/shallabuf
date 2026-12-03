use anyhow::Context;
use redis::{
    Client,
    aio::{ConnectionManager, ConnectionManagerConfig},
};
use tokio::time::timeout;
use tracing::info;

use crate::config::RedisConfig;

/// Connects to Redis, retrying until it answers, for at most the configured connect timeout.
/// Failing is meant to be fatal.
///
/// Once connected, the manager reconnects on its own whenever the connection drops.
/// It sets no limit on a command: each caller bounds its own with the command timeout,
/// which also covers waiting for a reconnect.
///
/// # Errors
///
/// Returns an error if:
/// - the Redis URL can't be used;
/// - Redis refuses every attempt to connect;
/// - Redis doesn't answer within the connect timeout;
pub async fn connect(config: &RedisConfig) -> anyhow::Result<ConnectionManager> {
    let client = Client::open(config.url()).context("opening the Redis client")?;
    let manager_config =
        ConnectionManagerConfig::new().set_connection_timeout(config.connect_timeout());

    let manager = timeout(
        config.connect_timeout(),
        ConnectionManager::new_with_config(client, manager_config),
    )
    .await
    .context("no connection to Redis within the connect timeout")?
    .context("connecting to Redis")?;

    info!("connected to Redis");

    Ok(manager)
}
