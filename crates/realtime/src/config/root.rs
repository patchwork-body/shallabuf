use cfg::config;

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
