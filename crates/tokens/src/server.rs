use axum::{
    Router,
    routing::{get, post},
};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

use crate::{routes, state::AppState};

pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/jwt/issue", post(routes::jwt::issue))
        .route("/.well-known/jwks.json", get(routes::well_known::jwks))
        .with_state(state)
}

/// Serves [`router`] on `listener` until `shutdown` is cancelled.
///
/// # Errors
///
/// Returns an error:
/// - if the server fails while accepting connections;
pub async fn serve(
    listener: TcpListener,
    state: AppState,
    shutdown: CancellationToken,
) -> std::io::Result<()> {
    axum::serve(listener, router(state))
        .with_graceful_shutdown(shutdown.cancelled_owned())
        .await
}
