use std::{
    net::{IpAddr, SocketAddr},
    time::Duration,
};

use secrecy::{ExposeSecret, SecretString};
use serde::Deserialize;

use cfg::{NonZeroDuration, Validate};

use crate::domain::keys::{SigningKeyError, signing_key_from_base64_pkcs8};

#[derive(Debug, Deserialize)]
pub struct ServerConfig {
    host: IpAddr, // SERVER_HOST
    port: u16,    // SERVER_PORT
    // `openssl genpkey -algorithm ed25519 -outform DER | base64`
    signing_key: SecretString, // SERVER_SIGNING_KEY, base64-encoded Ed25519 PKCS8 DER

    /// How long the realtime service's copy of the JWKS stays fresh
    #[serde(
        rename = "jwks_max_age_secs",
        deserialize_with = "cfg::deserialize_secs"
    )]
    jwks_max_age: NonZeroDuration, // SERVER_JWKS_MAX_AGE_SECS
}

impl ServerConfig {
    pub const fn addr(&self) -> SocketAddr {
        SocketAddr::new(self.host, self.port)
    }

    pub const fn signing_key(&self) -> &SecretString {
        &self.signing_key
    }

    pub const fn jwks_max_age(&self) -> Duration {
        self.jwks_max_age.get()
    }
}

impl Validate for ServerConfig {
    type Error = SigningKeyError;

    fn validate(&self) -> Result<(), Self::Error> {
        signing_key_from_base64_pkcs8(self.signing_key.expose_secret()).map(drop)
    }
}

#[cfg(test)]
mod tests {
    use std::{net::SocketAddr, time::Duration};

    use super::ServerConfig;
    use crate::domain::keys::SigningKeyError;
    use cfg::load_config;

    const OPENSSL_GENERATED_KEY: &str =
        "MC4CAQAwBQYDK2VwBCIEIPmKdoL8ZwwLAj+6CL1PDSGdD/ipk9CuTP2LBQzN9kfT";

    fn create_config(overrides: &[(&str, &str)]) -> anyhow::Result<ServerConfig> {
        testkit::with_test_env!(overrides, || load_config("SERVER"))
    }

    #[test]
    fn env_test_is_a_valid_config() {
        create_config(&[]).unwrap();
    }

    #[test]
    fn addr_joins_host_and_port() {
        for (host, expected) in [("127.0.0.1", "127.0.0.1:8080"), ("::1", "[::1]:8080")] {
            let config = create_config(&[("SERVER_HOST", host), ("SERVER_PORT", "8080")]).unwrap();

            assert_eq!(config.addr(), expected.parse::<SocketAddr>().unwrap());
        }
    }

    #[test]
    fn accepts_an_openssl_generated_key() {
        create_config(&[("SERVER_SIGNING_KEY", OPENSSL_GENERATED_KEY)]).unwrap();
    }

    #[test]
    fn rejects_non_base64() {
        let err = create_config(&[("SERVER_SIGNING_KEY", "not base64!")]).unwrap_err();

        assert_eq!(
            err.downcast_ref::<SigningKeyError>(),
            Some(&SigningKeyError::NotBase64),
        );
    }

    #[test]
    fn rejects_base64_that_is_not_a_pkcs8_key() {
        let err = create_config(&[("SERVER_SIGNING_KEY", "aGVsbG8gd29ybGQ=")]).unwrap_err();

        assert_eq!(
            err.downcast_ref::<SigningKeyError>(),
            Some(&SigningKeyError::NotEd25519Pkcs8),
        );
    }

    #[test]
    fn jwks_max_age_is_read_in_seconds() {
        let config = create_config(&[("SERVER_JWKS_MAX_AGE_SECS", "90")]).unwrap();

        assert_eq!(config.jwks_max_age(), Duration::from_secs(90));
    }

    #[test]
    fn rejects_a_zero_jwks_max_age() {
        create_config(&[("SERVER_JWKS_MAX_AGE_SECS", "0")]).unwrap_err();
    }

    #[test]
    fn debug_redacts_the_signing_key() {
        let config = create_config(&[("SERVER_SIGNING_KEY", OPENSSL_GENERATED_KEY)]).unwrap();

        assert!(!format!("{config:?}").contains(OPENSSL_GENERATED_KEY));
    }
}
