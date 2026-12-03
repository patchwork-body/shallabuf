use std::{
    collections::{HashMap, HashSet},
    fmt,
    sync::Arc,
};

use anyhow::{Context, bail};
use async_nats::connection::State;
use futures_util::StreamExt;
use redis::{AsyncCommands, aio::ConnectionManager};
use serde::Serialize;
use serde_json::{Map, Value};
use thiserror::Error;
use tokio::{
    sync::{Mutex, mpsc::error::TrySendError},
    time::timeout,
};
use tokio_tungstenite::tungstenite::Utf8Bytes;
use tokio_util::{sync::CancellationToken, task::TaskTracker};
use tracing::{debug, warn};

use crate::{
    config::Config,
    server::{conn_id::ConnId, connection::Outbox},
};

/// Why a presence write failed.
#[derive(Debug, Error)]
pub(in crate::server) enum SetPresenceError {
    #[error("not a member of this channel")]
    NotAMember,

    #[error("presence is {size} bytes, over the limit of {max}")]
    TooLarge { size: usize, max: usize },

    /// Redis didn't store the presence, so it can't be broadcast.
    #[error("storing the presence in Redis")]
    Unstored(#[source] anyhow::Error),
}

/// A connection's own state in a channel.
#[derive(Debug)]
struct Presence {
    /// Starts at 1.
    version: u64,

    /// The JSON object, serialized.
    #[expect(
        dead_code,
        reason = "held for broadcasting and snapshots, which read it"
    )]
    payload: String,
}

#[derive(Serialize)]
struct PresenceRecord<'a> {
    version: u64,
    user_id: &'a str,
    payload: &'a Value,
}

#[derive(Debug)]
struct Subscriber {
    outbox: Outbox,
    disconnect_token: CancellationToken,
    presence: Option<Presence>,
}

#[derive(Debug)]
struct Channel {
    /// Stops the channel's task: on its last local leave, or on node shutdown.
    stop_token: CancellationToken,
    subscribers: Arc<Mutex<HashMap<ConnId, Subscriber>>>,
}

#[derive(Debug)]
struct Channels {
    /// The channels this node follows, by NATS subject.
    by_subject: HashMap<String, Channel>,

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

        let subject = channel_subject(app_id, channel_id);

        let Some(channel) = self.by_subject.get(&subject) else {
            return false;
        };

        let mut subscribers = channel.subscribers.lock().await;

        let had_presence = subscribers
            .remove(conn_id)
            .is_some_and(|subscriber| subscriber.presence.is_some());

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
    async fn forget(
        &mut self,
        app_id: &str,
        channel_id: &str,
        subscribers: &Arc<Mutex<HashMap<ConnId, Subscriber>>>,
    ) {
        let subject = channel_subject(app_id, channel_id);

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
#[derive(Clone)]
pub struct Registry {
    nats_client: async_nats::Client,
    redis: ConnectionManager,
    config: &'static Config,
    shutdown_token: CancellationToken,
    channels: Arc<Mutex<Channels>>,
    task_tracker: TaskTracker,
}

impl fmt::Debug for Registry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Registry")
            .field("nats_client", &self.nats_client)
            .field("config", &self.config)
            .field("shutdown_token", &self.shutdown_token)
            .field("channels", &self.channels)
            .field("task_tracker", &self.task_tracker)
            .finish_non_exhaustive()
    }
}

impl Registry {
    pub fn new(
        nats_client: async_nats::Client,
        redis: ConnectionManager,
        config: &'static Config,
        shutdown_token: CancellationToken,
    ) -> Self {
        Self {
            nats_client,
            redis,
            config,
            shutdown_token,
            channels: Arc::new(Mutex::new(Channels::new())),
            task_tracker: TaskTracker::new(),
        }
    }

