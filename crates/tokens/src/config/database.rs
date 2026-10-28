use secrecy::{ExposeSecret, SecretString};
use serde::Deserialize;
use thiserror::Error;

use cfg::Validate;

#[derive(Error, Debug, PartialEq, Eq)]
pub enum DatabaseConfigError {
    #[error("DATABASE_URL must start with postgres:// or postgresql://")]
    NotPostgres,
}

#[derive(Debug, Deserialize)]
pub struct DatabaseConfig {
    url: SecretString, // DATABASE_URL
}

impl DatabaseConfig {
    pub fn url(&self) -> &SecretString {
        &self.url
    }
}

impl Validate for DatabaseConfig {
    type Error = DatabaseConfigError;

    fn validate(&self) -> Result<(), Self::Error> {
        let url = self.url.expose_secret();

        if url.starts_with("postgres://") || url.starts_with("postgresql://") {
            Ok(())
        } else {
            Err(DatabaseConfigError::NotPostgres)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{DatabaseConfig, DatabaseConfigError};
    use cfg::load_config;
    use secrecy::ExposeSecret;

    fn create_config(overrides: &[(&str, &str)]) -> anyhow::Result<DatabaseConfig> {
        testkit::with_test_env!(overrides, || load_config("DATABASE"))
    }

    #[test]
    fn env_test_is_a_valid_config() {
        create_config(&[]).unwrap();
    }

    #[test]
    fn reads_the_url_with_either_scheme() {
        for url in [
            "postgres://localhost/tokens",
            "postgresql://localhost/tokens",
        ] {
            let config = create_config(&[("DATABASE_URL", url)]).unwrap();

            assert_eq!(config.url().expose_secret(), url);
        }
    }

    #[test]
    fn rejects_a_non_postgres_url() {
        let err = create_config(&[("DATABASE_URL", "mysql://localhost/tokens")]).unwrap_err();

        assert_eq!(
            err.downcast_ref::<DatabaseConfigError>(),
            Some(&DatabaseConfigError::NotPostgres),
        );
    }

    #[test]
    fn debug_redacts_the_url() {
        let config = create_config(&[("DATABASE_URL", "postgres://user:secret@host/db")]).unwrap();

        assert!(!format!("{config:?}").contains("secret"));
    }
}
