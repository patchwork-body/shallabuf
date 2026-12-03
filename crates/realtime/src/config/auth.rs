use std::time::Duration;

use serde::Deserialize;
use thiserror::Error;
use url::{Host, Url};

use cfg::{NonZeroDuration, Validate};

#[derive(Error, Debug, PartialEq, Eq)]
pub enum AuthConfigError {
    #[error("AUTH_JWKS_URL ({url}) must use https, or http on a loopback address")]
    InsecureJwksUrl { url: Url },
}

#[derive(Debug, Deserialize)]
pub struct AuthConfig {
    /// Where the auth service publishes its public keys.
    jwks_url: Url, // AUTH_JWKS_URL

    /// How often a token with an unknown `kid` can trigger a JWKS refresh.
    #[serde(
        rename = "jwks_refresh_min_interval_secs",
        deserialize_with = "cfg::deserialize_secs"
    )]
    jwks_refresh_min_interval: NonZeroDuration, // AUTH_JWKS_REFRESH_MIN_INTERVAL_SECS
}

impl AuthConfig {
    pub const fn jwks_url(&self) -> &Url {
        &self.jwks_url
    }

    pub const fn jwks_refresh_min_interval(&self) -> Duration {
        self.jwks_refresh_min_interval.get()
    }
}

impl Validate for AuthConfig {
    type Error = AuthConfigError;

    fn validate(&self) -> Result<(), Self::Error> {
        let secure = match self.jwks_url.scheme() {
            "https" => true,
            "http" => self.jwks_url.host().is_some_and(|host| is_loopback(&host)),
            _ => false,
        };

        if !secure {
            return Err(AuthConfigError::InsecureJwksUrl {
                url: self.jwks_url.clone(),
            });
        }

        Ok(())
    }
}

fn is_loopback(host: &Host<&str>) -> bool {
    match host {
        Host::Domain(domain) => *domain == "localhost",
        Host::Ipv4(ip) => ip.is_loopback(),
        Host::Ipv6(ip) => ip.is_loopback(),
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::{AuthConfig, AuthConfigError};
    use cfg::load_config;

    fn create_config(overrides: &[(&str, &str)]) -> anyhow::Result<AuthConfig> {
        testkit::with_test_env!(overrides, || load_config("AUTH"))
    }

    #[test]
    fn env_test_is_a_valid_config() {
        create_config(&[]).unwrap();
    }

    #[test]
    fn accepts_https_anywhere() {
        let url = "https://auth.example.com/.well-known/jwks.json";
        let config = create_config(&[("AUTH_JWKS_URL", url)]).unwrap();

        assert_eq!(config.jwks_url().as_str(), url);
    }

    #[test]
    fn accepts_http_on_loopback() {
        for url in [
            "http://localhost:3000/.well-known/jwks.json",
            "http://127.0.0.1:3000/.well-known/jwks.json",
            "http://[::1]:3000/.well-known/jwks.json",
        ] {
            create_config(&[("AUTH_JWKS_URL", url)]).unwrap();
        }
    }

    #[test]
    fn rejects_http_off_loopback() {
        for url in [
            "http://auth.example.com/.well-known/jwks.json",
            "http://10.0.0.1/.well-known/jwks.json",
        ] {
            let err = create_config(&[("AUTH_JWKS_URL", url)]).unwrap_err();

            assert!(
                matches!(
                    err.downcast_ref::<AuthConfigError>(),
                    Some(AuthConfigError::InsecureJwksUrl { .. })
                ),
                "{url}: expected InsecureJwksUrl, got {err:#}"
            );
        }
    }

    #[test]
    fn rejects_jwks_url_that_is_not_http() {
        for url in [
            "ftp://localhost/jwks.json",
            "file:///jwks.json",
            "not a url",
        ] {
            assert!(
                create_config(&[("AUTH_JWKS_URL", url)]).is_err(),
                "{url}: expected an error"
            );
        }
    }

    #[test]
    fn reads_refresh_min_interval_from_secs() {
        let config = create_config(&[("AUTH_JWKS_REFRESH_MIN_INTERVAL_SECS", "0.5")]).unwrap();

        assert_eq!(
            config.jwks_refresh_min_interval(),
            Duration::from_millis(500)
        );
    }

    #[test]
    fn rejects_refresh_min_interval_that_is_not_a_duration() {
        for value in ["0", "-1", "inf", "ten"] {
            assert!(
                create_config(&[("AUTH_JWKS_REFRESH_MIN_INTERVAL_SECS", value)]).is_err(),
                "AUTH_JWKS_REFRESH_MIN_INTERVAL_SECS={value}: expected an error"
            );
        }
    }

    #[test]
    fn requires_every_setting() {
        for var in ["AUTH_JWKS_URL", "AUTH_JWKS_REFRESH_MIN_INTERVAL_SECS"] {
            let result = testkit::with_test_env!(&[], || {
                temp_env::with_var_unset(var, || load_config::<AuthConfig>("AUTH"))
            });

            assert!(result.is_err(), "loaded without {var}");
        }
    }
}
