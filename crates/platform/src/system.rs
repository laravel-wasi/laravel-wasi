//! The clock and random source shared by the target adapters.

use std::sync::OnceLock;
use std::time::UNIX_EPOCH;

use crate::{Clock, Random, RandomError};

/// The target's wall clock and monotonic clock, read through `laravel_rt` so it works on Workers.
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now_unix_millis(&self) -> u64 {
        let since_epoch = laravel_rt::system_time().duration_since(UNIX_EPOCH).unwrap_or_default();
        u64::try_from(since_epoch.as_millis()).unwrap_or(u64::MAX)
    }

    fn monotonic_millis(&self) -> u64 {
        static START: OnceLock<laravel_rt::Instant> = OnceLock::new();
        let start = *START.get_or_init(laravel_rt::now);
        u64::try_from(laravel_rt::now().duration_since(start).as_millis()).unwrap_or(u64::MAX)
    }
}

/// The target's cryptographically secure random source: `wasi:random` on WASI, `crypto` on Workers.
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemRandom;

impl Random for SystemRandom {
    fn fill_bytes(&self, dest: &mut [u8]) -> Result<(), RandomError> {
        getrandom::fill(dest).map_err(|error| RandomError::Unavailable(error.to_string()))
    }
}
