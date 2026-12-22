//! The server health report (`GET /admin/health` and the console's `health`, #103), and the
//! lock timings it shows.
//!
//! A timed lock ([`lock`]) reads the clock before and after taking the lock and again when the
//! guard drops: three `Instant::now()` calls (a vDSO or `QueryPerformanceCounter` read, tens of
//! nanoseconds) and a few relaxed atomic adds into fixed buckets. No allocation, no extra lock,
//! so it can stay on paths as hot as one audio packet.

use std::ops::{Deref, DerefMut};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use hermes_proto::api::{LockTimes, ServerHealth, StorageHealth};

use crate::state::AppState;

/// Buckets of a [`Histogram`]: bucket 0 holds 0 ns, bucket `i` holds `2^(i-1)..2^i` ns, and the
/// last one everything from about 4.6 minutes on.
const BUCKETS: usize = 40;

/// Durations counted in power-of-two nanosecond buckets, lock-free.
#[derive(Debug)]
pub struct Histogram {
    buckets: [AtomicU64; BUCKETS],
    max_ns: AtomicU64,
}

impl Default for Histogram {
    fn default() -> Self {
        Histogram {
            buckets: [const { AtomicU64::new(0) }; BUCKETS],
            max_ns: AtomicU64::new(0),
        }
    }
}

impl Histogram {
    pub fn record(&self, took: Duration) {
        let ns = u64::try_from(took.as_nanos()).unwrap_or(u64::MAX);
        let bucket = ((u64::BITS - ns.leading_zeros()) as usize).min(BUCKETS - 1);
        self.buckets[bucket].fetch_add(1, Ordering::Relaxed);
        // A plain load first: a new maximum is rare, and `fetch_max` is a compare-and-swap loop.
        if ns > self.max_ns.load(Ordering::Relaxed) {
            self.max_ns.fetch_max(ns, Ordering::Relaxed);
        }
    }

    pub fn count(&self) -> u64 {
        self.buckets.iter().map(|b| b.load(Ordering::Relaxed)).sum()
    }

    pub fn max_ns(&self) -> u64 {
        self.max_ns.load(Ordering::Relaxed)
    }

    /// The upper bound of the bucket holding the `per_mille`/1000 quantile (500 = median),
    /// never above the maximum; 0 with no samples.
    pub fn quantile_ns(&self, per_mille: u64) -> u64 {
        let counts: Vec<u64> = self
            .buckets
            .iter()
            .map(|b| b.load(Ordering::Relaxed))
            .collect();
        let total: u64 = counts.iter().sum();
        if total == 0 {
            return 0;
        }
        let rank = (total * per_mille).div_ceil(1000).max(1);
        let mut seen = 0;
        for (i, count) in counts.iter().enumerate() {
            seen += count;
            if seen >= rank {
                let upper = if i == 0 { 0 } else { 1u64 << i };
                return upper.min(self.max_ns());
            }
        }
        self.max_ns()
    }
}

/// How long one lock is waited for and held.
#[derive(Debug, Default)]
pub struct LockStats {
    wait: Histogram,
    hold: Histogram,
}

impl LockStats {
    pub fn times(&self) -> LockTimes {
        LockTimes {
            samples: self.wait.count(),
            wait_p50_ns: self.wait.quantile_ns(500),
            wait_p99_ns: self.wait.quantile_ns(990),
            wait_max_ns: self.wait.max_ns(),
            hold_p50_ns: self.hold.quantile_ns(500),
            hold_p99_ns: self.hold.quantile_ns(990),
            hold_max_ns: self.hold.max_ns(),
        }
    }
}

/// Takes `mutex` (recovering it if poisoned), counting the wait and, when the guard drops, the
/// hold in `stats`.
pub fn lock<'a, T>(mutex: &'a Mutex<T>, stats: &'a LockStats) -> TimedGuard<'a, T> {
    let asked = Instant::now();
    let guard = mutex.lock().unwrap_or_else(|e| e.into_inner());
    let acquired = Instant::now();
    stats.wait.record(acquired - asked);
    TimedGuard {
        guard,
        acquired,
        stats,
    }
}

/// A [`MutexGuard`] that records how long it was held. The hold is recorded just before the
/// lock is released (a few nanoseconds that count towards it).
pub struct TimedGuard<'a, T> {
    guard: MutexGuard<'a, T>,
    acquired: Instant,
    stats: &'a LockStats,
}

impl<T> Deref for TimedGuard<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.guard
    }
}

impl<T> DerefMut for TimedGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        &mut self.guard
    }
}

impl<T> Drop for TimedGuard<'_, T> {
    fn drop(&mut self) {
        self.stats.hold.record(self.acquired.elapsed());
    }
}

