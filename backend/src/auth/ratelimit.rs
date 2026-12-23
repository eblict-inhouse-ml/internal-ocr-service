//! Per-machine-client request rate limits (design D14): in-process `governor`
//! buckets, so with N replicas the effective ceiling is N times the limit.

use std::{num::NonZeroU32, sync::Arc};

use dashmap::DashMap;
use governor::{
    clock::{Clock as _, DefaultClock},
    DefaultDirectRateLimiter, Quota, RateLimiter,
};
use uuid::Uuid;

#[derive(Default)]
pub struct ClientLimiters {
    buckets: DashMap<Uuid, (u32, Arc<DefaultDirectRateLimiter>)>,
}

impl ClientLimiters {
    /// Takes one request from `client`'s budget of `per_minute`. A changed
    /// limit starts a fresh bucket. On refusal: seconds until a retry can succeed.
    pub fn check(&self, client: Uuid, per_minute: u32) -> Result<(), u64> {
        let per_minute = per_minute.max(1);
        let limiter = {
            let mut entry = self
                .buckets
                .entry(client)
                .or_insert_with(|| (per_minute, bucket(per_minute)));
            if entry.0 != per_minute {
                *entry = (per_minute, bucket(per_minute));
            }
            entry.1.clone()
        };
        limiter.check().map_err(|not_until| {
            not_until
                .wait_time_from(DefaultClock::default().now())
                .as_secs()
                .saturating_add(1)
        })
    }
}

fn bucket(per_minute: u32) -> Arc<DefaultDirectRateLimiter> {
    let n = NonZeroU32::new(per_minute).unwrap_or(NonZeroU32::MIN);
    Arc::new(RateLimiter::direct(Quota::per_minute(n)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn burst_then_refusal_with_retry_after() {
        let limits = ClientLimiters::default();
        let id = Uuid::now_v7();
        for _ in 0..3 {
            assert!(limits.check(id, 3).is_ok());
        }
        let wait = limits.check(id, 3).unwrap_err();
        assert!((1..=21).contains(&wait), "{wait}");
        // Other clients are independent; a new limit resets the bucket.
        assert!(limits.check(Uuid::now_v7(), 3).is_ok());
        assert!(limits.check(id, 10).is_ok());
    }
}
