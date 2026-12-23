use std::convert::Infallible;

use cfg::{Validate, config};

use super::{
    auth::AuthConfig, channel::ChannelConfig, nats::NatsConfig, redis::RedisConfig,
    server::ServerConfig,
};

config! {
    server: ServerConfig,
    auth: AuthConfig,
    channel: ChannelConfig,
    nats: NatsConfig,
    redis: RedisConfig,
}

impl Validate for Config {
    type Error = Infallible;

    fn validate(&self) -> Result<(), Self::Error> {
        Ok(())
    }
}
