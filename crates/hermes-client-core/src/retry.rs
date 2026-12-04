//! Waiting before trying again: one doubling backoff for the gateway and voice reconnects.

use std::time::Duration;

/// How long to wait before attempt `attempt` (1-based): `first`, then doubled each time up to
/// `cap`, spread by up to `spread` either way (0.2: ±20 %) so that many clients that lost the
/// same server do not all come back at the same moment.
pub fn backoff(attempt: u32, first: Duration, cap: Duration, spread: f64) -> Duration {
    let doublings = attempt.saturating_sub(1).min(16);
    let base = first.saturating_mul(1 << doublings).min(cap);
    if spread <= 0.0 {
        return base;
    }
    base.mul_f64(rand::random_range(1.0 - spread..1.0 + spread))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn doubles_from_the_first_wait_up_to_the_cap() {
        let (first, cap) = (Duration::from_millis(500), Duration::from_secs(5));
        let waits: Vec<u64> = (1..=6)
            .map(|n| backoff(n, first, cap, 0.0).as_millis() as u64)
            .collect();
        assert_eq!(waits, [500, 1000, 2000, 4000, 5000, 5000]);
        assert_eq!(backoff(u32::MAX, first, cap, 0.0), cap);
        for _ in 0..50 {
            let d = backoff(2, first, cap, 0.25).as_secs_f64();
            assert!((0.75..=1.25).contains(&d), "{d}");
        }
    }
}