    /// Adds the connection to the channel.
    ///
    /// # Errors
    ///
    /// Returns an error if:
    /// - NATS refuses the subscription;
    /// - the node isn't connected to NATS;
    /// - the subscription can't be sent to NATS;
    /// - NATS doesn't answer within the subscribe timeout;
    pub(in crate::server) async fn join(
        &self,
        app_id: &str,
        channel_id: &str,
        conn_id: ConnId,
        outbox: Outbox,
        disconnect_token: CancellationToken,
        on_subscribed: impl FnOnce(), // called once the subscription has been sent to NATS and before any updates queued
    ) -> anyhow::Result<()> {
        let subject = channel_subject(app_id, channel_id);
        let subscriber = Subscriber {
            outbox,
            disconnect_token,
            presence: None,
        };

        let mut channels = self.channels.lock().await;

        if let Some(channel) = channels.by_subject.get(&subject) {
            // the channel's task needs this lock to fan out,
            // so no update can come between `on_subscribed` and the insert
            let mut subscribers = channel.subscribers.lock().await;
            on_subscribed();
            // a connection already in the channel keeps its entry
            subscribers.entry(conn_id).or_insert(subscriber);
            drop(subscribers);

            channels
                .by_conn
                .entry(conn_id)
                .or_default()
                .insert(channel_id.to_owned());

            return Ok(());
        }

        if self.nats_client.connection_state() != State::Connected {
            bail!("subscribing to {subject}: not connected to NATS");
        }

        // bounded: `channels` stays locked until NATS answers
        let mut subscription = timeout(self.config.nats.subscribe_timeout(), async {
            let subscription = self
                .nats_client
                .subscribe(subject.clone())
                .await
                .with_context(|| format!("subscribing to {subject}"))?;

            // waits until the subscription has been written to the socket,
            // an update published in between, about one round trip, isn't delivered to this node
            self.nats_client
                .flush()
                .await
                .with_context(|| format!("sending the subscription to {subject}"))?;

            anyhow::Ok(subscription)
        })
        .await
        .with_context(|| format!("subscribing to {subject}: no answer from NATS in time"))??;

        on_subscribed();

        let stop_token = self.shutdown_token.child_token();
        let subscribers = Arc::new(Mutex::new(HashMap::from_iter([(conn_id, subscriber)])));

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

        self.task_tracker.spawn({
            let channels = Arc::clone(&self.channels);
            let app_id = app_id.to_owned();
            let channel_id = channel_id.to_owned();

            async move {
                loop {
                    tokio::select! {
                        () = stop_token.cancelled() => break,
                        msg = subscription.next() => {
                            let Some(msg) = msg else {
                                warn!(%subject, "NATS ended the subscription");

                                channels.lock().await.forget(&app_id, &channel_id, &subscribers).await;
                                return;
                            };

                            let text = match Utf8Bytes::try_from(msg.payload) {
                                Ok(text) => text,
                                Err(e) => {
                                    warn!(%subject, error = %e, "NATS update isn't UTF-8");
                                    continue;
                                }
                            };

                            for subscriber in subscribers.lock().await.values() {
                                // already being dropped: it will never read this
                                if subscriber.disconnect_token.is_cancelled() {
                                    continue;
                                }

                                // a skipped update would leave the client out of sync:
                                // drop it, and it rejoins with a fresh snapshot
                                if let Err(TrySendError::Full(_)) = subscriber.outbox.try_send(text.clone()) {
                                    debug!(%subject, "outbox full: dropping a connection that fell behind");
                                    subscriber.disconnect_token.cancel();
                                }
                            }
                        }
                    }
                }

                let _ = subscription.unsubscribe().await;
            }
        });

        Ok(())
    }

