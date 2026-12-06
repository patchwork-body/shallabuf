use std::{collections::HashMap, fmt, time::Duration};

use ::redis::{
    AsyncCommands, Client, RedisResult,
    aio::{ConnectionManager, ConnectionManagerConfig},
};
use anyhow::Context;
use async_trait::async_trait;
use tokio::time::timeout;
use tracing::{info, warn};

use super::{Presence, PresenceRecord, PresenceStorage};
use crate::{
    config::RedisConfig,
    server::{channels::ChannelAddress, connection::ConnId},
};

pub struct RedisStorage {
    redis: ConnectionManager,
    timeout: Duration,
}

impl RedisStorage {
    /// Connects to Redis, retrying until it answers, for at most the configured connect timeout.
    /// Failing is meant to be fatal.
    ///
    /// Once connected, the connection manager reconnects on its own whenever the connection drops.
    ///
    /// # Errors
    ///
    /// Returns an error if:
    /// - the Redis URL can't be used;
    /// - Redis refuses every attempt to connect;
    /// - Redis doesn't answer within the connect timeout;
    pub async fn connect(config: &RedisConfig) -> anyhow::Result<Self> {
        let client = Client::open(config.url()).context("opening the Redis client")?;
        let manager_config =
            ConnectionManagerConfig::new().set_connection_timeout(config.connect_timeout());

        let redis = timeout(
            config.connect_timeout(),
            ConnectionManager::new_with_config(client, manager_config),
        )
        .await
        .context("no connection to Redis within the connect timeout")?
        .context("connecting to Redis")?;

        info!("connected to Redis");

        Ok(Self {
            redis,
            timeout: config.timeout(),
        })
    }

    /// Runs `command` within the timeout including reconnect.
    /// The connection manager sets no limit of its own, and a command waits for as long as a reconnect takes.
    async fn bounded<T>(
        &self,
        what: &str,
        command: impl Future<Output = RedisResult<T>>,
    ) -> anyhow::Result<T> {
        timeout(self.timeout, command)
            .await
            .with_context(|| format!("{what}: no reply from Redis within the timeout"))?
            .context(what.to_owned())
    }
}

/// Leaves out the connection manager, which has no `Debug`.
impl fmt::Debug for RedisStorage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RedisStorage")
            .field("timeout", &self.timeout)
            .finish_non_exhaustive()
    }
}

#[async_trait]
impl PresenceStorage for RedisStorage {
    async fn put(
        &self,
        channel: &ChannelAddress,
        conn_id: &ConnId,
        record: &PresenceRecord,
    ) -> anyhow::Result<()> {
        let record = serde_json::to_string(record).context("serializing the presence")?;
        let mut redis = self.redis.clone();

        self.bounded(
            &format!("HSET {channel}"),
            redis.hset::<_, _, _, ()>(channel.as_str(), conn_id.to_string(), record),
        )
        .await
    }

    async fn all(&self, channel: &ChannelAddress) -> anyhow::Result<Vec<Presence>> {
        let mut redis = self.redis.clone();

        let hash: HashMap<String, String> = self
            .bounded(
                &format!("HGETALL {channel}"),
                redis.hgetall(channel.as_str()),
            )
            .await?;

        let presences = hash
            .into_iter()
            .filter_map(|(field, record)| {
                let read = field
                    .parse::<ConnId>()
                    .map_err(anyhow::Error::from)
                    .and_then(|conn_id| {
                        let record = serde_json::from_str(&record)?;
                        Ok(Presence { conn_id, record })
                    });

                read.inspect_err(|e| {
                    warn!(%channel, %field, "skipping a field that isn't a presence: {e}");
                })
                .ok()
            })
            .collect();

        Ok(presences)
    }

    async fn delete(&self, channels: &[ChannelAddress], conn_id: &ConnId) -> anyhow::Result<()> {
        let field = conn_id.to_string();

        // one round trip for all of them
        let mut pipe = ::redis::pipe();

        for channel in channels {
            pipe.hdel(channel.as_str(), &field).ignore();
        }

        let mut redis = self.redis.clone();

        self.bounded("HDEL", pipe.query_async::<()>(&mut redis))
            .await
    }
}
