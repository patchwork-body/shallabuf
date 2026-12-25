use std::fmt;

use testcontainers_modules::{
    nats::Nats,
    testcontainers::{ContainerAsync, ImageExt, runners::AsyncRunner},
};

const TAG: &str = "2.15.3";
const PORT: u16 = 4222;
const MONITOR_PORT: u16 = 8222;

pub(crate) struct TestNats {
    pub(crate) container: ContainerAsync<Nats>,

    /// `nats://host:port`. The forwarded port may refuse clients for a moment after it starts.
    pub(crate) url: String,

    /// `http://host:port` of NATS's monitoring endpoints.
    #[allow(dead_code, reason = "only the server tests count subscriptions")]
    monitor_url: String,
}

impl TestNats {
    pub(crate) async fn start() -> Self {
        // monitoring is off unless asked for: it's how tests count subscriptions
        let container = AsyncRunner::start(
            Nats::default()
                .with_tag(TAG)
                .with_cmd(["-m", &MONITOR_PORT.to_string()]),
        )
        .await
        .unwrap();

        let host = container.get_host().await.unwrap().to_string();
        let port = container.get_host_port_ipv4(PORT).await.unwrap();
        let monitor_port = container.get_host_port_ipv4(MONITOR_PORT).await.unwrap();

        Self {
            container,
            url: format!("nats://{host}:{port}"),
            monitor_url: format!("http://{host}:{monitor_port}"),
        }
    }

    /// How many subscriptions NATS holds on exactly `subject`, across all its clients.
    #[allow(dead_code, reason = "only the server tests count subscriptions")]
    pub(crate) async fn subscriptions(&self, subject: &str) -> usize {
        let subsz: serde_json::Value = serde_json::from_str(
            &reqwest::get(format!("{}/subsz?subs=1", self.monitor_url))
                .await
                .unwrap()
                .text()
                .await
                .unwrap(),
        )
        .unwrap();

        subsz["subscriptions_list"].as_array().map_or(0, |subs| {
            subs.iter().filter(|sub| sub["subject"] == subject).count()
        })
    }

    /// Stops NATS and removes its container, returning once it's gone.
    pub(crate) async fn remove(self) {
        self.container.rm().await.unwrap();
    }
}

impl fmt::Debug for TestNats {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TestNats")
            .field("url", &self.url)
            .finish_non_exhaustive()
    }
}
