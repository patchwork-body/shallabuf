use cfg::config;

use super::{auth::AuthConfig, server::ServerConfig};

config! {
    server: ServerConfig,
    auth: AuthConfig,
}
