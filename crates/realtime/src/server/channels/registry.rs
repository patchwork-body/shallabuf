use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
    time::Duration,
};

use anyhow::Context;
use futures_util::{StreamExt, future::join_all};
use protocol::{PresenceOwner, ServerMessage};
use serde_json::{Map, Value, value::RawValue};
use thiserror::Error;
use tokio::{
    sync::Mutex,
    time::{Instant, MissedTickBehavior, interval_at},
};
use tokio_tungstenite::tungstenite::Utf8Bytes;
use tokio_util::{sync::CancellationToken, task::TaskTracker};
use tracing::{debug, warn};

use super::{
    ChannelAddress,
    bus::{self, Bus},
    storage::{self, PresenceRecord, PresenceStorage},
    subscribers::{Delivery, Presence, Subscriber, Subscribers},
};

use crate::{
    config::Config,
    server::{ConnId, outbox::Outbox},
};

/// Why a presence write failed.
#[derive(Debug, Error)]
pub(in crate::server) enum WritePresenceError {
    #[error("not a member of this channel")]
    NotAMember,

    /// Refused: the write moved the presence's epoch on to `epoch`,
    /// and the presence keeps its value, `presence`.
    #[error("presence is {size} bytes, over the limit of {max}")]
    TooLarge {
        size: usize,
        max: usize,
        epoch: u32,
        presence: Option<Box<RawValue>>,
    },

    /// No refusal ever gave out the write's epoch: a client bug.
    #[error("write from epoch {epoch}, ahead of the presence's epoch {current}")]
    FutureEpoch { epoch: u32, current: u32 },

    /// Only a fresh connection, starting its presences over at epoch 0, can write again.
    #[error("the presence's epoch can't count another refusal")]
    EpochExhausted,

