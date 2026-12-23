use std::convert::Infallible;

use cfg::{Validate, config};

use super::{database::DatabaseConfig, server::ServerConfig};

config! {
    server: ServerConfig,
    database: DatabaseConfig,
}

impl Validate for Config {
    type Error = Infallible;

    fn validate(&self) -> Result<(), Self::Error> {
        Ok(())
    }
}
