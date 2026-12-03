use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
    time::Duration,
};

use anyhow::{Context, bail};
use async_nats::connection::State;
use futures_util::StreamExt;
use serde_json::{Map, Value};
use thiserror::Error;
use tokio::sync::{Mutex, mpsc::error::TrySendError};
use tokio_tungstenite::tungstenite::Utf8Bytes;
use tokio_util::{sync::CancellationToken, task::TaskTracker};
use tracing::{debug, warn};

use crate::{
    config::ChannelConfig,
    server::{conn_id::ConnId, connection::Outbox},
};

/// Why a presence write was refused.
#[derive(Debug, Error)]
pub(in crate::server) enum SetPresenceError {
    #[error("not a member of this channel")]
    NotAMember,

    #[error("presence is {size} bytes, over the limit of {max}")]
    TooLarge { size: usize, max: usize },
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

    /// The subjects each connection has joined.
    by_conn: HashMap<ConnId, HashSet<String>>,
}

impl Channels {
    fn new() -> Self {
        Self {
            by_subject: HashMap::new(),
            by_conn: HashMap::new(),
        }
    }

    /// Takes the subject off the connection's list, and drops the list once it's empty.
    fn unlist(&mut self, subject: &str, conn_id: &ConnId) {
        if let Some(subjects) = self.by_conn.get_mut(conn_id) {
            subjects.remove(subject);

            if subjects.is_empty() {
                self.by_conn.remove(conn_id);
            }
        }
    }

    /// Removes the connection from the channel, and stops the channel if it was the last one.
    async fn leave(&mut self, subject: &str, conn_id: &ConnId) {
        self.unlist(subject, conn_id);

        let Some(channel) = self.by_subject.get(subject) else {
            return;
        };

        let mut subscribers = channel.subscribers.lock().await;
        subscribers.remove(conn_id);

        if !subscribers.is_empty() {
            return;
        }

        drop(subscribers);

        if let Some(channel) = self.by_subject.remove(subject) {
            channel.stop_token.cancel();
        }
    }

    /// Removes the channel and takes it off every subscriber's list,
    /// unless the subject already belongs to a newer channel.
    async fn forget(
        &mut self,
        subject: &str,
        subscribers: &Arc<Mutex<HashMap<ConnId, Subscriber>>>,
    ) {
        let is_same_channel = self
            .by_subject
            .get(subject)
            .is_some_and(|channel| Arc::ptr_eq(&channel.subscribers, subscribers));

        if !is_same_channel {
            return;
        }

        self.by_subject.remove(subject);

        for conn_id in subscribers.lock().await.keys() {
            self.unlist(subject, conn_id);
        }
    }
}

/// The channels this node follows, shared by all its connections.
#[derive(Clone, Debug)]
pub struct Registry {
    nats_client: async_nats::Client,
    subscribe_timeout: Duration,
    config: &'static ChannelConfig,
    shutdown_token: CancellationToken,
    channels: Arc<Mutex<Channels>>,
    task_tracker: TaskTracker,
}

impl Registry {
    pub fn new(
        nats_client: async_nats::Client,
        subscribe_timeout: Duration, // nats subject subscribe and flush timeout
        config: &'static ChannelConfig,
        shutdown_token: CancellationToken,
    ) -> Self {
        Self {
            nats_client,
            subscribe_timeout,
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

            channels.by_conn.entry(conn_id).or_default().insert(subject);
            return Ok(());
        }

        if self.nats_client.connection_state() != State::Connected {
            bail!("subscribing to {subject}: not connected to NATS");
        }

        // bounded: `channels` stays locked until NATS answers
        let mut subscription = tokio::time::timeout(self.subscribe_timeout, async {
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
            .insert(subject.clone());

        drop(channels);

        self.task_tracker.spawn({
            let channels = Arc::clone(&self.channels);

            async move {
                loop {
                    tokio::select! {
                        () = stop_token.cancelled() => break,
                        msg = subscription.next() => {
                            let Some(msg) = msg else {
                                warn!(%subject, "NATS ended the subscription");

                                channels.lock().await.forget(&subject, &subscribers).await;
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
    pub(in crate::server) async fn set_presence(
        &self,
        app_id: &str,
        channel_id: &str,
        conn_id: &ConnId,
        payload: Map<String, Value>,
    ) -> Result<(), SetPresenceError> {
        // serializing a JSON object can't fail; the limit applies to what's stored and sent
        let payload = Value::Object(payload).to_string();
        let size = payload.len();
        let max = self.config.max_state_bytes();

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

        let mut subscribers = subscribers.lock().await;
        let subscriber = subscribers
            .get_mut(conn_id)
            .ok_or(SetPresenceError::NotAMember)?;

        let version = subscriber
            .presence
            .as_ref()
            .map_or(1, |presence| presence.version + 1);

        subscriber.presence = Some(Presence { version, payload });
        drop(subscribers);

        Ok(())
    }

    pub(in crate::server) async fn leave(&self, app_id: &str, channel_id: &str, conn_id: &ConnId) {
        let subject = channel_subject(app_id, channel_id);

        self.channels.lock().await.leave(&subject, conn_id).await;
    }

    pub(in crate::server) async fn leave_all(&self, conn_id: &ConnId) {
        let mut channels = self.channels.lock().await;

        let Some(subjects) = channels.by_conn.remove(conn_id) else {
            return;
        };

        for subject in subjects {
            channels.leave(&subject, conn_id).await;
        }

        drop(channels);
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
