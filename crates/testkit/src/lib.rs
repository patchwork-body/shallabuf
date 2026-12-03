#![allow(clippy::unwrap_used, clippy::missing_panics_doc)]

pub mod jwks;

use std::collections::BTreeMap;

pub fn read_env(env_file: &[u8]) -> Vec<(String, String)> {
    dotenvy::from_read_iter(env_file)
        .map(Result::unwrap)
        .collect()
}

/// ```ignore
/// Command::new(binary).env_clear().envs(testkit::test_env!())
/// ```
#[macro_export]
macro_rules! test_env {
    () => {
        $crate::read_env(include_bytes!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/.env.test"
        )))
    };
}

/// Runs `f` in the environment from `defaults`
pub fn with_test_env<R>(defaults: &[u8], overrides: &[(&str, &str)], f: impl FnOnce() -> R) -> R {
    let mut vars: BTreeMap<String, String> = read_env(defaults).into_iter().collect();

    vars.extend(overrides.iter().map(|&(k, v)| (k.to_owned(), v.to_owned())));

    let vars: Vec<_> = vars.into_iter().map(|(k, v)| (k, Some(v))).collect();

    temp_env::with_vars(vars, f)
}

/// Runs `f` in the environment from the calling crate's own `.env.test`,
/// with `overrides` replacing individual values.
///
/// ```ignore
/// testkit::with_test_env!(overrides, || load_config("SERVER"))
/// ```
#[macro_export]
macro_rules! with_test_env {
    ($overrides:expr, $f:expr) => {
        $crate::with_test_env(
            include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/.env.test")),
            $overrides,
            $f,
        )
    };
}
