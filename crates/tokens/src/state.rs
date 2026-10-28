use std::sync::Arc;

use axum::extract::FromRef;
use sqlx::PgPool;

use jose::signing::SigningKey;

use crate::config::ServerConfig;

#[derive(Debug, Clone)]
pub struct AppState {
    pub db: PgPool,
    pub signing_key: Arc<SigningKey>,
    pub server: &'static ServerConfig,
}

impl FromRef<AppState> for PgPool {
    fn from_ref(state: &AppState) -> Self {
        state.db.clone()
    }
}

impl FromRef<AppState> for Arc<SigningKey> {
    fn from_ref(state: &AppState) -> Self {
        Self::clone(&state.signing_key)
    }
}

impl FromRef<AppState> for &'static ServerConfig {
    fn from_ref(state: &AppState) -> Self {
        state.server
    }
}
