//! Global download speed limit, shared by every connection of every download.
//!
//! Works like a virtual clock: each chunk of `n` bytes "books" n / limit seconds of
//! time. A connection that books time in the future sleeps until then. Since all
//! connections book from the same clock, their combined speed stays at the limit.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

pub struct Limiter {
    /// Bytes per second. 0 means unlimited.
    bps: AtomicU64,
    next_free: Mutex<Instant>,
}

impl Default for Limiter {
    fn default() -> Self {
        Self { bps: AtomicU64::new(0), next_free: Mutex::new(Instant::now()) }
    }
}

impl Limiter {
    pub fn set(&self, bytes_per_sec: u64) {
        self.bps.store(bytes_per_sec, Ordering::Relaxed);
        *self.next_free.lock().unwrap() = Instant::now();
    }

    /// How long to wait after receiving `n` bytes. Zero when unlimited.
    pub fn book(&self, n: usize) -> Duration {
        let bps = self.bps.load(Ordering::Relaxed);
        if bps == 0 || n == 0 {
            return Duration::ZERO;
        }
        let now = Instant::now();
        let mut next = self.next_free.lock().unwrap();
        // Don't let unused time pile up into a burst later.
        let start = (*next).max(now);
        *next = start + Duration::from_secs_f64(n as f64 / bps as f64);
        *next - now
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unlimited_never_waits() {
        let l = Limiter::default();
        assert_eq!(l.book(10_000_000), Duration::ZERO);
    }

    #[test]
    fn limited_books_time() {
        let l = Limiter::default();
        l.set(1000);
        let first = l.book(500);
        let second = l.book(500);
        assert!(first <= Duration::from_millis(500) && first >= Duration::from_millis(490));
        assert!(second >= Duration::from_millis(990) && second <= Duration::from_millis(1000));
    }
}