    /// Redis didn't store the presence, so it can't be broadcast.
    #[error("storing the presence in Redis")]
    Unstored(#[source] anyhow::Error),

    /// NATS didn't take the presence, so other members don't get it.
    #[error("broadcasting the presence over NATS")]
    Unpublished(#[source] anyhow::Error),
}

#[derive(Debug)]
struct Channel {
    /// Stops the channel's task: on its last local leave, or on node shutdown.
    stop_token: CancellationToken,
    subscribers: Arc<Subscribers>,
}

#[derive(Debug)]
struct Channels {
    /// The channels this node follows, by NATS subject.
    by_subject: HashMap<ChannelAddress, Channel>,

    /// The ids of the channels each connection has joined.
    by_conn: HashMap<ConnId, HashSet<String>>,
}

impl Channels {
    fn new() -> Self {
        Self {
            by_subject: HashMap::new(),
            by_conn: HashMap::new(),
        }
    }

    /// Takes the channel off the connection's list, and drops the list once it's empty.
    fn unlist(&mut self, channel_id: &str, conn_id: &ConnId) {
        if let Some(channel_ids) = self.by_conn.get_mut(conn_id) {
            channel_ids.remove(channel_id);

            if channel_ids.is_empty() {
                self.by_conn.remove(conn_id);
            }
        }
    }

    /// Removes the connection from the channel, and stops the channel if it was the last one.
    /// Returns whether the connection had a presence there.
    async fn leave(&mut self, app_id: &str, channel_id: &str, conn_id: &ConnId) -> bool {
        self.unlist(channel_id, conn_id);

        let subject = ChannelAddress::new(app_id, channel_id);

        let Some(channel) = self.by_subject.get(&subject) else {
            return false;
        };

        let mut subscribers = channel.subscribers.lock().await;

        let had_presence = subscribers
            .remove(conn_id)
            .is_some_and(|subscriber| subscriber.presence.value.is_some());

        if !subscribers.is_empty() {
            return had_presence;
        }

        drop(subscribers);

        if let Some(channel) = self.by_subject.remove(&subject) {
            channel.stop_token.cancel();
        }

        had_presence
    }

    /// Removes the channel and takes it off every subscriber's list,
    /// unless its subject already belongs to a newer channel.
    async fn forget(&mut self, app_id: &str, channel_id: &str, subscribers: &Arc<Subscribers>) {
        let subject = ChannelAddress::new(app_id, channel_id);

        let is_same_channel = self
            .by_subject
            .get(&subject)
            .is_some_and(|channel| Arc::ptr_eq(&channel.subscribers, subscribers));

        if !is_same_channel {
            return;
        }

        self.by_subject.remove(&subject);

        for conn_id in subscribers.lock().await.keys() {
            self.unlist(channel_id, conn_id);
        }
    }
}

/// The channels this node follows, shared by all its connections.
#[derive(Clone, Debug)]
pub struct Registry {
    bus: Bus,
    storage: Arc<dyn PresenceStorage>,
    config: &'static Config,
    shutdown_token: CancellationToken,
    channels: Arc<Mutex<Channels>>,
    task_tracker: TaskTracker,
}

impl Registry {
    pub fn new(
        bus: Bus,
        storage: Arc<dyn PresenceStorage>,
        config: &'static Config,
        shutdown_token: CancellationToken,
    ) -> Self {
        Self {
            bus,
            storage,
            config,
            shutdown_token,
            channels: Arc::new(Mutex::new(Channels::new())),
            task_tracker: TaskTracker::new(),
        }
    }

    /// The local subscribers of the channel at `address`.
    async fn get_subscribers(&self, address: &ChannelAddress) -> Option<Arc<Subscribers>> {
        self.channels
            .lock()
            .await
            .by_subject
            .get(address)
            .map(|channel| Arc::clone(&channel.subscribers))
    }

    /// Whether the connection is in the channel.
    pub(in crate::server) async fn is_member(&self, channel_id: &str, conn_id: &ConnId) -> bool {
        self.channels
            .lock()
            .await
            .by_conn
            .get(conn_id)
            .is_some_and(|channel_ids| channel_ids.contains(channel_id))
    }

    /// Adds the connection to the channel, holding its updates until [`Self::start_receiving`].
    /// Cancelling `drop_connection_token` drops the connection.
    /// A connection already in the channel keeps its entry.
    ///
    /// # Errors
    ///
    /// Returns an error if:
    /// - the node isn't connected to NATS;
    /// - NATS refuses the subscription;
    /// - the subscription can't be sent to NATS;
    /// - NATS doesn't answer within the subscribe timeout;
    pub(in crate::server) async fn join(
        &self,
        app_id: &str,
        user_id: &str,
        channel_id: &str,
        conn_id: ConnId,
        outbox: Outbox,
        drop_connection_token: CancellationToken,
    ) -> anyhow::Result<()> {
        let subject = ChannelAddress::new(app_id, channel_id);
        let subscriber = Subscriber {
            outbox,
            user_id: user_id.to_owned(),
            drop_connection_token,
            presence: Presence::default(),
            delivery: Delivery::Holding(Vec::new()),
        };

        let mut channels = self.channels.lock().await;

        if let Some(channel) = channels.by_subject.get(&subject) {
            channel
                .subscribers
                .lock()
                .await
                .entry(conn_id)
                .or_insert(subscriber);

            channels
                .by_conn
                .entry(conn_id)
                .or_default()
                .insert(channel_id.to_owned());

            return Ok(());
        }

        // bounded by the subscribe timeout: `channels` stays locked until NATS answers
        let subscription = self.bus.subscribe(&subject).await?;

        let stop_token = self.shutdown_token.child_token();
        let subscribers = Arc::new(Subscribers::with(conn_id, subscriber));

        channels.by_subject.insert(
            subject.clone(),
            Channel {
                stop_token: stop_token.clone(),
                subscribers: Arc::clone(&subscribers),
            },
        );

        channels
            .by_conn
            .entry(conn_id)
            .or_default()
            .insert(channel_id.to_owned());

        drop(channels);

        self.task_tracker.spawn(heartbeat_loop(
            subject.clone(),
            Arc::clone(&subscribers),
            Arc::clone(&self.storage),
            self.config.channel.heartbeat_interval(),
            stop_token.clone(),
        ));

        self.task_tracker.spawn(fan_out_loop(
            app_id.to_owned(),
            channel_id.to_owned(),
            subscription,
            subscribers,
            Arc::clone(&self.channels),
            self.config.server.max_outgoing_message_bytes(),
            stop_token,
        ));

        Ok(())
    }

    /// Queues the updates held for the connection, FIFO,
    /// then lets fan-out deliver the channel's updates straight to its outbox.
    /// Call it once the connection's `joined` and snapshot are queued.
    ///
    /// # Errors
    ///
    /// Returns an error if:
    /// - more updates arrived while holding than the connection's outbox holds;
    /// - the held updates aren't all queued within the send timeout;
    /// - the connection has ended;
    pub(in crate::server) async fn start_receiving(
        &self,
        app_id: &str,
        channel_id: &str,
        conn_id: &ConnId,
    ) -> anyhow::Result<()> {
        let address = ChannelAddress::new(app_id, channel_id);

        let Some(subscribers) = self.get_subscribers(&address).await else {
            return Ok(());
        };

        subscribers
            .catch_up(conn_id, self.config.server.send_timeout())
            .await
    }

    /// Every presence stored for the channel, except the connection's own.
    ///
    /// # Errors
    ///
    /// Returns an error if the storage can't read the channel's presences.
    pub(in crate::server) async fn snapshot(
        &self,
        app_id: &str,
        channel_id: &str,
        conn_id: &ConnId,
    ) -> anyhow::Result<Vec<storage::Presence>> {
        let mut presences = self
            .storage
            .all(&ChannelAddress::new(app_id, channel_id))
            .await?;

        presences.retain(|presence| presence.conn_id != *conn_id);

        Ok(presences)
    }

    /// Replaces the connection's presence in the channel, and increments its version.
    ///
    /// # Errors
    ///
    /// Returns an error if:
    /// - the connection isn't a member of the channel;
    /// - the write's epoch is ahead of the presence's;
    /// - the presence is over its size limit, which moves its epoch on;
    /// - storage doesn't store it within the command timeout;
    /// - the bus doesn't take it within the publish timeout;
    pub(in crate::server) async fn set_presence(
        &self,
        app_id: &str,
        user_id: &str,
        channel_id: &str,
        conn_id: &ConnId,
        payload: Box<RawValue>,
        epoch: u32,
    ) -> Result<(), WritePresenceError> {
        let address = ChannelAddress::new(app_id, channel_id);

        let subscribers = self
            .get_subscribers(&address)
            .await
            .ok_or(WritePresenceError::NotAMember)?;

        let mut subscribers = subscribers.lock().await;

        let subscriber = subscribers
            .get_mut(conn_id)
            .ok_or(WritePresenceError::NotAMember)?;

        // only this connection writes its presence, one message at a time
        let presence = &mut subscriber.presence;

        if presence.is_stale(epoch)? {
            debug!(%conn_id, channel_id, epoch, current = presence.epoch, "write from an earlier epoch ignored");
            return Ok(());
        }

        let max_payload_size = self.config.channel.max_state_bytes();
        let payload_size = payload.get().len();

        if payload_size > max_payload_size {
            let epoch = presence
                .next_epoch()
                .ok_or(WritePresenceError::EpochExhausted)?;

            return Err(WritePresenceError::TooLarge {
                size: payload_size,
                max: max_payload_size,
                epoch,
                presence: presence.value.clone(),
            });
        }

        presence.set(payload.clone());
        let revision = presence.revision;

        drop(subscribers);

        let record = PresenceRecord {
            revision,
            user_id: user_id.to_owned(),
            payload,
        };

        self.storage
            .put(&address, conn_id, &record)
            .await
            .map_err(WritePresenceError::Unstored)?;

        let msg = ServerMessage::PresenceArrived {
            channel: channel_id.to_owned(),
            from: PresenceOwner {
                user_id: record.user_id,
                conn_id: conn_id.to_string(),
            },
            payload: record.payload,
        };

        // publish after the storage write: a node reading storage never gets a version older than one already broadcast
        self.bus
            .publish(&address, conn_id, &msg)
            .await
            .map_err(WritePresenceError::Unpublished)
    }

    /// Merges `patch` into the connection's presence in the channel (RFC 7396).
    ///
    /// # Errors
    ///
    /// Returns an error if:
    /// - the connection isn't a member of the channel;
    /// - the write's epoch is ahead of the presence's;
    /// - the merged presence is over its size limit, which moves its epoch on;
    /// - storage doesn't store it within the command timeout;
    /// - the bus doesn't take it within the publish timeout;
    pub(in crate::server) async fn patch_presence(
        &self,
        app_id: &str,
        user_id: &str,
        channel_id: &str,
        conn_id: &ConnId,
        patch: Box<RawValue>,
        epoch: u32,
    ) -> Result<(), WritePresenceError> {
        let address = ChannelAddress::new(app_id, channel_id);

        let subscribers = self
            .get_subscribers(&address)
            .await
            .ok_or(WritePresenceError::NotAMember)?;

        let mut subscribers = subscribers.lock().await;

        let subscriber = subscribers
            .get_mut(conn_id)
            .ok_or(WritePresenceError::NotAMember)?;

        // only this connection writes its presence, one message at a time
        let presence = &mut subscriber.presence;

        if presence.is_stale(epoch)? {
            debug!(%conn_id, channel_id, epoch, current = presence.epoch, "write from an earlier epoch ignored");
            return Ok(());
        }

        let parsed_patch = serde_json::from_str::<Map<String, Value>>(patch.get())
            .context("parsing the patch")
            .map_err(WritePresenceError::Unstored)?;

        let payload = presence
            .merged(&parsed_patch)
            .map_err(WritePresenceError::Unstored)?;

        let max_payload_size = self.config.channel.max_state_bytes();
        let payload_size = payload.get().len();

        if payload_size > max_payload_size {
            let epoch = presence
                .next_epoch()
                .ok_or(WritePresenceError::EpochExhausted)?;

            return Err(WritePresenceError::TooLarge {
                size: payload_size,
                max: max_payload_size,
                epoch,
                presence: presence.value.clone(),
            });
        }

        // a first write has no value to patch
        let patch_as_first_presence = presence.value.is_none();

        presence.set(payload.clone());
        let revision = presence.revision;

        drop(subscribers);

        let record = PresenceRecord {
            revision,
            user_id: user_id.to_owned(),
            payload,
        };

        self.storage
            .put(&address, conn_id, &record)
            .await
            .map_err(WritePresenceError::Unstored)?;

        let channel = channel_id.to_owned();
        let from = PresenceOwner {
            user_id: record.user_id,
            conn_id: conn_id.to_string(),
        };

        let msg = if patch_as_first_presence {
            ServerMessage::PresenceArrived {
                channel,
                from,
                payload: record.payload,
            }
        } else {
            ServerMessage::PresencePatched {
                channel,
                from,
                payload: patch,
            }
        };

        // publish after the storage write: a node reading storage never gets a version older than one already broadcast
        self.bus
            .publish(&address, conn_id, &msg)
            .await
            .map_err(WritePresenceError::Unpublished)
    }

    /// Removes the connection from the channel, and deletes its presence.
    pub(in crate::server) async fn leave(
        &self,
        app_id: &str,
        user_id: &str,
        channel_id: &str,
        conn_id: &ConnId,
    ) {
        let had_presence = self
            .channels
            .lock()
            .await
            .leave(app_id, channel_id, conn_id)
            .await;

        if had_presence {
            self.depart(app_id, user_id, &[channel_id.to_owned()], conn_id)
                .await;
        }
    }

    /// Removes the connection from every channel it's in, and deletes its presences.
    pub(in crate::server) async fn leave_all(&self, app_id: &str, user_id: &str, conn_id: &ConnId) {
        let mut channels = self.channels.lock().await;

        let Some(channel_ids) = channels.by_conn.remove(conn_id) else {
            return;
        };

        let mut with_presence = Vec::new();

        for channel_id in channel_ids {
            if channels.leave(app_id, &channel_id, conn_id).await {
                with_presence.push(channel_id);
            }
        }

        drop(channels);

        self.depart(app_id, user_id, &with_presence, conn_id).await;
    }

    /// Deletes the connection's presence from each of `channel_ids`,
    /// then broadcasts its departure to their other members.
    /// A failure is logged: the connection is out of the channels either way.
    async fn depart(&self, app_id: &str, user_id: &str, channel_ids: &[String], conn_id: &ConnId) {
        let addresses: Vec<_> = channel_ids
            .iter()
            .map(|channel_id| ChannelAddress::new(app_id, channel_id))
            .collect();

        // deleted first: a node reading storage after the broadcast doesn't see the presence
        self.delete_presences(&addresses, conn_id).await;

        // broadcast that presences for the user are gone for every other subscribers in the channels.
        // all at once: waiting for room in the outgoing queue takes one publish timeout, not one per channel
        join_all(
            channel_ids
                .iter()
                .zip(&addresses)
                .map(|(channel_id, address)| async move {
                    let departed = ServerMessage::PresenceDeparted {
                        channel: channel_id.clone(),
                        from: PresenceOwner {
                            user_id: user_id.to_owned(),
                            conn_id: conn_id.to_string(),
                        },
                    };

                    if let Err(e) = self.bus.publish(address, conn_id, &departed).await {
                        warn!(%conn_id, %address, "departure not broadcast: {e:#}");
                    }
                }),
        )
        .await;
    }

    /// Deletes the connection's presence from each channel in `channels`.
    /// A failure is logged and leaves the presences stored:
    /// the connection is out of the channels either way.
    async fn delete_presences(&self, channels: &[ChannelAddress], conn_id: &ConnId) {
        if channels.is_empty() {
            return;
        }

        if let Err(e) = self.storage.delete(channels, conn_id).await {
            warn!(%conn_id, ?channels, "presences left in storage: {e:#}");
        }
    }

    /// Stops every channel's task and waits until they've all unsubscribed and ended.
    pub(in crate::server) async fn close(&self) {
        self.shutdown_token.cancel();
        self.task_tracker.close();
        self.task_tracker.wait().await;

        if let Err(e) = self.bus.flush().await {
            warn!("messages to NATS lost: {e:#}");
        }
    }
}

/// Renews the TTL of this node's presences in the channel at `subject` every `interval`,
/// and writes back those the storage lost, until `stop_token` is cancelled.
async fn heartbeat_loop(
    subject: ChannelAddress,
    subscribers: Arc<Subscribers>,
    storage: Arc<dyn PresenceStorage>,
    interval: Duration,
    stop_token: CancellationToken,
) {
    // skip one heartbeat interval, no presence can expire yet
    let mut heartbeat = interval_at(Instant::now() + interval, interval);
    heartbeat.set_missed_tick_behavior(MissedTickBehavior::Delay);

    loop {
        tokio::select! {
            () = stop_token.cancelled() => break,
            _ = heartbeat.tick() => {
                // collected under the lock, released before Redis is called
                let subscribers_with_presence: Vec<ConnId> = subscribers
                    .lock()
                    .await
                    .iter()
                    .filter(|(_, subscriber)| subscriber.presence.value.is_some())
                    .map(|(conn_id, _)| *conn_id)
                    .collect();

                // a failed heartbeat is retried on the next tick: the TTL outlasts several
                // those subscribers presences that weren't found in the storage shall be restored from the node's memory
                let subscribers_with_missing_presences = match storage.refresh(&subject, &subscribers_with_presence).await {
                    Ok(missing) => missing,
                    Err(e) => {
                        warn!(%subject, "presences not renewed: {e:#}");
                        continue;
                    }
                };

                if subscribers_with_missing_presences.is_empty() {
                    continue;
                }

                // restore the missing presences
                let subscribers = subscribers.lock().await;

                let presences: Vec<storage::Presence> = subscribers_with_missing_presences
                    .iter()
                    .filter_map(|conn_id| {
                        let subscriber = subscribers.get(conn_id)?;
                        let payload = subscriber.presence.value.clone()?;

                        Some(storage::Presence {
                            conn_id: *conn_id,
                            record: PresenceRecord {
                                revision: subscriber.presence.revision,
                                user_id: subscriber.user_id.clone(),
                                payload,
                            },
                        })
                    })
                    .collect();

                if let Err(e) = storage.put_many(&subject, &presences).await {
                    warn!(%subject, "lost presences not written back: {e:#}");
                }

                drop(subscribers);
            }
        }
    }
}

/// Delivers each update NATS sends for the channel to its local subscribers,
/// until `stop_token` is cancelled or NATS ends the subscription.
async fn fan_out_loop(
    app_id: String,
    channel_id: String,
    mut subscription: async_nats::Subscriber,
    subscribers: Arc<Subscribers>,
    channels: Arc<Mutex<Channels>>,
    max_message_bytes: usize,
    stop_token: CancellationToken,
) {
    let subject = ChannelAddress::new(&app_id, &channel_id);

    // cancel stop_token once dropped. Unsubscribe from the channel shall also stop heartbeat
    let _stop_heartbeat = stop_token.clone().drop_guard();

    loop {
        tokio::select! {
            () = stop_token.cancelled() => break,
            msg = subscription.next() => {
                let Some(msg) = msg else {
                    warn!(%subject, "NATS ended the subscription");

                    channels.lock().await.forget(&app_id, &channel_id, &subscribers).await;
                    return;
                };

                let sender = bus::sender(msg.headers.as_ref());

                let text = match Utf8Bytes::try_from(msg.payload) {
                    Ok(text) => text,
                    Err(e) => {
                        warn!(%subject, error = %e, "NATS update isn't UTF-8");
                        continue;
                    }
                };

                // no connection could take it: an outbox refuses a message over the outgoing cap
                if text.len() > max_message_bytes {
                    warn!(%subject, size = text.len(), max = max_message_bytes, "NATS update is over the outgoing message cap");
                    continue;
                }

                subscribers.deliver(&text, sender.as_ref(), &subject).await;
            }
        }
    }

    let _ = subscription.unsubscribe().await;
}
