//! Optional in-process per-tenant token-bucket rate limiter for `bookingd` / the reusable router.

use booking_core::TenantId;
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

const IDLE_TTL: Duration = Duration::from_secs(10 * 60);
const PRUNE_THRESHOLD: usize = 1024;

/// Result of one rate-limit check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RateLimitDecision {
    pub allowed: bool,
    /// Suggested `Retry-After` delay when `allowed` is false (never zero).
    pub retry_after: Duration,
}

/// Full token-bucket result used by the HTTP middleware to emit `RateLimit-*` headers.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct RateLimitSnapshot {
    pub allowed: bool,
    pub retry_after: Duration,
    pub limit: u32,
    pub remaining: u32,
    pub reset_after: Duration,
}

/// Token-bucket limiter keyed by tenant. Refills continuously at `requests_per_second` up to
/// `burst` tokens; each request consumes one token.
#[derive(Debug)]
pub struct RateLimiter {
    requests_per_second: f64,
    burst: f64,
    buckets: Mutex<HashMap<TenantId, Bucket>>,
}

#[derive(Debug, Clone, Copy)]
struct Bucket {
    tokens: f64,
    last_refill: Instant,
    last_seen: Instant,
}

impl RateLimiter {
    /// Creates a limiter. Both values must be greater than zero.
    pub fn new(requests_per_second: u32, burst: u32) -> Result<Self, String> {
        if requests_per_second == 0 {
            return Err("rate limit requests-per-second must be greater than zero".into());
        }
        if burst == 0 {
            return Err("rate limit burst must be greater than zero".into());
        }
        Ok(Self {
            requests_per_second: f64::from(requests_per_second),
            burst: f64::from(burst),
            buckets: Mutex::new(HashMap::new()),
        })
    }

    /// Checks one request for `tenant` at the current instant.
    pub fn check(&self, tenant: TenantId) -> RateLimitDecision {
        self.check_at(tenant, Instant::now())
    }

    /// Checks one request for `tenant` at an explicit instant (deterministic tests).
    pub fn check_at(&self, tenant: TenantId, now: Instant) -> RateLimitDecision {
        let snapshot = self.check_snapshot_at(tenant, now);
        RateLimitDecision {
            allowed: snapshot.allowed,
            retry_after: snapshot.retry_after,
        }
    }

    /// Checks one request and returns the token-bucket state for `RateLimit-*` headers.
    pub(crate) fn check_snapshot(&self, tenant: TenantId) -> RateLimitSnapshot {
        self.check_snapshot_at(tenant, Instant::now())
    }

    pub(crate) fn check_snapshot_at(&self, tenant: TenantId, now: Instant) -> RateLimitSnapshot {
        let mut buckets = self
            .buckets
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if buckets.len() >= PRUNE_THRESHOLD {
            buckets.retain(|_, bucket| now.saturating_duration_since(bucket.last_seen) < IDLE_TTL);
        }
        let bucket = buckets.entry(tenant).or_insert(Bucket {
            tokens: self.burst,
            last_refill: now,
            last_seen: now,
        });
        let elapsed = now.saturating_duration_since(bucket.last_refill);
        if elapsed > Duration::ZERO {
            let added = elapsed.as_secs_f64() * self.requests_per_second;
            bucket.tokens = (bucket.tokens + added).min(self.burst);
            bucket.last_refill = now;
        }
        bucket.last_seen = now;
        let allowed = bucket.tokens >= 1.0;
        if allowed {
            bucket.tokens -= 1.0;
        }
        let remaining = bucket.tokens.max(0.0).floor() as u32;
        let reset_seconds =
            ((self.burst - bucket.tokens).max(0.0) / self.requests_per_second).max(0.0);
        let reset_after = Duration::from_secs_f64(reset_seconds);
        let retry_after = if allowed {
            Duration::ZERO
        } else {
            let missing = (1.0 - bucket.tokens).max(0.0);
            Duration::from_secs_f64((missing / self.requests_per_second).max(0.001))
        };
        RateLimitSnapshot {
            allowed,
            retry_after,
            limit: self.burst as u32,
            remaining,
            reset_after,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tenant(byte: u8) -> TenantId {
        let raw = format!("00000000-0000-4000-8000-0000000000{byte:02x}");
        raw.parse().expect("tenant")
    }

    #[test]
    fn rejects_zero_configuration() {
        assert!(RateLimiter::new(0, 1).is_err());
        assert!(RateLimiter::new(1, 0).is_err());
    }

    #[test]
    fn burst_then_refill_per_second() {
        let limiter = RateLimiter::new(1, 2).expect("limiter");
        let start = Instant::now();
        assert!(limiter.check_at(tenant(1), start).allowed);
        assert!(limiter.check_at(tenant(1), start).allowed);

        let denied = limiter.check_at(tenant(1), start);
        assert!(!denied.allowed);
        assert!(denied.retry_after >= Duration::from_millis(999));
        assert!(denied.retry_after <= Duration::from_secs(1));

        let half = limiter.check_at(tenant(1), start + Duration::from_millis(500));
        assert!(!half.allowed);
        assert!(half.retry_after <= Duration::from_millis(500));
        assert!(
            !limiter
                .check_at(tenant(1), start + Duration::from_millis(900))
                .allowed
        );
        assert!(
            limiter
                .check_at(tenant(1), start + Duration::from_secs(1))
                .allowed
        );

        // Refill is capped at the burst size.
        let later = start + Duration::from_secs(3600);
        assert!(limiter.check_at(tenant(1), later).allowed);
        assert!(limiter.check_at(tenant(1), later).allowed);
        assert!(!limiter.check_at(tenant(1), later).allowed);
    }

    #[test]
    fn tenants_have_independent_buckets() {
        let limiter = RateLimiter::new(1, 1).expect("limiter");
        let now = Instant::now();
        assert!(limiter.check_at(tenant(1), now).allowed);
        assert!(!limiter.check_at(tenant(1), now).allowed);
        assert!(limiter.check_at(tenant(2), now).allowed);
    }
}
