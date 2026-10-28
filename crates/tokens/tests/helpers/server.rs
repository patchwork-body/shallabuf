use std::{net::SocketAddr, sync::Arc};

use cfg::load_config;
use jose::signing::SigningKey;
use secrecy::ExposeSecret;
use sqlx::PgPool;
use testcontainers_modules::{
    postgres::Postgres,
    testcontainers::{ContainerAsync, ImageExt, runners::AsyncRunner},
};
use tokens::{
    config::ServerConfig, domain::keys::signing_key_from_base64_pkcs8, server, state::AppState,
};
use tokio::{net::TcpListener, task::JoinHandle};
use tokio_util::sync::CancellationToken;

const POSTGRES_TAG: &str = "18-alpine";
const POSTGRES_PORT: u16 = 5432;

pub(crate) struct TestServer {
    pub addr: SocketAddr,
    pub config: &'static ServerConfig,
    pub signing_key: Arc<SigningKey>,
    pub db: PgPool,
    pub shutdown: CancellationToken,
    pub handle: JoinHandle<std::io::Result<()>>,

    _db: ContainerAsync<Postgres>,
}

impl TestServer {
    pub(crate) async fn start() -> Self {
        let container = Postgres::default()
            .with_tag(POSTGRES_TAG)
            .start()
            .await
            .unwrap();

        let url = format!(
            "postgres://postgres:postgres@{}:{}/postgres",
            container.get_host().await.unwrap(),
            container.get_host_port_ipv4(POSTGRES_PORT).await.unwrap(),
        );

        let db = db::pool::connect(&url).await.unwrap();
        db::migrate::run(&db).await.unwrap();

        let config: ServerConfig = testkit::with_test_env!(&[], || load_config("SERVER")).unwrap();
        let config: &'static ServerConfig = Box::leak(Box::new(config));
        let signing_key =
            Arc::new(signing_key_from_base64_pkcs8(config.signing_key().expose_secret()).unwrap());

        let listener = TcpListener::bind(config.addr()).await.unwrap();
        let addr = listener.local_addr().unwrap();
        let shutdown = CancellationToken::new();

        let state = AppState {
            db: db.clone(),
            signing_key: Arc::clone(&signing_key),
            server: config,
        };

        let handle = tokio::spawn(server::serve(listener, state, shutdown.clone()));

        Self {
            addr,
            config,
            signing_key,
            db,
            shutdown,
            handle,
            _db: container,
        }
    }

    pub(crate) fn url(&self, path: &str) -> String {
        let host = self.addr;
        format!("http://{host}{path}")
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.shutdown.cancel();
    }
}
