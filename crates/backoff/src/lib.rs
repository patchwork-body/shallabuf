use std::time::Duration;

/// Capped exponential backoff with jitter.
///
/// Each wait multiplies the step, up to `max`,
/// and picks a random point between half and all of it,
/// so callers that failed together don't all retry at the same moment.
///
/// ```
/// use std::time::Duration;
///
/// use backoff::Backoff;
///
/// // 1s, doubling, up to 30s
/// let defaults = Backoff::new();
///
/// // 100ms, tripling, up to 5s
/// let custom = Backoff::new()
///     .min(Duration::from_millis(100))
///     .max(Duration::from_secs(5))
///     .multiplier(3);
/// ```
#[derive(Debug, Clone)]
pub struct Backoff {
    min: Duration,
    max: Duration,
    multiplier: u32,
    step: Duration,
}

impl Default for Backoff {
    fn default() -> Self {
        Self::new()
    }
}

impl Backoff {
    pub const DEFAULT_MIN: Duration = Duration::from_secs(1);
    pub const DEFAULT_MAX: Duration = Duration::from_secs(30);
    pub const DEFAULT_MULTIPLIER: u32 = 2;

    pub const fn new() -> Self {
        Self {
            min: Self::DEFAULT_MIN,
            max: Self::DEFAULT_MAX,
            multiplier: Self::DEFAULT_MULTIPLIER,
            step: Self::DEFAULT_MIN,
        }
    }

    /// The first step, and the one [`reset`](Self::reset) goes back to.
    #[must_use]
    pub const fn min(mut self, min: Duration) -> Self {
        self.min = min;
        self.step = min;
        self
    }

    /// The largest step; a `min` above it is lowered to it.
    #[must_use]
    pub const fn max(mut self, max: Duration) -> Self {
        self.max = max;
        self
    }

    /// How many times longer each step is than the last.
    ///
    /// `2` doubles it, `1` keeps every step the same; `0` counts as `1`.
    #[must_use]
    pub const fn multiplier(mut self, multiplier: u32) -> Self {
        self.multiplier = if multiplier == 0 { 1 } else { multiplier };
        self
    }

    /// Starts over from `min`, e.g. after an attempt succeeds.
    pub const fn reset(&mut self) {
        self.step = self.min;
    }

    /// Returns how long to wait before the next attempt, and grows the step for the one after.
    pub fn next_wait(&mut self) -> Duration {
        let step = self.step.min(self.max);
        self.step = step.saturating_mul(self.multiplier).min(self.max);

        rand::random_range(step / 2..=step)
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::Backoff;

    /// The steps a backoff should take, without jitter.
    fn steps(min: Duration, max: Duration, multiplier: u32) -> impl Iterator<Item = Duration> {
        std::iter::successors(Some(min.min(max)), move |step| {
            Some(step.saturating_mul(multiplier).min(max))
        })
    }

    fn assert_follows(backoff: &mut Backoff, steps: impl Iterator<Item = Duration>) {
        for step in steps.take(10) {
            let wait = backoff.next_wait();

            assert!(
                wait >= step / 2 && wait <= step,
                "{wait:?} outside {step:?}"
            );
        }
    }

    #[test]
    fn default_uses_new() {
        assert_follows(
            &mut Backoff::default(),
            steps(
                Backoff::DEFAULT_MIN,
                Backoff::DEFAULT_MAX,
                Backoff::DEFAULT_MULTIPLIER,
            ),
        );
    }

    #[test]
    fn defaults_double_from_one_second_up_to_thirty() {
        assert_follows(
            &mut Backoff::new(),
            steps(Duration::from_secs(1), Duration::from_secs(30), 2),
        );
    }

    #[test]
    fn follows_custom_min_max_and_multiplier() {
        let (min, max) = (Duration::from_millis(100), Duration::from_secs(5));

        assert_follows(
            &mut Backoff::new().min(min).max(max).multiplier(3),
            steps(min, max, 3),
        );
    }

    #[test]
    fn multiplier_of_one_keeps_every_step_the_same() {
        let min = Duration::from_millis(200);

        for multiplier in [0, 1] {
            assert_follows(
                &mut Backoff::new().min(min).multiplier(multiplier),
                steps(min, Backoff::DEFAULT_MAX, 1),
            );
        }
    }

    #[test]
    fn never_waits_longer_than_max() {
        let max = Duration::from_secs(5);
        let mut backoff = Backoff::new().min(Duration::from_mins(1)).max(max);

        for _ in 0..5 {
            assert!(backoff.next_wait() <= max);
        }
    }

    #[test]
    fn starts_over_after_a_reset() {
        let mut backoff = Backoff::new();
        for _ in 0..5 {
            backoff.next_wait();
        }

        backoff.reset();

        assert!(backoff.next_wait() <= Backoff::DEFAULT_MIN);
    }
}
