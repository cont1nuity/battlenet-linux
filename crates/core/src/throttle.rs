//! Shared download throttle: callers wait their turn so the average rate stays under the limit.
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use tokio::sync::Mutex;
use tokio::time::Instant;

pub struct RateLimiter {
    /// Bytes per second, 0 = unlimited. Can change while a download runs.
    rate: AtomicU64,
    next_free: Mutex<Instant>,
}

impl RateLimiter {
    pub fn new(bytes_per_sec: u64) -> Arc<Self> {
        Arc::new(Self { rate: AtomicU64::new(bytes_per_sec), next_free: Mutex::new(Instant::now()) })
    }

    pub fn set_rate(&self, bytes_per_sec: u64) {
        self.rate.store(bytes_per_sec, Ordering::Relaxed);
    }

    /// Reserves `bytes` of bandwidth and sleeps until the reservation starts.
    pub async fn acquire(&self, bytes: u64) {
        let rate = self.rate.load(Ordering::Relaxed);
        if rate == 0 || bytes == 0 {
            return;
        }
        let wait = {
            let mut next = self.next_free.lock().await;
            let now = Instant::now();
            let start = (*next).max(now);
            *next = start + Duration::from_secs_f64(bytes as f64 / rate as f64);
            start - now
        };
        if !wait.is_zero() {
            tokio::time::sleep(wait).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn spaces_requests_to_the_configured_rate() {
        let l = RateLimiter::new(1000);
        let t = Instant::now();
        for _ in 0..4 {
            l.acquire(500).await;
        }
        // The first starts at once; the other three each wait for the 500 B before them.
        assert_eq!(t.elapsed(), Duration::from_millis(1500));
    }

    #[tokio::test(start_paused = true)]
    async fn unlimited_and_rate_changes() {
        let l = RateLimiter::new(0);
        let t = Instant::now();
        l.acquire(10_000_000).await;
        assert_eq!(t.elapsed(), Duration::ZERO);
        l.set_rate(100);
        l.acquire(100).await;
        l.acquire(100).await;
        assert_eq!(t.elapsed(), Duration::from_secs(1));
    }
}
