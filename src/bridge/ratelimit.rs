use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::Serialize;

/// A rate limiter using a sliding window per IP address.
#[derive(Clone)]
pub(crate) struct RateLimiter {
    state: Arc<Mutex<HashMap<IpAddr, Vec<Instant>>>>,
    max_requests: u32,
    window: Duration,
    allowed: Arc<AtomicU64>,
    rejected: Arc<AtomicU64>,
}

impl RateLimiter {
    /// Creates a new RateLimiter.
    pub(crate) fn new(max_requests: u32, window: Duration) -> Self {
        Self {
            state: Arc::new(Mutex::new(HashMap::new())),
            max_requests,
            window,
            allowed: Arc::new(AtomicU64::new(0)),
            rejected: Arc::new(AtomicU64::new(0)),
        }
    }

    /// Checks if a request from the given IP is allowed.
    /// Returns Ok(()) if under the limit, or Err(retry_after) if the limit is exceeded.
    pub(crate) fn check(&self, ip: IpAddr) -> Result<(), Duration> {
        let mut state = self.state.lock().unwrap();
        let now = Instant::now();

        let entries = state.entry(ip).or_insert_with(Vec::new);

        // Remove entries outside the sliding window
        entries.retain(|&t| now.duration_since(t) <= self.window);

        if entries.len() < self.max_requests as usize {
            entries.push(now);
            self.allowed.fetch_add(1, Ordering::Relaxed);
            Ok(())
        } else {
            // Find the oldest entry to determine when the next request is allowed
            let oldest = entries[0];
            let elapsed = now.duration_since(oldest);
            let retry_after = self.window.saturating_sub(elapsed);
            self.rejected.fetch_add(1, Ordering::Relaxed);
            Err(retry_after)
        }
    }

    /// Periodically cleans up IPs that have no active entries in the window.
    pub(crate) fn cleanup(&self) {
        let mut state = self.state.lock().unwrap();
        let now = Instant::now();

        state.retain(|_, entries| {
            entries.retain(|&t| now.duration_since(t) <= self.window);
            !entries.is_empty()
        });
    }

    pub(crate) fn metrics(&self) -> RateLimitMetrics {
        let state = self.state.lock().unwrap();
        RateLimitMetrics {
            max_requests: self.max_requests,
            window_secs: self.window.as_secs(),
            tracked_clients: state.len(),
            active_requests: state.values().map(Vec::len).sum(),
            allowed_total: self.allowed.load(Ordering::Relaxed),
            rejected_total: self.rejected.load(Ordering::Relaxed),
        }
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RateLimitMetrics {
    pub max_requests: u32,
    pub window_secs: u64,
    pub tracked_clients: usize,
    pub active_requests: usize,
    pub allowed_total: u64,
    pub rejected_total: u64,
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;

    #[test]
    fn allows_requests_under_limit() {
        let limiter = RateLimiter::new(3, Duration::from_secs(60));
        let ip: IpAddr = "127.0.0.1".parse().unwrap();

        assert!(limiter.check(ip).is_ok());
        assert!(limiter.check(ip).is_ok());
        assert!(limiter.check(ip).is_ok());
    }

    #[test]
    fn rejects_at_limit() {
        let limiter = RateLimiter::new(2, Duration::from_secs(60));
        let ip: IpAddr = "127.0.0.1".parse().unwrap();

        assert!(limiter.check(ip).is_ok());
        assert!(limiter.check(ip).is_ok());
        assert!(limiter.check(ip).is_err());

        let metrics = limiter.metrics();
        assert_eq!(metrics.allowed_total, 2);
        assert_eq!(metrics.rejected_total, 1);
    }

    #[test]
    fn different_ips_have_separate_limits() {
        let limiter = RateLimiter::new(1, Duration::from_secs(60));
        let ip_a: IpAddr = "127.0.0.1".parse().unwrap();
        let ip_b: IpAddr = "192.168.1.1".parse().unwrap();

        assert!(limiter.check(ip_a).is_ok());
        assert!(limiter.check(ip_b).is_ok());
        assert!(limiter.check(ip_a).is_err());
    }

    #[test]
    fn cleanup_removes_stale_entries() {
        let limiter = RateLimiter::new(1, Duration::from_millis(10));
        let ip: IpAddr = "127.0.0.1".parse().unwrap();

        assert!(limiter.check(ip).is_ok());

        // Wait for the window to expire
        thread::sleep(Duration::from_millis(15));
        limiter.cleanup();

        assert!(limiter.check(ip).is_ok());
    }
}
