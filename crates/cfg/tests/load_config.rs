#![allow(clippy::unwrap_used)]

use cfg::{Validate, load_config};
use serde::Deserialize;
use temp_env::with_vars;
use thiserror::Error;

#[derive(Debug, Deserialize)]
struct Section {
    name: String,
    count: u32,
}

#[derive(Debug, Error)]
#[error("count must not be 13")]
struct UnluckyCount;

impl Validate for Section {
    type Error = UnluckyCount;

    fn validate(&self) -> Result<(), Self::Error> {
        if self.count == 13 {
            return Err(UnluckyCount);
        }

        Ok(())
    }
}

/// Runs `load_config("CFGTEST")` with exactly these `CFGTEST_*` variables set.
fn load(vars: &[(&str, Option<&str>)]) -> anyhow::Result<Section> {
    let unset = [("CFGTEST_NAME", None), ("CFGTEST_COUNT", None)];

    with_vars(
        unset.iter().chain(vars).copied().collect::<Vec<_>>(),
        || load_config("CFGTEST"),
    )
}

#[test]
fn reads_the_prefixed_vars() {
    let section = load(&[
        ("CFGTEST_NAME", Some("alpha")),
        ("CFGTEST_COUNT", Some("3")),
    ])
    .unwrap();

    assert_eq!(section.name, "alpha");
    assert_eq!(section.count, 3);
}

#[test]
fn fails_when_a_var_is_missing() {
    let err = load(&[("CFGTEST_NAME", Some("alpha"))]).unwrap_err();

    assert_eq!(err.to_string(), "loading CFGTEST_* env vars");
}

#[test]
fn treats_an_empty_var_as_missing() {
    let err = load(&[("CFGTEST_NAME", Some("")), ("CFGTEST_COUNT", Some("3"))]).unwrap_err();

    assert_eq!(err.to_string(), "loading CFGTEST_* env vars");
}

#[test]
fn fails_when_a_value_does_not_parse() {
    let err = load(&[
        ("CFGTEST_NAME", Some("alpha")),
        ("CFGTEST_COUNT", Some("three")),
    ])
    .unwrap_err();

    assert_eq!(err.to_string(), "loading CFGTEST_* env vars");
}

#[test]
fn fails_when_validation_fails() {
    let err = load(&[
        ("CFGTEST_NAME", Some("alpha")),
        ("CFGTEST_COUNT", Some("13")),
    ])
    .unwrap_err();

    assert_eq!(err.to_string(), "validating CFGTEST_* env vars");
    assert!(err.downcast_ref::<UnluckyCount>().is_some(), "{err:#}");
}

cfg::config! {
    first: Section,
    second: Section,
}

#[derive(Debug, Error)]
#[error("sections must not share a name")]
pub struct SharedName;

impl Validate for Config {
    type Error = SharedName;

    fn validate(&self) -> Result<(), Self::Error> {
        if self.first.name == self.second.name {
            return Err(SharedName);
        }

        Ok(())
    }
}

#[test]
fn config_macro_loads_each_field_from_its_own_prefix() {
    let config = with_vars(
        [
            ("FIRST_NAME", Some("alpha")),
            ("FIRST_COUNT", Some("1")),
            ("SECOND_NAME", Some("beta")),
            ("SECOND_COUNT", Some("2")),
        ],
        Config::from_env,
    )
    .unwrap();

    assert_eq!(
        (config.first.name.as_str(), config.first.count),
        ("alpha", 1)
    );
    assert_eq!(
        (config.second.name.as_str(), config.second.count),
        ("beta", 2)
    );
}

#[test]
fn config_macro_fails_on_the_first_section_that_fails() {
    let err = with_vars(
        [
            ("FIRST_NAME", Some("alpha")),
            ("FIRST_COUNT", Some("1")),
            ("SECOND_NAME", None::<&str>),
            ("SECOND_COUNT", None),
        ],
        Config::from_env,
    )
    .unwrap_err();

    assert_eq!(err.to_string(), "loading SECOND_* env vars");
}

#[test]
fn config_macro_validates_sections_together() {
    let err = with_vars(
        [
            ("FIRST_NAME", Some("alpha")),
            ("FIRST_COUNT", Some("1")),
            ("SECOND_NAME", Some("alpha")),
            ("SECOND_COUNT", Some("2")),
        ],
        Config::from_env,
    )
    .unwrap_err();

    assert_eq!(err.to_string(), "validating the config across sections");
    assert!(err.downcast_ref::<SharedName>().is_some(), "{err:#}");
}
