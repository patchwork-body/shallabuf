use cfg::config;

use super::{database::DatabaseConfig, server::ServerConfig};

config! {
    server: ServerConfig,
    database: DatabaseConfig,
}
