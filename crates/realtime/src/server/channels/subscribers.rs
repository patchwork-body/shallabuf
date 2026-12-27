use std::{cmp::Ordering, collections::HashMap, time::Duration};

use anyhow::{Context, anyhow};
use serde_json::{Map, Value, value::RawValue};
use tokio::{
    sync::{Mutex, MutexGuard},
    time::timeout,
};
use tokio_tungstenite::tungstenite::Utf8Bytes;
use tokio_util::sync::CancellationToken;
use tracing::debug;

use super::{ChannelAddress, registry::WritePresenceError};
use crate::server::{
    ConnId,
    outbox::{Outbox, PushError},
};

/// A connection's own state in a channel, from its `join` until it leaves.
#[derive(Clone, Debug, Default)]
pub(super) struct Presence {
    /// Refused writes so far.
    pub(super) epoch: u32,

    /// Applied writes so far.
    pub(super) revision: u64,

    /// A JSON object, serialized; `None` until the first applied write.
    pub(super) value: Option<Box<RawValue>>,
}

impl Presence {
    /// Replaces the value with `value`, a JSON object, and increments the revision.
    pub(super) fn set(&mut self, value: Box<RawValue>) {
        self.revision += 1;
        self.value = Some(value);
    }

    /// The value with `patch` merged into it ([RFC 7396](https://www.rfc-editor.org/info/rfc7396/)),
    /// serialized, leaving the presence as it is.
    /// As in the RFC, a missing value, or one other than an object,
    /// takes the patch as an empty object would.
    ///
    /// # Errors
    ///
    /// Returns an error if:
    /// - the value doesn't parse, or the merged value doesn't serialize.
    pub(super) fn merged(&self, patch: &Map<String, Value>) -> anyhow::Result<Box<RawValue>> {
        let mut value = match &self.value {
            Some(value) => {
                match serde_json::from_str(value.get()).context("parsing the presence")? {
                    Value::Object(value) => value,
                    _ => Map::new(),
                }
            }
            None => Map::new(),
        };

        Self::merge(&mut value, patch);

        serde_json::value::to_raw_value(&value).context("serializing the presence")
    }

    /// Whether a write from `epoch` is stale: from an epoch before the presence's.
    ///
    /// # Errors
    ///
    /// Returns an error if `epoch` is ahead of the presence's.
    pub(super) fn is_stale(&self, epoch: u32) -> Result<bool, WritePresenceError> {
        match epoch.cmp(&self.epoch) {
            Ordering::Less => Ok(true),
            Ordering::Equal => Ok(false),
            Ordering::Greater => Err(WritePresenceError::FutureEpoch {
                epoch,
                current: self.epoch,
            }),
        }
    }

    /// Moves the epoch on for a refused write, and returns the new one:
    /// writes the client sent before hearing of the refusal become stale.
    /// `None` once the epoch can't count any further.
    pub(super) fn next_epoch(&mut self) -> Option<u32> {
        self.epoch = self.epoch.checked_add(1)?;

        Some(self.epoch)
    }

    fn merge(target: &mut Map<String, Value>, patch: &Map<String, Value>) {
        for (key, value) in patch {
            match value {
                Value::Null => {
                    target.remove(key);
                }
                Value::Object(patch) => {
                    let entry = target
                        .entry(key.clone())
                        .or_insert_with(|| Value::Object(Map::new()));

                    if !entry.is_object() {
                        *entry = Value::Object(Map::new());
                    }

                    if let Value::Object(target) = entry {
                        Self::merge(target, patch);
                    }
                }
                value => {
                    target.insert(key.clone(), value.clone());
                }
            }
        }
    }
}

#[derive(Debug)]
pub(super) struct Subscriber {
    pub(super) outbox: Outbox,

    /// The connection's user, subscriber has to know about it bc we write it to the storage.
    pub(super) user_id: String,

    /// The connection's own: cancelling it drops the connection, in every channel it's in.
    pub(super) drop_connection_token: CancellationToken,

    pub(super) presence: Presence,
    pub(super) delivery: Delivery,
}

/// How fan-out delivers a channel's updates to a connection.
#[derive(Debug)]
pub(super) enum Delivery {
    /// Collects arrived updates until `Live`.
    Holding(Vec<Utf8Bytes>),

