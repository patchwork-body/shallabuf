use std::{fmt, time::Duration};

use redis::{IntoConnectionInfo, RedisError};
use serde::Deserialize;
use thiserror::Error;

use cfg::{NonZeroDuration, Validate};

#[derive(Error, Debug)]
pub enum RedisConfigError {
    /// Leaves the URL out of the message.
    #[error("REDIS_URL is not a Redis URL: {0}")]
    InvalidUrl(#[source] RedisError),
}

#[derive(Deserialize)]
pub struct RedisConfig {
    url: String, // REDIS_URL

    /// How long connecting to Redis may take at startup before the node gives up.
    #[serde(
        rename = "connect_timeout_secs",
        deserialize_with = "cfg::deserialize_secs"
    )]
    connect_timeout: NonZeroDuration, // REDIS_CONNECT_TIMEOUT_SECS

    /// How long one command may take, including waiting for a reconnect.
    #[serde(
        rename = "command_timeout_secs",
        deserialize_with = "cfg::deserialize_secs"
    )]
    command_timeout: NonZeroDuration, // REDIS_COMMAND_TIMEOUT_SECS
}

impl RedisConfig {
    pub fn url(&self) -> &str {
        &self.url
    }

    pub const fn connect_timeout(&self) -> Duration {
        self.connect_timeout.get()
    }

    pub const fn command_timeout(&self) -> Duration {
        self.command_timeout.get()
    }
}

/// Leaves the URL out: it may hold a password.
impl fmt::Debug for RedisConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RedisConfig")
            .field("connect_timeout", &self.connect_timeout)
            .field("command_timeout", &self.command_timeout)
            .finish_non_exhaustive()
    }
}

impl Validate for RedisConfig {
    type Error = RedisConfigError;

    fn validate(&self) -> Result<(), Self::Error> {
        self.url
            .as_str()
            .into_connection_info()
            .map_err(RedisConfigError::InvalidUrl)?;

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::{RedisConfig, RedisConfigError};
    use cfg::load_config;

    fn create_config(overrides: &[(&str, &str)]) -> anyhow::Result<RedisConfig> {
        testkit::with_test_env!(overrides, || load_config("REDIS"))
    }

    #[test]
    fn env_test_is_a_valid_config() {
        create_config(&[]).unwrap();
    }

    #[test]
    fn reads_url_and_timeouts() {
        let config = create_config(&[
            ("REDIS_URL", "redis://redis.internal:6379"),
            ("REDIS_CONNECT_TIMEOUT_SECS", "2.5"),
            ("REDIS_COMMAND_TIMEOUT_SECS", "0.5"),
        ])
        .unwrap();

        assert_eq!(config.url(), "redis://redis.internal:6379");
        assert_eq!(config.connect_timeout(), Duration::from_millis(2500));
        assert_eq!(config.command_timeout(), Duration::from_millis(500));
    }

    #[test]
    fn rejects_a_url_that_is_not_a_redis_url() {
        for url in ["http://redis.internal:6379", "redis://host:port"] {
            let err = create_config(&[("REDIS_URL", url)]).unwrap_err();

            assert!(
                matches!(
                    err.downcast_ref::<RedisConfigError>(),
                    Some(RedisConfigError::InvalidUrl(_))
                ),
                "REDIS_URL={url}: expected InvalidUrl, got {err:#}"
            );
        }
    }

    #[test]
    fn debug_leaves_out_the_url() {
        let config =
            create_config(&[("REDIS_URL", "redis://:hunter2@redis.internal:6379")]).unwrap();

        assert!(!format!("{config:?}").contains("hunter2"));
    }

    #[test]
    fn rejects_durations_that_are_not_durations() {
        for value in ["0", "-1", "inf", "NaN", "ten"] {
            for var in ["REDIS_CONNECT_TIMEOUT_SECS", "REDIS_COMMAND_TIMEOUT_SECS"] {
                assert!(
                    create_config(&[(var, value)]).is_err(),
                    "{var}={value}: expected an error"
                );
            }
        }
    }

    #[test]
    fn requires_every_var() {
        for var in [
            "REDIS_URL",
            "REDIS_CONNECT_TIMEOUT_SECS",
            "REDIS_COMMAND_TIMEOUT_SECS",
        ] {
            let result = testkit::with_test_env!(&[], || {
                temp_env::with_var_unset(var, || load_config::<RedisConfig>("REDIS"))
            });

            assert!(result.is_err(), "loaded without {var}");
        }
    }
}
