mod types;
mod utils;

use anyhow::Context;
use serde::de::DeserializeOwned;

pub use types::{NonZeroDuration, ZeroDuration};
pub use utils::{deserialize_kib, deserialize_secs};

pub trait Validate {
    type Error: std::error::Error + Send + Sync + 'static;

    /// # Errors
    ///
    /// Returns an error if:
    /// - the config section violates one of its own invariants;
    fn validate(&self) -> Result<(), Self::Error>;
}

/// Loads a config section from the process's `{prefix}_*` environment variables.
///
/// # Errors
///
/// Returns an error if:
/// - a required environment variable is missing;
/// - a value can't be parsed into `T`;
/// - `T`'s own validation fails;
pub fn load_config<T: DeserializeOwned + Validate>(prefix: &str) -> anyhow::Result<T> {
    let cfg: T = config::Config::builder()
        .add_source(config::Environment::with_prefix(prefix).ignore_empty(true))
        .build()
        .and_then(config::Config::try_deserialize::<_>)
        .with_context(|| format!("loading {prefix}_* env vars"))?;

    cfg.validate()
        .with_context(|| format!("validating {prefix}_* env vars"))?;

    Ok(cfg)
}

/// Declares `pub struct Config` loaded from the environment.
///
/// Each field is loaded via [`load_config`] from the env vars prefixed with
/// the field's own name, uppercased (e.g. `server` reads `SERVER_*`, `database` reads `DATABASE_*`).
///
/// Validation has two levels:
/// - each section validates itself as it loads;
/// - `Config` validates the limits across sections, through the caller's [`Validate`] impl.
///
/// ```ignore
/// cfg::config! {
///     server: ServerConfig,
///     database: DatabaseConfig,
/// }
///
/// impl cfg::Validate for Config {
///     type Error = std::convert::Infallible;
///
///     fn validate(&self) -> Result<(), Self::Error> {
///         Ok(())
///     }
/// }
/// ```
#[macro_export]
macro_rules! config {
    ($($field:ident: $ty:ty),+ $(,)?) => {
        #[derive(Debug)]
        pub struct Config {
            $(pub $field: $ty,)+
        }

        impl Config {
            /// # Errors
            ///
            /// Returns an error if:
            /// - a required environment variable is missing;
            /// - a value can't be parsed into its config type;
            /// - a config section fails its own validation;
            /// - the sections together break a limit that spans them;
            pub fn from_env() -> ::anyhow::Result<Self> {
                let config = Self {
                    $($field: $crate::load_config(&::std::stringify!($field).to_uppercase())?,)+
                };

                ::anyhow::Context::context(
                    $crate::Validate::validate(&config),
                    "validating the config across sections",
                )?;

                Ok(config)
            }
        }
    };
}
