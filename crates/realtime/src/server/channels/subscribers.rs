use std::{collections::HashMap, time::Duration};

use anyhow::{Context, anyhow};
use tokio::{
    sync::{Mutex, MutexGuard},
    time::timeout,
};
use tokio_tungstenite::tungstenite::Utf8Bytes;
use tracing::debug;

use super::ChannelAddress;
use crate::server::{
    connection::ConnId,
    outbox::{Outbox, SendError},
};

/// A connection's own state in a channel.
#[derive(Debug)]
pub(super) struct Presence {
    /// Starts at 1.
    pub(super) version: u64,

    /// The JSON object, serialized.
    #[expect(
        dead_code,
        reason = "held for broadcasting and snapshots, which read it"
    )]
    pub(super) payload: String,
}

#[derive(Debug)]
pub(super) struct Subscriber {
    pub(super) outbox: Outbox,
    pub(super) presence: Option<Presence>,
    pub(super) delivery: Delivery,
}

/// How fan-out delivers a channel's updates to a connection.
#[derive(Debug)]
pub(super) enum Delivery {
    /// Collects arrived updates until `Live`.
    Holding(Vec<Utf8Bytes>),

    /// Holding has more arrived messages than the outbox can hold.
    Overflowed,

    /// Updates go straight to its outbox.
    Live,
}

/// The connections in one channel on this node,
/// shared by the registry and the channel's fan-out task.
#[derive(Debug)]
pub(super) struct Subscribers(Mutex<HashMap<ConnId, Subscriber>>);

impl Subscribers {
    pub(super) fn with(conn_id: ConnId, subscriber: Subscriber) -> Self {
        Self(Mutex::new(HashMap::from([(conn_id, subscriber)])))
    }

    pub(super) async fn lock(&self) -> MutexGuard<'_, HashMap<ConnId, Subscriber>> {
        self.0.lock().await
    }

    /// Delivers one of the channel's messages to every subscriber but its `sender`.
    pub(super) async fn deliver(
        &self,
        text: &Utf8Bytes,
        sender: Option<&ConnId>,
        subject: &ChannelAddress,
    ) {
        for (conn_id, subscriber) in self.lock().await.iter_mut() {
            if sender == Some(conn_id) {
                continue;
            }

            match &mut subscriber.delivery {
                Delivery::Holding(held) if held.len() < subscriber.outbox.max_capacity() => {
                    held.push(text.clone());
                }
                Delivery::Holding(_) => {
                    debug!(%subject, "too many updates arrived behind a snapshot: dropping the connection");
                    subscriber.delivery = Delivery::Overflowed;
                }
                Delivery::Overflowed => {}
                Delivery::Live => {
                    // a skipped update would leave the client out of sync:
                    // try to resubscribe the connection to the channel with a fresh snapshot
                    if matches!(
                        subscriber.outbox.try_send_serialized(text.clone()),
                        Err(SendError::Full)
                    ) {
                        debug!(%subject, "outbox full: resubscribing to the channel a connection that fell behind");
                        // TODO: resubscribe here
                    }
                }
            }
        }
    }

    /// Queues the updates held for `conn_id`, FIFO, until none are left,
    /// then lets fan-out deliver straight to its outbox.
    /// Updates keep arriving while held ones are queued:
    /// the connection goes live only once nothing is held, under the same lock fan-out takes.
    ///
    /// # Errors
    ///
    /// Returns an error if:
    /// - more updates arrived while holding than the connection's outbox holds;
    /// - the held updates aren't all queued within `deadline`,
    ///   which a client that reads only as fast as updates arrive never manages;
    /// - the connection has ended;
    pub(super) async fn catch_up(
        &self,
        conn_id: &ConnId,
        deadline: Duration,
    ) -> anyhow::Result<()> {
        timeout(deadline, async {
            loop {
                let mut members = self.lock().await;

                let next =
                    members
                        .get_mut(conn_id)
                        .map(|subscriber| match &mut subscriber.delivery {
                            Delivery::Holding(held) if held.is_empty() => {
                                subscriber.delivery = Delivery::Live;
                                Ok(None)
                            }
                            Delivery::Holding(held) => {
                                Ok(Some((subscriber.outbox.clone(), std::mem::take(held))))
                            }
                            Delivery::Overflowed => Err(anyhow!(
                                "more updates arrived behind the snapshot than the outbox holds"
                            )),
                            Delivery::Live => Ok(None),
                        });

                drop(members);

                // gone, live, or nothing held
                let Some((outbox, held)) = next.transpose()?.flatten() else {
                    return Ok(());
                };

                // outside the lock: waiting for room here would hold up fan-out to the channel's other members
                for text in held {
                    outbox
                        .send_serialized(text)
                        .await
                        .context("queueing updates held behind the snapshot")?;
                }
            }
        })
        .await
        .context("catching up with the updates held behind the snapshot: no room in time")?
    }
}

#[cfg(test)]
mod tests {
    use std::{sync::Arc, time::Duration};

    use tokio::time::error::Elapsed;

    use super::{Delivery, Subscriber, Subscribers};
    use crate::server::{
        channels::ChannelAddress,
        connection::ConnId,
        outbox::{self, Outbox},
    };

    /// Long enough that no single send times out: the tests' own deadlines are shorter.
    const WAIT: Duration = Duration::from_mins(1);

    const MAX_MESSAGE_BYTES: usize = 64 * 1024;

