use std::time::Duration;

use thiserror::Error;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct NonZeroDuration(Duration);

impl NonZeroDuration {
    pub const fn new(duration: Duration) -> Option<Self> {
        if duration.is_zero() {
            None
        } else {
            Some(Self(duration))
        }
    }

    pub const fn get(self) -> Duration {
        self.0
    }
}

#[derive(Error, Debug, PartialEq, Eq)]
#[error("must be greater than zero")]
pub struct ZeroDuration;

impl TryFrom<Duration> for NonZeroDuration {
    type Error = ZeroDuration;

    fn try_from(duration: Duration) -> Result<Self, Self::Error> {
        Self::new(duration).ok_or(ZeroDuration)
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::{NonZeroDuration, ZeroDuration};

    #[test]
    fn rejects_zero() {
        assert_eq!(NonZeroDuration::new(Duration::ZERO), None);
        assert_eq!(NonZeroDuration::try_from(Duration::ZERO), Err(ZeroDuration));
    }

    #[test]
    fn keeps_any_other_duration() {
        for duration in [
            Duration::from_nanos(1),
            Duration::from_secs(5),
            Duration::MAX,
        ] {
            assert_eq!(
                NonZeroDuration::new(duration).map(NonZeroDuration::get),
                Some(duration)
            );
            assert_eq!(
                NonZeroDuration::try_from(duration).map(NonZeroDuration::get),
                Ok(duration)
            );
        }
    }

    #[test]
    fn zero_error_says_why() {
        assert_eq!(ZeroDuration.to_string(), "must be greater than zero");
    }
}
