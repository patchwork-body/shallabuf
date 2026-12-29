mod redis;

use std::fmt;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;

use crate::server::{ConnId, channels::ChannelAddress};

pub use redis::RedisStorage;

#[derive(Debug, Serialize, Deserialize)]
pub struct PresenceRecord {
    pub revision: u64,
    pub user_id: String,

    /// The JSON object, serialized.
    pub payload: Box<RawValue>,
}

#[derive(Debug)]
pub struct Presence {
    pub conn_id: ConnId,
    pub record: PresenceRecord,
}

/// Holds the current value of every presence: at most one per connection in each channel.
#[async_trait]
pub trait PresenceStorage: fmt::Debug + Send + Sync {
    /// Stores new (or replaces existing) `record` as the presence of the connection `conn_id` in `channel`.
    ///
    /// # Errors
    ///
    /// Returns an error if the presence isn't stored.
    async fn put(
        &self,
        channel: &ChannelAddress,
        conn_id: &ConnId,
        record: &PresenceRecord,
    ) -> anyhow::Result<()>;

    /// Stores new (or replaces existing) `presences` in `channel`, in one write.
    ///
    /// # Errors
    ///
    /// Returns an error if the presences may not have been stored.
    async fn put_many(
        &self,
        channel: &ChannelAddress,
        presences: &[Presence],
    ) -> anyhow::Result<()>;

    /// Get every presence stored for `channel`.
    ///
    /// # Errors
    ///
    /// Returns an error if the channel's presences can't be read.
    async fn get_all(&self, channel: &ChannelAddress) -> anyhow::Result<Vec<Presence>>;

    /// Deletes the presence of the connection `conn_id` from each of `channels`.
    ///
    /// # Errors
    ///
    /// Returns an error if the presences may not have been deleted.
    async fn delete(&self, channels: &[ChannelAddress], conn_id: &ConnId) -> anyhow::Result<()>;

    /// Renews the TTL of the presences of the connections `conn_ids` in `channel`.
    /// Returns those the storage no longer has, e.g. lost to a restart or expired during an outage.
    ///
    /// # Errors
    ///
    /// Returns an error if the presences may not have been renewed.
    async fn refresh(
        &self,
        channel: &ChannelAddress,
        conn_ids: &[ConnId],
    ) -> anyhow::Result<Vec<ConnId>>;

    /// Stores `count` as listeners in `channel` on this node: how many of node's connections listen to the channel.
    /// It expires after the heartbeat TTL unless written again; a count of 0 deletes it.
    ///
    /// # Errors
    ///
    /// Returns an error if the count may not have been stored.
    async fn set_listeners_count(
        &self,
        channel: &ChannelAddress,
        count: usize,
    ) -> anyhow::Result<()>;

    /// The listeners in `channel` on every node, as each last wrote them.
    ///
    /// # Errors
    ///
    /// Returns an error if the counts can't be read.
    async fn get_listeners_count(&self, channel: &ChannelAddress) -> anyhow::Result<usize>;
}
