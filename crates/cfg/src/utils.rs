use std::{fmt::Display, num::NonZeroUsize, time::Duration};

use serde::{Deserialize, Deserializer, de::Error};

const BYTES_PER_KIB: NonZeroUsize = NonZeroUsize::new(1024).unwrap();

/// # Errors
///
/// Returns an error if:
/// - the value is not a positive whole number of KiB;
/// - the value is too large to count in bytes;
pub fn deserialize_kib<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<NonZeroUsize, D::Error> {
    let kib = NonZeroUsize::deserialize(deserializer)?;

    kib.checked_mul(BYTES_PER_KIB)
        .ok_or_else(|| D::Error::custom(format!("{kib} KiB: too large to count in bytes")))
}

/// # Errors
///
/// Returns an error if:
/// - the value is not a non-negative, finite number of seconds;
/// - the field's type rejects the resulting `Duration`;
pub fn deserialize_secs<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: TryFrom<Duration, Error: Display>,
{
    let secs = f64::deserialize(deserializer)?;
    let duration =
        Duration::try_from_secs_f64(secs).map_err(|e| D::Error::custom(format!("{secs}: {e}")))?;

    T::try_from(duration).map_err(|e| D::Error::custom(format!("{secs}: {e}")))
}

#[cfg(test)]
mod tests {
    use std::{fmt::Display, num::NonZeroUsize, time::Duration};

    use serde::de::{IntoDeserializer, value::Error};

    use super::{deserialize_kib, deserialize_secs};
    use crate::NonZeroDuration;

    fn kib(value: usize) -> Result<NonZeroUsize, Error> {
        deserialize_kib(value.into_deserializer())
    }

    fn secs<T: TryFrom<Duration, Error: Display>>(value: f64) -> Result<T, Error> {
        deserialize_secs(value.into_deserializer())
    }

    #[test]
    fn kib_counts_bytes() {
        assert_eq!(kib(1).unwrap().get(), 1024);
        assert_eq!(kib(64).unwrap().get(), 64 * 1024);
    }

    #[test]
    fn kib_rejects_zero() {
        assert!(kib(0).is_err());
    }

    #[test]
    fn kib_rejects_more_bytes_than_usize_holds() {
        let too_large = usize::MAX / 1024 + 1;

        assert_eq!(
            kib(too_large).unwrap_err().to_string(),
            format!("{too_large} KiB: too large to count in bytes")
        );
    }

    #[test]
    fn secs_reads_fractions() {
        assert_eq!(secs::<Duration>(0.25).unwrap(), Duration::from_millis(250));
        assert_eq!(secs::<Duration>(10.0).unwrap(), Duration::from_secs(10));
    }

    #[test]
    fn secs_rejects_what_is_not_a_duration() {
        for value in [-1.0, f64::INFINITY, f64::NAN] {
            let err = secs::<Duration>(value).unwrap_err().to_string();

            assert!(err.starts_with(&format!("{value}: ")), "{value}: {err}");
        }
    }

    #[test]
    fn secs_rejects_what_is_not_a_number() {
        let result: Result<Duration, Error> = deserialize_secs("ten".into_deserializer());

        assert!(result.is_err());
    }

    #[test]
    fn secs_passes_the_duration_through_the_field_type() {
        assert_eq!(
            secs::<NonZeroDuration>(0.5).unwrap().get(),
            Duration::from_millis(500)
        );
        assert_eq!(
            secs::<NonZeroDuration>(0.0).unwrap_err().to_string(),
            "0: must be greater than zero"
        );
    }
}
