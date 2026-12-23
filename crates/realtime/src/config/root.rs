use thiserror::Error;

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

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error(
        "CHANNEL_MAX_STATE_KIB ({state_kib}) must leave {envelope_bytes} bytes for the fields around a presence within SERVER_MAX_MESSAGE_KIB ({message_kib})"
    )]
    PresenceExceedsMessage {
        state_kib: usize,
        message_kib: usize,
        envelope_bytes: usize,
    },
}

impl Validate for Config {
    type Error = ConfigError;

    fn validate(&self) -> Result<(), Self::Error> {
        let state = self.channel.max_state_bytes();
        let message = self.server.max_message_bytes();

        if state.saturating_add(protocol::MAX_ENVELOPE_BYTES) > message {
            return Err(ConfigError::PresenceExceedsMessage {
                state_kib: state / 1024,
                message_kib: message / 1024,
                envelope_bytes: protocol::MAX_ENVELOPE_BYTES,
            });
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{Config, ConfigError};

    fn create_config(overrides: &[(&str, &str)]) -> anyhow::Result<Config> {
        testkit::with_test_env!(overrides, Config::from_env)
    }

    #[test]
    fn env_test_is_a_valid_config() {
        create_config(&[]).unwrap();
    }

    #[test]
    fn presence_ceiling_at_message_limit_fails_to_load() {
        let err = create_config(&[
            ("CHANNEL_MAX_STATE_KIB", "64"),
            ("SERVER_MAX_MESSAGE_KIB", "64"),
        ])
        .unwrap_err();

        assert_eq!(err.to_string(), "validating the config across sections");
        assert!(
            matches!(
                err.downcast_ref::<ConfigError>(),
                Some(ConfigError::PresenceExceedsMessage {
                    state_kib: 64,
                    message_kib: 64,
                    ..
                })
            ),
            "{err:#}"
        );
    }

    #[test]
    fn presence_ceiling_one_envelope_under_message_limit_loads() {
        create_config(&[
            ("CHANNEL_MAX_STATE_KIB", "63"),
            ("SERVER_MAX_MESSAGE_KIB", "64"),
        ])
        .unwrap();
    }
}
