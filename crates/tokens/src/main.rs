use anyhow::Context;
use bootstrap::shutdown_listener;
use dotenvy::dotenv;
use secrecy::ExposeSecret;
use std::sync::Arc;
use tokens::{
    config::Config, domain::keys::signing_key_from_base64_pkcs8, server, state::AppState,
};
use tokio::net::TcpListener;
use tracing::{error, info};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    if let Err(e) = dotenv()
        && !e.not_found()
    {
        return Err(e).context("loading .env");
    }

    let _log_guard = bootstrap::init()?;
    info!(version = env!("CARGO_PKG_VERSION"), "starting");

    run().await.inspect_err(|e| error!("exiting: {e:#}"))
}

/// # Errors
///
/// Returns an error if:
/// - the config can't be loaded;
/// - the database is unreachable;
/// - the server encounters a fatal error while running;
async fn run() -> anyhow::Result<()> {
    let config: &'static Config = Box::leak(Box::new(Config::from_env()?));
    let shutdown_token = tokio_util::sync::CancellationToken::new();
    let shutdown = shutdown_listener(shutdown_token.clone())?;

    let db = db::pool::connect(config.database.url().expose_secret())
        .await
        .context("connecting to the database")?;

    let signing_key = Arc::new(
        signing_key_from_base64_pkcs8(config.server.signing_key().expose_secret())
            .context("loading signing key")?,
    );

    let listener = TcpListener::bind(config.server.addr())
        .await
        .with_context(|| format!("binding {}", config.server.addr()))?;

    info!(
        addr = %listener.local_addr()?,
        kid = %signing_key.jwk.kid,
        "listening..."
    );

    let state = AppState {
        db,
        signing_key,
        server: &config.server,
    };

    let serve = server::serve(listener, state, shutdown_token.clone());

    let ((), result) = tokio::join!(shutdown, serve);

    result.context("http server failed")
}