    /// More updates arrived than the outbox holds, held or live: the connection is being dropped.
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
                Delivery::Holding(_) => subscriber.delivery = Delivery::Overflowed,
                Delivery::Overflowed => {}
                Delivery::Live => {
                    // fan-out never waits for one connection: an update that finds its outbox full drops the connection,
                    // since skipping it would leave the client out of sync without knowing it
                    if matches!(
                        subscriber.outbox.try_send_serialized(text.clone()),
                        Err(PushError::Full)
                    ) {
                        debug!(%subject, "outbox full: dropping the connection");
                        subscriber.delivery = Delivery::Overflowed;
                        subscriber.drop_connection_token.cancel();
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

                // left the channel
                let Some(subscriber) = members.get_mut(conn_id) else {
                    return Ok(());
                };

                let held = match &mut subscriber.delivery {
                    Delivery::Holding(held) if held.is_empty() => {
                        subscriber.delivery = Delivery::Live;
                        return Ok(());
                    }
                    Delivery::Holding(held) => std::mem::take(held),
                    Delivery::Overflowed => {
                        return Err(anyhow!(
                            "more updates arrived behind the snapshot than the outbox holds"
                        ));
                    }
                    Delivery::Live => return Ok(()),
                };

                let outbox = subscriber.outbox.clone();
                drop(members);

                // outside the lock: waiting for room here would hold up fan-out to the channel's other members
                outbox
                    .send_all_serialized(held)
                    .await
                    .context("queueing updates held behind the snapshot")?;
            }
        })
        .await
        .context("catching up with the updates held behind the snapshot: no room in time")?
    }
}

#[cfg(test)]
mod tests {
    use std::{sync::Arc, time::Duration};

    use serde_json::{Value, json, value::RawValue};
    use tokio::time::error::Elapsed;
    use tokio_util::sync::CancellationToken;

    use super::{Delivery, Presence, Subscriber, Subscribers, WritePresenceError};
    use crate::server::{
        ConnId,
        channels::ChannelAddress,
        outbox::{self, Outbox},
    };

    /// Long enough that no single send times out: the tests' own deadlines are shorter.
    const WAIT: Duration = Duration::from_mins(1);

    const MAX_MESSAGE_BYTES: usize = 64 * 1024;