    /// Replaces the connection's presence in the channel, and increments its version.
    ///
    /// # Errors
    ///
    /// Returns an error if:
    /// - the connection isn't a member of the channel;
    /// - the presence is over its size limit;
    /// - Redis doesn't store it within the command timeout;
    pub(in crate::server) async fn set_presence(
        &self,
        app_id: &str,
        user_id: &str,
        channel_id: &str,
        conn_id: &ConnId,
        payload: Map<String, Value>,
    ) -> Result<(), SetPresenceError> {
        let payload = Value::Object(payload);
        // the limit applies to what's stored and sent
        let serialized = payload.to_string();
        let size = serialized.len();
        let max = self.config.channel.max_state_bytes();

        if size > max {
            return Err(SetPresenceError::TooLarge { size, max });
        }

        let subject = channel_subject(app_id, channel_id);

        let subscribers = self
            .channels
            .lock()
            .await
            .by_subject
            .get(&subject)
            .map(|channel| Arc::clone(&channel.subscribers))
            .ok_or(SetPresenceError::NotAMember)?;

        // only this connection writes its presence, one message at a time,
        // so the version can't change before the write below commits it
        let version = subscribers
            .lock()
            .await
            .get(conn_id)
            .ok_or(SetPresenceError::NotAMember)?
            .presence
            .as_ref()
            .map_or(1, |presence| presence.version + 1);

        let key = channel_key(app_id, channel_id);

        let record = PresenceRecord {
            version,
            user_id,
            payload: &payload,
        };

        let record = serde_json::to_string(&record)
            .context("serializing the presence")
            .map_err(SetPresenceError::Unstored)?;

        let mut redis = self.redis.clone();

        // without the channel's lock, which its fan-out needs for every message;
        // bounding the whole command also bounds waiting for a reconnect
        timeout(
            self.config.redis.command_timeout(),
            redis.hset::<_, _, _, ()>(&key, conn_id.to_string(), record),
        )
        .await
        .with_context(|| {
            format!("no reply from Redis within the command timeout, writing to {key}")
        })
        .and_then(|reply| reply.with_context(|| format!("writing to {key}")))
        .map_err(SetPresenceError::Unstored)?;

        // the subscriber is removed only by this connection's own `leave` or close,
        // which can't run while this write does
        if let Some(subscriber) = subscribers.lock().await.get_mut(conn_id) {
            subscriber.presence = Some(Presence {
                version,
                payload: serialized,
            });
        }

        Ok(())
    }

    /// Removes the connection from the channel, and deletes its presence.
    pub(in crate::server) async fn leave(&self, app_id: &str, channel_id: &str, conn_id: &ConnId) {
        let had_presence = self
            .channels
            .lock()
            .await
            .leave(app_id, channel_id, conn_id)
            .await;

        if had_presence {
            self.delete_presences(&[channel_key(app_id, channel_id)], conn_id)
                .await;
        }
    }

    /// Removes the connection from every channel it's in, and deletes its presences.
    pub(in crate::server) async fn leave_all(&self, app_id: &str, conn_id: &ConnId) {
        let mut channels = self.channels.lock().await;

        let Some(channel_ids) = channels.by_conn.remove(conn_id) else {
            return;
        };

        let mut keys = Vec::new();

        for channel_id in channel_ids {
            if channels.leave(app_id, &channel_id, conn_id).await {
                keys.push(channel_key(app_id, &channel_id));
            }
        }

        drop(channels);

        self.delete_presences(&keys, conn_id).await;
    }

    /// Deletes the connection's presence from each hash in `keys`, in one round trip.
    async fn delete_presences(&self, keys: &[String], conn_id: &ConnId) {
        if keys.is_empty() {
            return;
        }

        let field = conn_id.to_string();
        let mut pipe = redis::pipe();

        for key in keys {
            pipe.hdel(key, &field).ignore();
        }

        let mut redis = self.redis.clone();

        // bounding the whole command also bounds waiting for a reconnect
        let deleted = timeout(
            self.config.redis.command_timeout(),
            pipe.query_async::<()>(&mut redis),
        )
        .await
        .context("no reply from Redis within the command timeout")
        .and_then(|reply| reply.context("deleting from Redis"));

        if let Err(e) = deleted {
            warn!(%conn_id, ?keys, "presences left in Redis: {e:#}");
        }
    }

    /// Stops every channel's task and waits until they've all unsubscribed and ended.
    pub(in crate::server) async fn close(&self) {
        self.shutdown_token.cancel();
        self.task_tracker.close();
        self.task_tracker.wait().await;
    }
}

fn channel_subject(app_id: &str, channel_id: &str) -> String {
    format!("ch.{app_id}.{channel_id}")
}

/// The hash holding a copy of every presence in the channel.
fn channel_key(app_id: &str, channel_id: &str) -> String {
    format!("ch:{app_id}:{channel_id}")
}
