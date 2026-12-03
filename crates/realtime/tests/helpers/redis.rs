use std::fmt;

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

impl fmt::Debug for TestRedis {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TestRedis")
            .field("url", &self.url)
            .finish_non_exhaustive()
    }
}
