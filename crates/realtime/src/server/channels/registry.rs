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

/// Why a join failed.
#[derive(Debug, Error)]
pub(in crate::server) enum JoinError {
    /// The connection is in the channel already: a repeat join takes no slot, and gets no new snapshot.
    #[error("already a member of this channel")]
    AlreadyJoined,

    /// The channel has reached its listener cap, counting every node's listeners.
    #[error("channel has as many listeners as it holds")]
    Full,

    /// Redis didn't say how many listeners the channel has, so the cap can't be checked.
    #[error("reading the channel's listeners from Redis")]
    Uncounted(#[source] anyhow::Error),

    /// NATS didn't subscribe the node to the channel, so the connection would get none of its updates.
    #[error("subscribing to the channel over NATS")]
    Unsubscribed(#[source] anyhow::Error),

    /// Redis didn't return the channel's presences, so the connection can't get its snapshot.
    #[error("reading the channel's presences from Redis")]
    Unread(#[source] anyhow::Error),
}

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

/// What a connection leaving a channel leaves behind.
#[derive(Debug)]
struct Left {
    /// Whether it had a presence there: one to delete, and to announce as departed.
    had_presence: bool,

    /// This node's connections still in the channel: its listeners to store.
    listeners_count: usize,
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
    /// Returns what the connection left behind, or `None` if the node doesn't follow the channel.
    async fn leave(&mut self, app_id: &str, channel_id: &str, conn_id: &ConnId) -> Option<Left> {
        self.unlist(channel_id, conn_id);

        let subject = ChannelAddress::new(app_id, channel_id);
        let channel = self.by_subject.get(&subject)?;
        let mut subscribers = channel.subscribers.lock().await;

        let had_presence = subscribers
            .remove(conn_id)
            .is_some_and(|subscriber| subscriber.presence.value.is_some());

        let left = Left {
            had_presence,
            listeners_count: subscribers.len(),
        };

        drop(subscribers);

        if left.listeners_count == 0
            && let Some(channel) = self.by_subject.remove(&subject)
        {
            channel.stop_token.cancel();
        }

        Some(left)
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

    /// Adds the connection to the channel, holding its updates until [`Self::start_receiving`],
    /// and returns the channel's snapshot: every presence stored for it, except the connection's own.
    /// Cancelling `drop_connection_token` drops the connection.
    /// A connection already in the channel keeps its entry.
    ///
    /// # Errors
    ///
    /// Returns an error if:
    /// - the connection is in the channel already;
    /// - the channel has reached its listener cap;
    /// - Redis doesn't say how many listeners the channel has;
    /// - the node isn't connected to NATS;
    /// - NATS refuses the subscription;
    /// - the subscription can't be sent to NATS;
    /// - NATS doesn't answer within the subscribe timeout;
    /// - Redis doesn't return the channel's presences;
    pub(in crate::server) async fn join(
        &self,
        app_id: &str,
        user_id: &str,
        channel_id: &str,
        conn_id: ConnId,
        outbox: Outbox,
        drop_connection_token: CancellationToken,
    ) -> Result<Vec<storage::Presence>, JoinError> {
        let already_joined = self
            .channels
            .lock()
            .await
            .by_conn
            .get(&conn_id)
            .is_some_and(|channel_ids| channel_ids.contains(channel_id));

        if already_joined {
            return Err(JoinError::AlreadyJoined);
        }

        let subject = ChannelAddress::new(app_id, channel_id);

        let listeners_count = self
            .storage
            .get_listeners_count(&subject)
            .await
            .map_err(JoinError::Uncounted)?;

        let max = self.config.channel.max_listeners();

        if listeners_count >= max {
            debug!(%subject, listeners_count, max, "join refused: channel at its listener cap");

            return Err(JoinError::Full);
        }

        let subscriber = Subscriber {
            outbox,
            user_id: user_id.to_owned(),
            drop_connection_token,
            presence: Presence::default(),
            delivery: Delivery::Holding(Vec::new()),
        };

        let mut channels = self.channels.lock().await;

        let listeners_count = if let Some(channel) = channels.by_subject.get(&subject) {
            let mut subscribers = channel.subscribers.lock().await;
            subscribers.entry(conn_id).or_insert(subscriber);

            subscribers.len()
        } else {
            // bounded by the subscribe timeout: `channels` stays locked until NATS answers
            let subscription = self
                .bus
                .subscribe(&subject)
                .await
                .map_err(JoinError::Unsubscribed)?;

            let stop_token = self.shutdown_token.child_token();
            let subscribers = Arc::new(Subscribers::with(conn_id, subscriber));

            channels.by_subject.insert(
                subject.clone(),
                Channel {
                    stop_token: stop_token.clone(),
                    subscribers: Arc::clone(&subscribers),
                },
            );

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

            1
        };

        channels
            .by_conn
            .entry(conn_id)
            .or_default()
            .insert(channel_id.to_owned());

        drop(channels);

        // scan for presences once subscribed, therefore no change is missed between the snapshot and the updates after it;
        // sent together with the count write: one round trip for both
        let (set_listeners_count_outcome, get_all_presences_outcome) = tokio::join!(
            self.storage.set_listeners_count(&subject, listeners_count),
            self.storage.get_all(&subject),
        );

        // the next heartbeat writes the count again: the join goes on without it
        if let Err(e) = set_listeners_count_outcome {
            warn!(%subject, "listeners count not stored: {e:#}");
        }

        let mut presences = get_all_presences_outcome.map_err(JoinError::Unread)?;
        presences.retain(|presence| presence.conn_id != conn_id);

        Ok(presences)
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

    /// Removes the connection from the channel, deletes its presence, and updates node's listeners count.
    pub(in crate::server) async fn leave(
        &self,
        app_id: &str,
        user_id: &str,
        channel_id: &str,
        conn_id: &ConnId,
    ) {
        let Some(left) = self
            .channels
            .lock()
            .await
            .leave(app_id, channel_id, conn_id)
            .await
        else {
            return;
        };

        let channel_ids = [channel_id.to_owned()];
        let with_presence: &[String] = if left.had_presence { &channel_ids } else { &[] };

        let listeners_counts = [(
            ChannelAddress::new(app_id, channel_id),
            left.listeners_count,
        )];

        tokio::join!(
            self.store_listeners_counts(&listeners_counts),
            self.depart(app_id, user_id, with_presence, conn_id),
        );
    }

    /// Removes the connection from every channel it's in, deletes its presences,
    /// and stores the node's listeners in each.
    pub(in crate::server) async fn leave_all(&self, app_id: &str, user_id: &str, conn_id: &ConnId) {
        let mut channels = self.channels.lock().await;

        let Some(channel_ids) = channels.by_conn.remove(conn_id) else {
            return;
        };

        let mut listeners_counts = Vec::new();
        let mut with_presence = Vec::new();

        for channel_id in channel_ids {
            let Some(left) = channels.leave(app_id, &channel_id, conn_id).await else {
                continue;
            };

            listeners_counts.push((
                ChannelAddress::new(app_id, &channel_id),
                left.listeners_count,
            ));

            if left.had_presence {
                with_presence.push(channel_id);
            }
        }

        drop(channels);

        tokio::join!(
            self.store_listeners_counts(&listeners_counts),
            self.depart(app_id, user_id, &with_presence, conn_id),
        );
    }

    /// Stores this node's listeners in each channel of `listeners_counts`, all at once.
    /// A failure is logged: the next heartbeat writes the count again.
    async fn store_listeners_counts(&self, listeners_counts: &[(ChannelAddress, usize)]) {
        join_all(
            listeners_counts
                .iter()
                .map(|(address, listeners_count)| async move {
                    if let Err(e) = self
                        .storage
                        .set_listeners_count(address, *listeners_count)
                        .await
                    {
                        warn!(%address, "listeners count not stored: {e:#}");
                    }
                }),
        )
        .await;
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
/// writes back those the storage lost, and stores the node's listeners there with a fresh TTL,
/// until `stop_token` is cancelled.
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
                let (subscribers_with_presence, listeners_count) = {
                    let locked = subscribers.lock().await;

                    let with_presence: Vec<ConnId> = locked
                        .iter()
                        .filter(|(_, subscriber)| subscriber.presence.value.is_some())
                        .map(|(conn_id, _)| *conn_id)
                        .collect();

                    (with_presence, locked.len())
                };

                // sent together: renewing the presences and writing the count take one round trip
                let (refreshed, stored) = tokio::join!(
                    storage.refresh(&subject, &subscribers_with_presence),
                    storage.set_listeners_count(&subject, listeners_count),
                );

                if let Err(e) = stored {
                    warn!(%subject, "listeners count not stored: {e:#}");
                }

                // a failed heartbeat is retried on the next tick: the TTL outlasts several
                // those subscribers presences that weren't found in the storage shall be restored from the node's memory
                let subscribers_with_missing_presences = match refreshed {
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
