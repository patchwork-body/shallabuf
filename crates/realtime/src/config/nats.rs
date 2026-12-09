use std::{str::FromStr, time::Duration};

use async_nats::ServerAddr;
use serde::Deserialize;
use thiserror::Error;

use cfg::{NonZeroDuration, Validate};

#[derive(Error, Debug)]
pub enum NatsConfigError {
    #[error("NATS_URL ({url}) is not a NATS server address: {source}")]
    InvalidUrl {
        url: String,
        #[source]
        source: std::io::Error,
    },

    #[error("NATS_URL ({url}) has no host")]
    MissingHost { url: String },
}

#[derive(Debug, Deserialize)]
pub struct NatsConfig {
    /// The NATS server nodes exchange channel changes through.
    url: String, // NATS_URL

    /// How long connecting to NATS may take at startup before the node gives up.
    #[serde(
        rename = "connect_timeout_secs",
        deserialize_with = "cfg::deserialize_secs"
    )]
    connect_timeout: NonZeroDuration, // NATS_CONNECT_TIMEOUT_SECS

    /// How long subscribing to a channel's subject may take, until it has been sent to NATS.
    #[serde(
        rename = "subscribe_timeout_secs",
        deserialize_with = "cfg::deserialize_secs"
    )]
    subscribe_timeout: NonZeroDuration, // NATS_SUBSCRIBE_TIMEOUT_SECS

    /// How long publishing to a channel's subject may wait for room in the NATS client's outgoing queue.
    #[serde(
        rename = "publish_timeout_secs",
        deserialize_with = "cfg::deserialize_secs"
    )]
    publish_timeout: NonZeroDuration, // NATS_PUBLISH_TIMEOUT_SECS

    /// How long a running node may stay disconnected from NATS before it exits.
    #[serde(
        rename = "grace_period_secs",
        deserialize_with = "cfg::deserialize_secs"
    )]
    grace_period: NonZeroDuration, // NATS_GRACE_PERIOD_SECS
}

impl NatsConfig {
    pub fn url(&self) -> &str {
        &self.url
    }

    pub const fn connect_timeout(&self) -> Duration {
        self.connect_timeout.get()
    }

    pub const fn subscribe_timeout(&self) -> Duration {
        self.subscribe_timeout.get()
    }

    pub const fn publish_timeout(&self) -> Duration {
        self.publish_timeout.get()
    }

    pub const fn grace_period(&self) -> Duration {
        self.grace_period.get()
    }
}

impl Validate for NatsConfig {
    type Error = NatsConfigError;

    fn validate(&self) -> Result<(), Self::Error> {
        let addr =
            ServerAddr::from_str(&self.url).map_err(|source| NatsConfigError::InvalidUrl {
                url: self.url.clone(),
                source,
            })?;

        if addr.into_inner().host_str().is_none_or(str::is_empty) {
            return Err(NatsConfigError::MissingHost {
                url: self.url.clone(),
            });
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::{NatsConfig, NatsConfigError};
    use cfg::load_config;

    fn create_config(overrides: &[(&str, &str)]) -> anyhow::Result<NatsConfig> {
        testkit::with_test_env!(overrides, || load_config("NATS"))
    }

    #[test]
    fn env_test_is_a_valid_config() {
        create_config(&[]).unwrap();
    }

    #[test]
    fn reads_url_and_timeouts() {
        let config = create_config(&[
            ("NATS_URL", "nats://nats.internal:4222"),
            ("NATS_CONNECT_TIMEOUT_SECS", "2.5"),
            ("NATS_SUBSCRIBE_TIMEOUT_SECS", "0.5"),
            ("NATS_PUBLISH_TIMEOUT_SECS", "0.25"),
            ("NATS_GRACE_PERIOD_SECS", "7"),
        ])
        .unwrap();

        assert_eq!(config.url(), "nats://nats.internal:4222");
        assert_eq!(config.connect_timeout(), Duration::from_millis(2500));
        assert_eq!(config.subscribe_timeout(), Duration::from_millis(500));
        assert_eq!(config.publish_timeout(), Duration::from_millis(250));
        assert_eq!(config.grace_period(), Duration::from_secs(7));
    }

    #[test]
    fn rejects_a_url_without_a_host() {
        let err = create_config(&[("NATS_URL", "nats://")]).unwrap_err();

        assert!(
            matches!(
                err.downcast_ref::<NatsConfigError>(),
                Some(NatsConfigError::MissingHost { .. })
            ),
            "expected MissingHost, got {err:#}"
        );
    }

    #[test]
    fn rejects_a_url_that_is_not_a_nats_address() {
        for url in ["http://nats.internal:4222", "nats://host:port"] {
            let err = create_config(&[("NATS_URL", url)]).unwrap_err();

            assert!(
                matches!(
                    err.downcast_ref::<NatsConfigError>(),
                    Some(NatsConfigError::InvalidUrl { .. })
                ),
                "NATS_URL={url}: expected InvalidUrl, got {err:#}"
            );
        }
    }

    #[test]
    fn rejects_durations_that_are_not_durations() {
        for value in ["0", "-1", "inf", "NaN", "ten"] {
            for var in [
                "NATS_CONNECT_TIMEOUT_SECS",
                "NATS_SUBSCRIBE_TIMEOUT_SECS",
                "NATS_PUBLISH_TIMEOUT_SECS",
                "NATS_GRACE_PERIOD_SECS",
            ] {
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
            "NATS_URL",
            "NATS_CONNECT_TIMEOUT_SECS",
            "NATS_SUBSCRIBE_TIMEOUT_SECS",
            "NATS_PUBLISH_TIMEOUT_SECS",
            "NATS_GRACE_PERIOD_SECS",
        ] {
            let result = testkit::with_test_env!(&[], || {
                temp_env::with_var_unset(var, || load_config::<NatsConfig>("NATS"))
            });

            assert!(result.is_err(), "loaded without {var}");
        }
    }
}
