use std::{collections::HashMap, fmt, time::Duration};

use ::redis::{AsyncCommands, IntegerReplyOrNoOp, aio::MultiplexedConnection};
use testcontainers_modules::{
    redis::{REDIS_PORT, Redis},
    testcontainers::{ContainerAsync, ImageExt, runners::AsyncRunner},
};

const TAG: &str = "8.12.0";

pub(crate) struct TestRedis {
    container: ContainerAsync<Redis>,

    /// `redis://host:port`.
    pub(crate) url: String,
}

impl TestRedis {
    pub(crate) async fn start() -> Self {
        let container = AsyncRunner::start(Redis::default().with_tag(TAG))
            .await
            .unwrap();

        let host = container.get_host().await.unwrap().to_string();
        let port = container.get_host_port_ipv4(REDIS_PORT).await.unwrap();

        Self {
            container,
            url: format!("redis://{host}:{port}"),
        }
    }

    /// Stops Redis and removes its container, returning once it's gone.
    #[allow(dead_code, reason = "only the server tests remove Redis")]
    pub(crate) async fn remove(self) {
        self.container.rm().await.unwrap();
    }
}

#[allow(dead_code, reason = "only the server tests inspect Redis")]
impl TestRedis {
    /// Every field of the hash `key`, by field, as Redis holds it,
    /// e.g. `{"Zk9vbm…": "2"}` for `ch.app.<channel id>:listeners`.
    pub(crate) async fn hash(&self, key: &str) -> HashMap<String, String> {
        self.connection().await.hgetall(key).await.unwrap()
    }

    /// Sets `field` of the hash `key` to `value`
    pub(crate) async fn set_field(&self, key: &str, field: &str, value: &str) {
        self.connection()
            .await
            .hset::<_, _, _, ()>(key, field, value)
            .await
            .unwrap();
    }

    /// How long each field of the hash `key` has left, by field,
    /// e.g. `{"Ab3kQ9…": 29.8s}` for `ch.app.<channel id>`.
    /// A field that expires while it's read is left out, and a field with no TTL fails the test.
    pub(crate) async fn field_ttls(&self, key: &str) -> HashMap<String, Duration> {
        let mut redis = self.connection().await;
        let fields: Vec<String> = redis.hkeys(key).await.unwrap();

        if fields.is_empty() {
            return HashMap::new();
        }

        let ttls: Vec<IntegerReplyOrNoOp> = redis.hpttl(key, &fields).await.unwrap();

        fields
            .into_iter()
            .zip(ttls)
            .filter_map(|(field, ttl)| match ttl {
                IntegerReplyOrNoOp::IntegerReply(ms) => {
                    Some((field, Duration::from_millis(ms as u64)))
                }
                IntegerReplyOrNoOp::NotExists => None,
                IntegerReplyOrNoOp::ExistsButNotRelevant => panic!("{key} {field} has no TTL"),
            })
            .collect()
    }

    pub(crate) async fn flush(&self) {
        ::redis::cmd("FLUSHALL")
            .query_async::<()>(&mut self.connection().await)
            .await
            .unwrap();
    }

    /// Holds every client's commands for `duration`, the node's included:
    /// a heartbeat or a snapshot read waits until it ends.
    pub(crate) async fn pause(&self, duration: Duration) {
        ::redis::cmd("CLIENT")
            .arg("PAUSE")
            .arg(duration.as_millis().to_string())
            .arg("ALL")
            .query_async::<()>(&mut self.connection().await)
            .await
            .unwrap();
    }

    /// Holds every client's writes for `duration`, the node's included, while reads go through.
    pub(crate) async fn pause_writes(&self, duration: Duration) {
        ::redis::cmd("CLIENT")
            .arg("PAUSE")
            .arg(duration.as_millis().to_string())
            .arg("WRITE")
            .query_async::<()>(&mut self.connection().await)
            .await
            .unwrap();
    }

    /// A connection of its own, as any other client of Redis opens.
    async fn connection(&self) -> MultiplexedConnection {
        ::redis::Client::open(self.url.as_str())
            .unwrap()
            .get_multiplexed_async_connection()
            .await
            .unwrap()
    }
}

impl fmt::Debug for TestRedis {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TestRedis")
            .field("url", &self.url)
            .finish_non_exhaustive()
    }
}