    fn holding(outbox: Outbox, held: &[&str]) -> (ConnId, Subscribers) {
        let conn_id = ConnId::new();
        let subscriber = Subscriber {
            outbox,
            user_id: "user".to_owned(),
            drop_connection_token: CancellationToken::new(),
            presence: Presence::default(),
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
    async fn live_update_finding_outbox_full_drops_connection() {
        let (outbox, mut inbox) = outbox::channel(1, MAX_MESSAGE_BYTES, WAIT);
        let (conn_id, subscribers) = holding(outbox, &[]);
        subscribers.lock().await.get_mut(&conn_id).unwrap().delivery = Delivery::Live;

        subscribers.deliver(&"1".into(), None, &canvas()).await;
        assert!(
            !subscribers.lock().await[&conn_id]
                .drop_connection_token
                .is_cancelled()
        );

        subscribers.deliver(&"2".into(), None, &canvas()).await;
        let members = subscribers.lock().await;
        assert!(members[&conn_id].drop_connection_token.is_cancelled());
        assert!(matches!(members[&conn_id].delivery, Delivery::Overflowed));
        drop(members);

        // nothing more goes to a connection being dropped, even once its outbox has room
        assert_eq!(inbox.recv().await.unwrap().as_str(), "1");
        subscribers.deliver(&"3".into(), None, &canvas()).await;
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
                    user_id: "user".to_owned(),
                    drop_connection_token: CancellationToken::new(),
                    presence: Presence::default(),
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

    /// The examples of RFC 7396, Appendix A, whose target and patch are both objects.
    #[test]
    fn patch_merges_as_in_rfc_examples() {
        let examples = [
            (json!({"a": "b"}), json!({"a": "c"}), json!({"a": "c"})),
            (
                json!({"a": "b"}),
                json!({"b": "c"}),
                json!({"a": "b", "b": "c"}),
            ),
            (json!({"a": "b"}), json!({"a": null}), json!({})),
            (
                json!({"a": "b", "b": "c"}),
                json!({"a": null}),
                json!({"b": "c"}),
            ),
            (json!({"a": ["b"]}), json!({"a": "c"}), json!({"a": "c"})),
            (json!({"a": "c"}), json!({"a": ["b"]}), json!({"a": ["b"]})),
            (
                json!({"a": {"b": "c"}}),
                json!({"a": {"b": "d", "c": null}}),
                json!({"a": {"b": "d"}}),
            ),
            (
                json!({"a": [{"b": "c"}]}),
                json!({"a": [1]}),
                json!({"a": [1]}),
            ),
            (
                json!({"e": null}),
                json!({"a": 1}),
                json!({"e": null, "a": 1}),
            ),
            (
                json!({}),
                json!({"a": {"bb": {"ccc": null}}}),
                json!({"a": {"bb": {}}}),
            ),
            // an object replaces a value that isn't one, without its own nulls
            (
                json!({"a": 1}),
                json!({"a": {"b": 2, "c": null}}),
                json!({"a": {"b": 2}}),
            ),
        ];

        for (target, patch, expected) in examples {
            let Value::Object(patch) = patch else {
                unreachable!("every patch is an object");
            };

            let presence = Presence {
                revision: 1,
                value: Some(serde_json::value::to_raw_value(&target).unwrap()),
                ..Presence::default()
            };

            assert_eq!(
                value_of(&presence.merged(&patch).unwrap()),
                expected,
                "patch {patch:?}"
            );
        }
    }

    #[test]
    fn patch_merges_into_value_set_by_client() {
        let Value::Object(patch) = json!({"a": null, "c": 3}) else {
            unreachable!("the patch is an object");
        };

        let mut set = Presence::default();
        set.set(raw(r#"{"a":1,"b":2}"#));

        assert_eq!(
            value_of(&set.merged(&patch).unwrap()),
            json!({"b": 2, "c": 3})
        );
    }

    #[test]
    fn set_value_is_stored_as_client_sent_it() {
        let mut set = Presence::default();
        set.set(raw(r#"{"b": 2, "a": 1}"#));

        assert_eq!(
            set.value.as_deref().map(RawValue::get),
            Some(r#"{"b": 2, "a": 1}"#)
        );
    }

    #[test]
    fn refusal_moves_epoch_on_and_keeps_value() {
        let mut presence = Presence::default();
        presence.set(raw(r#"{"a":1}"#));

        assert_eq!(presence.next_epoch(), Some(1));
        assert_eq!(presence.next_epoch(), Some(2));
        assert_eq!(
            presence.value.as_deref().map(RawValue::get),
            Some(r#"{"a":1}"#)
        );
        assert_eq!(presence.revision, 1);
    }

    #[test]
    fn refusal_before_first_write_leaves_no_value() {
        let mut presence = Presence::default();

        assert_eq!(presence.next_epoch(), Some(1));
        assert!(presence.value.is_none());
    }

    #[test]
    fn write_is_stale_before_presence_epoch_and_refused_after_it() {
        let mut presence = Presence::default();
        presence.next_epoch();

        assert!(presence.is_stale(0).unwrap());
        assert!(!presence.is_stale(1).unwrap());
        assert!(matches!(
            presence.is_stale(2),
            Err(WritePresenceError::FutureEpoch {
                epoch: 2,
                current: 1
            })
        ));
    }

    #[test]
    fn epoch_stops_at_its_last_value() {
        let mut presence = Presence {
            epoch: u32::MAX,
            ..Presence::default()
        };

        assert_eq!(presence.next_epoch(), None);
        assert_eq!(presence.epoch, u32::MAX);
    }

    #[test]
    fn merging_leaves_presence_as_it_is() {
        let Value::Object(patch) = json!({"b": 2}) else {
            unreachable!("the patch is an object");
        };

        let mut presence = Presence::default();
        presence.set(raw(r#"{"a":1}"#));
        presence.merged(&patch).unwrap();

        assert_eq!(
            presence.value.as_deref().map(RawValue::get),
            Some(r#"{"a":1}"#)
        );
        assert_eq!(presence.revision, 1);
    }

    #[test]
    fn set_increments_revision() {
        let mut presence = Presence::default();
        presence.set(raw(r#"{"a":1}"#));
        let first = presence.revision;
        presence.set(raw(r#"{"a":2}"#));

        assert_eq!((first, presence.revision), (1, 2));
    }

    #[test]
    fn first_patch_merges_into_empty_object() {
        let Value::Object(patch) = json!({"a": {"b": null, "c": 1}, "d": null}) else {
            unreachable!("the patch is an object");
        };

        assert_eq!(
            value_of(&Presence::default().merged(&patch).unwrap()),
            json!({"a": {"c": 1}})
        );
    }

    fn raw(text: &str) -> Box<RawValue> {
        RawValue::from_string(text.to_owned()).unwrap()
    }

    /// A serialized value, parsed.
    fn value_of(value: &RawValue) -> Value {
        serde_json::from_str(value.get()).unwrap()
    }
}
