use anyhow::{Context, bail};
use async_nats::{HeaderMap, Subscriber, connection::State};
use tokio::time::timeout;

use super::ChannelAddress;
use crate::{
    config::NatsConfig,
    server::{connection::ConnId, protocol::OutgoingMessage},
};

/// The header naming the connection a published message comes from.
const CONN_ID_HEADER: &str = "Conn-Id";

/// Carries channel messages between nodes over NATS: one subject per channel.
#[derive(Debug, Clone)]
pub struct Bus {
    client: async_nats::Client,
    config: &'static NatsConfig,
}

impl Bus {
    pub const fn new(client: async_nats::Client, config: &'static NatsConfig) -> Self {
        Self { client, config }
    }

    /// Subscribes to the channel's subject, and waits until the subscription has been sent to NATS.
    ///
    /// # Errors
    ///
    /// Returns an error if:
    /// - the node isn't connected to NATS;
    /// - NATS refuses the subscription;
    /// - the subscription can't be sent to NATS;
    /// - NATS doesn't answer within the subscribe timeout;
    pub(in crate::server) async fn subscribe(
        &self,
        address: &ChannelAddress,
    ) -> anyhow::Result<Subscriber> {
        if self.client.connection_state() != State::Connected {
            bail!("subscribing to {address}: not connected to NATS");
        }

        timeout(self.config.subscribe_timeout(), async {
            let subscription = self
                .client
                .subscribe(address.to_string())
                .await
                .with_context(|| format!("subscribing to {address}"))?;

            // waits until the subscription has been written to the socket,
            // an update published in between, about one round trip, isn't delivered to this node
            self.client
                .flush()
                .await
                .with_context(|| format!("sending the subscription to {address}"))?;

            anyhow::Ok(subscription)
        })
        .await
        .with_context(|| format!("subscribing to {address}: no answer from NATS in time"))?
    }

    /// Serializes `msg` and publishes it to the channel's subject,
    /// with headers:
    /// {
    ///      [`CONN_ID_HEADER`]: sender of the message
    /// },
    ///
    /// # Errors
    ///
    /// Returns an error if:
    /// - the node isn't connected to NATS;
    /// - `msg` can't be serialized;
    /// - the NATS client is closed;
    /// - the NATS client's outgoing queue has no room within the publish timeout;
    pub(in crate::server) async fn publish(
        &self,
        address: &ChannelAddress,
        from: &ConnId,
        msg: &OutgoingMessage,
    ) -> anyhow::Result<()> {
        if self.client.connection_state() != State::Connected {
            bail!("publishing to {address}: not connected to NATS");
        }

        let payload = serde_json::to_vec(msg).context("serializing a message")?;

        timeout(
            self.config.publish_timeout(),
            self.client
                .publish_with_headers(address.to_string(), headers(from), payload.into()),
        )
        .await
        .with_context(|| format!("publishing to {address}: no room in the outgoing queue in time"))?
        .with_context(|| format!("publishing to {address}"))
    }

    /// Waits until every message published so far has been written to NATS.
    ///
    /// # Errors
    ///
    /// Returns an error if:
    /// - the node isn't connected to NATS;
    /// - the NATS client can't write the messages;
    /// - NATS doesn't answer within the publish timeout;
    pub(in crate::server) async fn flush(&self) -> anyhow::Result<()> {
        if self.client.connection_state() != State::Connected {
            bail!("flushing: not connected to NATS");
        }

        timeout(self.config.publish_timeout(), self.client.flush())
            .await
            .context("flushing: no answer from NATS in time")?
            .context("flushing")
    }
}

fn headers(from: &ConnId) -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(CONN_ID_HEADER, from.to_string().as_str());

    headers
}

pub(in crate::server) fn sender(headers: Option<&HeaderMap>) -> Option<ConnId> {
    headers?.get(CONN_ID_HEADER)?.as_str().parse().ok()
}

#[cfg(test)]
mod tests {
    use async_nats::HeaderMap;

    use super::{CONN_ID_HEADER, headers, sender};
    use crate::server::connection::ConnId;

    #[test]
    fn sender_is_connection_headers_name() {
        let conn_id = ConnId::new();

        assert_eq!(sender(Some(&headers(&conn_id))), Some(conn_id));
    }

    #[test]
    fn message_without_connection_id_has_no_sender() {
        let mut invalid = HeaderMap::new();
        invalid.insert(CONN_ID_HEADER, "not a connection id");

        assert_eq!(sender(None), None);
        assert_eq!(sender(Some(&HeaderMap::new())), None);
        assert_eq!(sender(Some(&invalid)), None);
    }
}
