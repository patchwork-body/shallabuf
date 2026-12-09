mod redis;

use std::fmt;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;

use crate::server::{channels::ChannelAddress, connection::ConnId};

pub use redis::RedisStorage;

#[derive(Debug, Serialize, Deserialize)]
pub struct PresenceRecord {
    pub version: u64,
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

    /// Get every presence stored for `channel`.
    ///
    /// # Errors
    ///
    /// Returns an error if the channel's presences can't be read.
    async fn all(&self, channel: &ChannelAddress) -> anyhow::Result<Vec<Presence>>;

    /// Deletes the presence of the connection `conn_id` from each of `channels`.
    ///
    /// # Errors
    ///
    /// Returns an error if the presences may not have been deleted.
    async fn delete(&self, channels: &[ChannelAddress], conn_id: &ConnId) -> anyhow::Result<()>;
}
