use std::{convert::Infallible, num::NonZeroUsize};

use serde::Deserialize;

use cfg::Validate;

#[derive(Debug, Deserialize)]
pub struct ChannelConfig {
    /// Largest state one connection may hold in a channel, serialized.
    /// A single state always fits in one message.
    #[serde(rename = "max_state_kib", deserialize_with = "cfg::deserialize_kib")]
    max_state_bytes: NonZeroUsize, // CHANNEL_MAX_STATE_KIB

    /// Most connections a channel holds at once, silent ones included.
    /// Every listener receives every change, so this bounds the channel's fan-out.
    max_listeners: NonZeroUsize, // CHANNEL_MAX_LISTENERS

    /// Largest size of all of a channel's states together.
    /// Every new listener receives all of them, so this bounds the snapshot.
    #[serde(
        rename = "max_total_state_kib",
        deserialize_with = "cfg::deserialize_kib"
    )]
    max_total_state_bytes: NonZeroUsize, // CHANNEL_MAX_TOTAL_STATE_KIB

    /// How far past `max_total_state_bytes` existing states may still grow,
    /// so they aren't refused outright once the channel is full.
    #[serde(rename = "state_leeway_kib", deserialize_with = "cfg::deserialize_kib")]
    state_leeway_bytes: NonZeroUsize, // CHANNEL_STATE_LEEWAY_KIB
}

impl ChannelConfig {
    pub const fn max_state_bytes(&self) -> usize {
        self.max_state_bytes.get()
    }

    pub const fn max_listeners(&self) -> usize {
        self.max_listeners.get()
    }

    pub const fn max_total_state_bytes(&self) -> usize {
        self.max_total_state_bytes.get()
    }

    pub const fn state_leeway_bytes(&self) -> usize {
        self.state_leeway_bytes.get()
    }
}

impl Validate for ChannelConfig {
    type Error = Infallible;

    fn validate(&self) -> Result<(), Self::Error> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::ChannelConfig;
    use cfg::load_config;

    const VARS: [&str; 4] = [
        "CHANNEL_MAX_STATE_KIB",
        "CHANNEL_MAX_LISTENERS",
        "CHANNEL_MAX_TOTAL_STATE_KIB",
        "CHANNEL_STATE_LEEWAY_KIB",
    ];

    fn create_config(overrides: &[(&str, &str)]) -> anyhow::Result<ChannelConfig> {
        testkit::with_test_env!(overrides, || load_config("CHANNEL"))
    }

    #[test]
    fn env_test_is_a_valid_config() {
        create_config(&[]).unwrap();
    }

    #[test]
    fn reads_ceilings() {
        let config = create_config(&[
            ("CHANNEL_MAX_STATE_KIB", "4"),
            ("CHANNEL_MAX_LISTENERS", "10000"),
            ("CHANNEL_MAX_TOTAL_STATE_KIB", "256"),
            ("CHANNEL_STATE_LEEWAY_KIB", "32"),
        ])
        .unwrap();

        assert_eq!(config.max_state_bytes(), 4 * 1024);
        assert_eq!(config.max_listeners(), 10_000);
        assert_eq!(config.max_total_state_bytes(), 256 * 1024);
        assert_eq!(config.state_leeway_bytes(), 32 * 1024);
    }

    #[test]
    fn rejects_ceilings_that_are_not_a_positive_whole_number() {
        for var in VARS {
            for value in ["0", "-1", "1.5", "ten"] {
                assert!(
                    create_config(&[(var, value)]).is_err(),
                    "{var}={value}: expected an error"
                );
            }
        }
    }

    #[test]
    fn rejects_kib_too_large_to_count_in_bytes() {
        for var in [
            "CHANNEL_MAX_STATE_KIB",
            "CHANNEL_MAX_TOTAL_STATE_KIB",
            "CHANNEL_STATE_LEEWAY_KIB",
        ] {
            assert!(
                create_config(&[(var, &usize::MAX.to_string())]).is_err(),
                "{var}=usize::MAX: expected an error"
            );
        }
    }

    #[test]
    fn requires_every_ceiling() {
        for var in VARS {
            let result = testkit::with_test_env!(&[], || {
                temp_env::with_var_unset(var, || load_config::<ChannelConfig>("CHANNEL"))
            });

            assert!(result.is_err(), "loaded without {var}");
        }
    }
}