    fn holding(outbox: Outbox, held: &[&str]) -> (ConnId, Subscribers) {
        let conn_id = ConnId::new();
        let subscriber = Subscriber {
            outbox,
            presence: None,
            delivery: Delivery::Holding(held.iter().map(|&text| text.into()).collect()),
        };

        (conn_id, Subscribers::with(conn_id, subscriber))
    }

    fn canvas() -> ChannelAddress {
        ChannelAddress::new("app", "T0nMGF0mGukMGIjoa3GBYQ")
    }

    #[tokio::test]
    async fn updates_are_held_up_to_outbox_capacity_then_overflow() {
        let (outbox, _inbox) = outbox::channel(2, MAX_MESSAGE_BYTES, WAIT);
        let (conn_id, subscribers) = holding(outbox, &[]);

        for text in ["1", "2"] {
            subscribers.deliver(&text.into(), None, &canvas()).await;
        }
        assert!(matches!(
            &subscribers.lock().await[&conn_id].delivery,
            Delivery::Holding(held) if held.len() == 2
        ));

        subscribers.deliver(&"3".into(), None, &canvas()).await;
        assert!(matches!(
            subscribers.lock().await[&conn_id].delivery,
            Delivery::Overflowed
        ));
    }

    #[tokio::test]
    async fn live_connection_gets_updates_in_outbox_and_misses_them_when_full() {
        let (outbox, mut inbox) = outbox::channel(1, MAX_MESSAGE_BYTES, WAIT);
        let (conn_id, subscribers) = holding(outbox, &[]);
        subscribers.lock().await.get_mut(&conn_id).unwrap().delivery = Delivery::Live;

        subscribers.deliver(&"1".into(), None, &canvas()).await;
        subscribers.deliver(&"2".into(), None, &canvas()).await;

        assert_eq!(inbox.recv().await.unwrap().as_str(), "1");
        assert!(inbox.try_recv().is_err());
    }

    #[tokio::test]
    async fn sender_never_receives_its_own_message() {
        let (sender_outbox, mut sender_inbox) = outbox::channel(1, MAX_MESSAGE_BYTES, WAIT);
        let (other_outbox, mut other_inbox) = outbox::channel(1, MAX_MESSAGE_BYTES, WAIT);
        let (sender, subscribers) = holding(sender_outbox, &[]);
        let other = ConnId::new();

        {
            let mut members = subscribers.lock().await;
            members.get_mut(&sender).unwrap().delivery = Delivery::Live;
            members.insert(
                other,
                Subscriber {
                    outbox: other_outbox,
                    presence: None,
                    delivery: Delivery::Live,
                },
            );
        }

        subscribers
            .deliver(&"1".into(), Some(&sender), &canvas())
            .await;

        assert_eq!(other_inbox.recv().await.unwrap().as_str(), "1");
        assert!(sender_inbox.try_recv().is_err());
    }

    #[tokio::test]
    async fn held_updates_are_queued_in_order_then_connection_goes_live() {
        let (outbox, mut inbox) = outbox::channel(4, MAX_MESSAGE_BYTES, WAIT);
        let (conn_id, subscribers) = holding(outbox, &["1", "2", "3"]);

        subscribers
            .catch_up(&conn_id, Duration::from_secs(1))
            .await
            .unwrap();

        for expected in ["1", "2", "3"] {
            assert_eq!(inbox.recv().await.unwrap().as_str(), expected);
        }
        assert!(matches!(
            subscribers.lock().await[&conn_id].delivery,
            Delivery::Live
        ));
    }

    #[tokio::test]
    async fn overflowed_connection_fails_to_catch_up() {
        let (outbox, _inbox) = outbox::channel(4, MAX_MESSAGE_BYTES, WAIT);
        let (conn_id, subscribers) = holding(outbox, &[]);
        subscribers.lock().await.get_mut(&conn_id).unwrap().delivery = Delivery::Overflowed;

        assert!(
            subscribers
                .catch_up(&conn_id, Duration::from_secs(1))
                .await
                .is_err()
        );
    }

    #[tokio::test(start_paused = true)]
    async fn connection_that_never_runs_out_of_held_updates_fails_at_deadline() {
        let (outbox, mut inbox) = outbox::channel(1, MAX_MESSAGE_BYTES, WAIT);
        outbox.try_send_serialized("0".into()).unwrap();
        let (conn_id, subscribers) = holding(outbox, &["1"]);
        let subscribers = Arc::new(subscribers);

        // the client frees a slot every 10ms
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_millis(10)).await;

                if inbox.recv().await.is_none() {
                    break;
                }
            }
        });

        // while an update is held every 5ms, past the outbox's capacity: the held ones never run out
        tokio::spawn({
            let subscribers = Arc::clone(&subscribers);

            async move {
                loop {
                    tokio::time::sleep(Duration::from_millis(5)).await;

                    if let Some(Subscriber {
                        delivery: Delivery::Holding(held),
                        ..
                    }) = subscribers.lock().await.get_mut(&conn_id)
                    {
                        held.push("n".into());
                    }
                }
            }
        });

        let err = tokio::time::timeout(
            Duration::from_secs(10),
            subscribers.catch_up(&conn_id, Duration::from_millis(500)),
        )
        .await
        .expect("catching up outlived its deadline")
        .unwrap_err();

        assert!(err.downcast_ref::<Elapsed>().is_some(), "{err:#}");
    }
}
