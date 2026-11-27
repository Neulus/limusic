//! Per-client token bucket for POSTs: `per_hour` burst, refilled continuously at `per_hour`/hour.

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::Mutex;
use std::time::{Duration, Instant};

const PRUNE_EVERY: Duration = Duration::from_secs(600);

pub struct RateLimiter {
    /// 0 disables limiting.
    per_hour: u32,
    inner: Mutex<Inner>,
}

struct Inner {
    buckets: HashMap<IpAddr, Bucket>,
    last_prune: Instant,
}

struct Bucket {
    tokens: f64,
    last: Instant,
}

impl RateLimiter {
    pub fn new(per_hour: u32) -> Self {
        RateLimiter {
            per_hour,
            inner: Mutex::new(Inner { buckets: HashMap::new(), last_prune: Instant::now() }),
        }
    }

    /// Takes one token for `ip`. `Err(wait)` = limited; `wait` is when the next token is due.
    pub fn check(&self, ip: IpAddr) -> Result<(), Duration> {
        self.check_at(ip, Instant::now())
    }

    pub fn check_at(&self, ip: IpAddr, now: Instant) -> Result<(), Duration> {
        if self.per_hour == 0 {
            return Ok(());
        }
        let cap = f64::from(self.per_hour);
        let rate = cap / 3600.0; // tokens per second
        let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());

        if now.saturating_duration_since(inner.last_prune) >= PRUNE_EVERY {
            // A bucket that has refilled to capacity is indistinguishable from a fresh one.
            inner.buckets.retain(|_, b| {
                b.tokens + now.saturating_duration_since(b.last).as_secs_f64() * rate < cap
            });
            inner.last_prune = now;
        }

        let bucket =
            inner.buckets.entry(bucket_key(ip)).or_insert(Bucket { tokens: cap, last: now });
        let elapsed = now.saturating_duration_since(bucket.last).as_secs_f64();
        bucket.tokens = (bucket.tokens + elapsed * rate).min(cap);
        bucket.last = now;
        if bucket.tokens >= 1.0 {
            bucket.tokens -= 1.0;
            Ok(())
        } else {
            Err(Duration::from_secs_f64((1.0 - bucket.tokens) / rate))
        }
    }
}

/// IPv4 (and v4-mapped v6) addresses count individually; native IPv6 is grouped per /64, since a
/// single subscriber usually controls a whole /64.
fn bucket_key(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V4(_) => ip,
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => IpAddr::V4(v4),
            None => {
                let s = v6.segments();
                IpAddr::V6(std::net::Ipv6Addr::new(s[0], s[1], s[2], s[3], 0, 0, 0, 0))
            }
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn burst_then_refill() {
        let rl = RateLimiter::new(3);
        let ip: IpAddr = "203.0.113.7".parse().unwrap();
        let t0 = Instant::now();
        for _ in 0..3 {
            assert!(rl.check_at(ip, t0).is_ok());
        }
        let wait = rl.check_at(ip, t0).unwrap_err();
        assert_eq!(wait.as_secs_f64().round() as u64, 1200);
        // Another client is unaffected.
        assert!(rl.check_at("203.0.113.8".parse().unwrap(), t0).is_ok());
        // One token back after 20 minutes (3/hour).
        assert!(rl.check_at(ip, t0 + Duration::from_secs(1199)).is_err());
        assert!(rl.check_at(ip, t0 + Duration::from_secs(2400)).is_ok());
    }

    #[test]
    fn ipv6_grouped_per_64() {
        let rl = RateLimiter::new(1);
        let t0 = Instant::now();
        assert!(rl.check_at("2001:db8:1:2::1".parse().unwrap(), t0).is_ok());
        assert!(rl.check_at("2001:db8:1:2:ffff::9".parse().unwrap(), t0).is_err());
        assert!(rl.check_at("2001:db8:1:3::1".parse().unwrap(), t0).is_ok());
        assert!(rl.check_at("::ffff:198.51.100.1".parse().unwrap(), t0).is_ok());
        assert!(rl.check_at("198.51.100.1".parse().unwrap(), t0).is_err());
    }

    #[test]
    fn zero_disables() {
        let rl = RateLimiter::new(0);
        let ip: IpAddr = "203.0.113.7".parse().unwrap();
        for _ in 0..1000 {
            assert!(rl.check(ip).is_ok());
        }
    }
}