/// The report as of now.
pub fn report(state: &AppState) -> ServerHealth {
    ServerHealth {
        uptime_secs: state.started.elapsed().as_secs(),
        gateway: state.gateway.health(),
        voice: state.voice.health(),
        storage: StorageHealth {
            database_bytes: crate::db::database_size(&state.config().storage.data_dir),
            attachment_bytes: state.files.used(),
        },
    }
}

/// The report in plain words, for the console.
pub fn describe(health: &ServerHealth) -> String {
    let g = &health.gateway;
    let v = &health.voice;
    let lock = &v.lock;
    let s = &health.storage;
    format!(
        "Up for {}\n\
         Gateway: {} connected, {} sessions; queued events {} total, {} at most on one \
         connection (closes at {})\n\
         Last ready: {}, largest {}\n\
         Voice: {} connections, {} rooms, {} people, {} screen shares\n\
         Voice lock ({} times): wait {} typical, {} at p99, {} worst; \
         held {} typical, {} at p99, {} worst\n\
         Storage: database {}, attachments {}",
        duration(health.uptime_secs),
        g.connections,
        g.sessions,
        g.queue_total,
        g.queue_max,
        g.queue_capacity,
        bytes(g.ready_bytes_last),
        bytes(g.ready_bytes_max),
        v.connections,
        v.rooms,
        v.members,
        v.shares,
        lock.samples,
        nanos(lock.wait_p50_ns),
        nanos(lock.wait_p99_ns),
        nanos(lock.wait_max_ns),
        nanos(lock.hold_p50_ns),
        nanos(lock.hold_p99_ns),
        nanos(lock.hold_max_ns),
        bytes(s.database_bytes),
        bytes(s.attachment_bytes),
    )
}

fn duration(secs: u64) -> String {
    let (d, h, m) = (secs / 86_400, secs / 3600 % 24, secs / 60 % 60);
    match (d, h) {
        (0, 0) => format!("{m} min {} s", secs % 60),
        (0, _) => format!("{h} h {m} min"),
        _ => format!("{d} d {h} h"),
    }
}

fn nanos(ns: u64) -> String {
    match ns {
        0..1_000 => format!("{ns} ns"),
        1_000..1_000_000 => format!("{} µs", ns / 1_000),
        _ => format!("{:.1} ms", ns as f64 / 1e6),
    }
}

fn bytes(n: u64) -> String {
    const UNITS: [&str; 4] = ["KB", "MB", "GB", "TB"];
    if n < 1024 {
        return format!("{n} B");
    }
    let mut value = n as f64 / 1024.0;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    format!("{value:.1} {}", UNITS[unit])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ns(n: u64) -> Duration {
        Duration::from_nanos(n)
    }

    #[test]
    fn quantiles_are_bucket_upper_bounds() {
        let h = Histogram::default();
        assert_eq!(h.quantile_ns(500), 0);
        for _ in 0..98 {
            h.record(ns(100)); // bucket 7: 64..128
        }
        h.record(ns(3_000)); // bucket 12: 2048..4096
        h.record(ns(70_000));
        assert_eq!(h.count(), 100);
        assert_eq!(h.quantile_ns(500), 128);
        assert_eq!(h.quantile_ns(990), 4096);
        assert_eq!(h.quantile_ns(1000), 70_000, "never above the maximum");
        assert_eq!(h.max_ns(), 70_000);
    }

    #[test]
    fn zero_and_huge_durations_fit() {
        let h = Histogram::default();
        h.record(Duration::ZERO);
        h.record(Duration::from_secs(10_000));
        assert_eq!(h.count(), 2);
        assert_eq!(h.quantile_ns(500), 0);
        assert_eq!(h.max_ns(), 10_000_000_000_000);
    }

    #[test]
    fn timed_lock_counts_waits_and_holds() {
        let stats = LockStats::default();
        let mutex = Mutex::new(0);
        for _ in 0..3 {
            let mut guard = lock(&mutex, &stats);
            *guard += 1;
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(*lock(&mutex, &stats), 3);
        let times = stats.times();
        assert_eq!(times.samples, 4);
        assert!(times.hold_max_ns >= 1_000_000, "{times:?}");
        assert!(times.hold_p99_ns >= 1_000_000, "{times:?}");
        assert!(times.wait_max_ns < times.hold_max_ns, "{times:?}");
    }

    #[test]
    fn plain_words() {
        assert_eq!(duration(59), "0 min 59 s");
        assert_eq!(duration(3 * 3600 + 120), "3 h 2 min");
        assert_eq!(duration(2 * 86_400 + 3600), "2 d 1 h");
        assert_eq!(nanos(512), "512 ns");
        assert_eq!(nanos(40_960), "40 µs");
        assert_eq!(nanos(2_500_000), "2.5 ms");
        assert_eq!(bytes(10), "10 B");
        assert_eq!(bytes(1536), "1.5 KB");
        assert_eq!(bytes(3 << 30), "3.0 GB");
        let text = describe(&ServerHealth::default());
        assert!(text.contains("Voice lock (0 times)"), "{text}");
    }
}
