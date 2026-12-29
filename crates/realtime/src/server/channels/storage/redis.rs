use std::{collections::HashMap, fmt, time::Duration};

use ::redis::{
    AsyncCommands, Client, ExpireOption, HashFieldExpirationOptions, IntegerReplyOrNoOp,
    RedisResult, SetExpiry,
    aio::{ConnectionManager, ConnectionManagerConfig},
};
use anyhow::Context;
use async_trait::async_trait;
use tokio::time::timeout;
use tracing::{info, warn};

use super::{Presence, PresenceRecord, PresenceStorage};
use crate::{
    config::Config,
    server::{ConnId, NodeId, channels::ChannelAddress},
};

pub struct RedisStorage {
    redis: ConnectionManager,
    timeout: Duration,
    presence_ttl_ms: u64,

    /// Names this node's field in every channel's listener counts.
    node_id: String,
}

impl RedisStorage {
    /// Connects to Redis, retrying until it answers, for at most the configured connect timeout.
    /// Failing is meant to be fatal.
    ///
    /// Every presence it stores expires after the channels' heartbeat TTL unless renewed.
    /// Once connected, the connection manager reconnects on its own whenever the connection drops.
    ///
    /// # Errors
    ///
    /// Returns an error if:
    /// - the Redis URL can't be used;
    /// - Redis refuses every attempt to connect;
    /// - Redis doesn't answer within the connect timeout;
    pub async fn connect(config: &Config, node_id: NodeId) -> anyhow::Result<Self> {
        let client = Client::open(config.redis.url()).context("opening the Redis client")?;
        let manager_config =
            ConnectionManagerConfig::new().set_connection_timeout(config.redis.connect_timeout());

        let redis = timeout(
            config.redis.connect_timeout(),
            ConnectionManager::new_with_config(client, manager_config),
        )
        .await
        .context("no connection to Redis within the connect timeout")?
        .context("connecting to Redis")?;

        info!("connected to Redis");

        // whole milliseconds, at least 1: Redis refuses an expiry of 0
        let presence_ttl_ms = u64::try_from(config.channel.heartbeat_ttl().as_millis())
            .unwrap_or(u64::MAX)
            .max(1);

        Ok(Self {
            redis,
            timeout: config.redis.timeout(),
            presence_ttl_ms,
            node_id: node_id.to_string(),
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
            .field("presence_ttl_ms", &self.presence_ttl_ms)
            .field("node_id", &self.node_id)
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

        let expiration = HashFieldExpirationOptions::default()
            .set_expiration(SetExpiry::PX(self.presence_ttl_ms));

        let mut redis = self.redis.clone();

        // sets the field's TTL with its value: a presence that changes never waits on a heartbeat
        self.bounded(
            &format!("HSETEX {channel}"),
            redis.hset_ex::<_, _, _, ()>(
                channel.as_str(),
                &expiration,
                &[(conn_id.to_string(), record)],
            ),
        )
        .await
    }

    async fn put_many(
        &self,
        channel: &ChannelAddress,
        presences: &[Presence],
    ) -> anyhow::Result<()> {
        // Redis refuses `FIELDS 0`
        if presences.is_empty() {
            return Ok(());
        }

        let fields = presences
            .iter()
            .map(|presence| {
                let record =
                    serde_json::to_string(&presence.record).context("serializing the presence")?;

                Ok((presence.conn_id.to_string(), record))
            })
            .collect::<anyhow::Result<Vec<_>>>()?;

        let expiration = HashFieldExpirationOptions::default()
            .set_expiration(SetExpiry::PX(self.presence_ttl_ms));

        let mut redis = self.redis.clone();

        // one command for every field, each with a fresh TTL
        self.bounded(
            &format!("HSETEX {channel}"),
            redis.hset_ex::<_, _, _, ()>(channel.as_str(), &expiration, &fields),
        )
        .await
    }

    async fn get_all(&self, channel: &ChannelAddress) -> anyhow::Result<Vec<Presence>> {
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

    async fn refresh(
        &self,
        channel: &ChannelAddress,
        conn_ids: &[ConnId],
    ) -> anyhow::Result<Vec<ConnId>> {
        // Redis refuses `FIELDS 0`
        if conn_ids.is_empty() {
            return Ok(Vec::new());
        }

        let fields: Vec<String> = conn_ids.iter().map(ToString::to_string).collect();
        let ttl_ms = i64::try_from(self.presence_ttl_ms).unwrap_or(i64::MAX);
        let mut redis = self.redis.clone();

        // one reply per field, in the order of `fields`, e.g. `[1, 1, -2]`:
        // 1 renewed, -2 (`NotExists`) gone from the hash, or the whole hash gone
        let replies: Vec<IntegerReplyOrNoOp> = self
            .bounded(
                &format!("HPEXPIRE {channel}"),
                redis.hpexpire(channel.as_str(), ttl_ms, ExpireOption::NONE, &fields),
            )
            .await?;

        let missing = conn_ids
            .iter()
            .zip(replies)
            .filter(|(_, reply)| matches!(reply, IntegerReplyOrNoOp::NotExists))
            .map(|(conn_id, _)| *conn_id)
            .collect();

        Ok(missing)
    }

    async fn set_listeners_count(
        &self,
        channel: &ChannelAddress,
        count: usize,
    ) -> anyhow::Result<()> {
        let key = channel.listeners_key();
        let mut redis = self.redis.clone();

        let expiration = HashFieldExpirationOptions::default()
            .set_expiration(SetExpiry::PX(self.presence_ttl_ms));

        self.bounded(
            &format!("HSETEX {key}"),
            redis.hset_ex::<_, _, _, ()>(&key, &expiration, &[(&self.node_id, count)]),
        )
        .await
    }

    async fn get_listeners_count(&self, channel: &ChannelAddress) -> anyhow::Result<usize> {
        let key = channel.listeners_key();
        let mut redis = self.redis.clone();

        // values only: the node ids naming the fields aren't needed for the sum
        let counts: Vec<String> = self
            .bounded(&format!("HVALS {key}"), redis.hvals(&key))
            .await?;

        let total = counts
            .iter()
            .filter_map(|count| {
                count
                    .parse::<usize>()
                    .inspect_err(|e| warn!(%channel, %count, "skipping a listener count that isn't a number: {e}"))
                    .ok()
            })
            .sum();

        Ok(total)
    }
}
