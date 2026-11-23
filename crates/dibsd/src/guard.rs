//! How many connections the server accepts and how fast one connection may talk.

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::{Arc, Mutex};
use std::time::Instant;

/// Admits connections up to a total and a per-address cap (0 = no cap). A [`Permit`] frees its place when dropped.
pub struct Admission {
    max: usize,
    max_per_ip: usize,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    total: usize,
    per_ip: HashMap<IpAddr, usize>,
}

pub struct Permit {
    gate: Arc<Admission>,
    ip: IpAddr,
}

/// Why a connection was not admitted.
#[derive(Debug, PartialEq, Eq)]
pub enum Refused {
    Total,
    PerAddress,
}

impl Admission {
    pub fn new(max: usize, max_per_ip: usize) -> Arc<Self> {
        Arc::new(Admission {
            max,
            max_per_ip,
            state: Mutex::default(),
        })
    }

    pub fn admit(self: &Arc<Self>, ip: IpAddr) -> Result<Permit, Refused> {
        let mut s = self.state.lock().unwrap();
        if self.max > 0 && s.total >= self.max {
            return Err(Refused::Total);
        }
        let n = s.per_ip.get(&ip).copied().unwrap_or(0);
        if self.max_per_ip > 0 && n >= self.max_per_ip {
            return Err(Refused::PerAddress);
        }
        s.total += 1;
        s.per_ip.insert(ip, n + 1);
        Ok(Permit {
            gate: self.clone(),
            ip,
        })
    }
}

impl Drop for Permit {
    fn drop(&mut self) {
        let mut s = self.gate.state.lock().unwrap();
        s.total -= 1;
        if let Some(n) = s.per_ip.get_mut(&self.ip) {
            *n -= 1;
            if *n == 0 {
                s.per_ip.remove(&self.ip);
            }
        }
    }
}

/// A token bucket for one connection: `rate` requests per second, with room for `burst` at once.
pub struct Bucket {
    rate: f64,
    burst: f64,
    tokens: f64,
    at: Instant,
}

impl Bucket {
    /// `rate` 0 = unlimited. `burst` 0 = one second's worth.
    pub fn new(rate: u64, burst: u64) -> Self {
        let burst = if burst == 0 { rate } else { burst }.max(1) as f64;
        Bucket {
            rate: rate as f64,
            burst,
            tokens: burst,
            at: Instant::now(),
        }
    }

    /// Take one request's worth, or say in how many milliseconds there will be one.
    pub fn take(&mut self) -> Result<(), u64> {
        self.take_at(Instant::now())
    }

    fn take_at(&mut self, now: Instant) -> Result<(), u64> {
        if self.rate <= 0.0 {
            return Ok(());
        }
        let dt = now.saturating_duration_since(self.at).as_secs_f64();
        self.at = now;
        self.tokens = (self.tokens + dt * self.rate).min(self.burst);
        if self.tokens >= 1.0 {
            self.tokens -= 1.0;
            Ok(())
        } else {
            Err((((1.0 - self.tokens) / self.rate) * 1000.0).ceil() as u64)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn ip(n: u8) -> IpAddr {
        IpAddr::from([10, 0, 0, n])
    }

    #[test]
    fn the_total_and_the_per_address_caps_hold_and_a_dropped_permit_frees_its_place() {
        let g = Admission::new(3, 2);
        let a = g.admit(ip(1)).unwrap();
        let _b = g.admit(ip(1)).unwrap();
        assert_eq!(g.admit(ip(1)).err(), Some(Refused::PerAddress));
        let _c = g.admit(ip(2)).unwrap();
        assert_eq!(g.admit(ip(3)).err(), Some(Refused::Total));
        drop(a);
        let _d = g.admit(ip(3)).unwrap();
        assert_eq!(g.admit(ip(3)).err(), Some(Refused::Total));
    }

    #[test]
    fn zero_means_no_cap() {
        let g = Admission::new(0, 0);
        let held: Vec<_> = (0..1000).map(|_| g.admit(ip(1)).unwrap()).collect();
        assert_eq!(held.len(), 1000);
    }

    #[test]
    fn a_bucket_allows_a_burst_then_the_rate_and_says_when_to_retry() {
        let mut b = Bucket::new(10, 5);
        let t0 = b.at;
        for _ in 0..5 {
            assert_eq!(b.take_at(t0), Ok(()));
        }
        assert_eq!(b.take_at(t0), Err(100), "one token every 100 ms");
        assert_eq!(b.take_at(t0 + Duration::from_millis(50)), Err(50));
        assert_eq!(b.take_at(t0 + Duration::from_millis(100)), Ok(()));
        // A long pause refills only up to the burst.
        let later = t0 + Duration::from_secs(60);
        for _ in 0..5 {
            assert_eq!(b.take_at(later), Ok(()));
        }
        assert!(b.take_at(later).is_err());
    }

    #[test]
    fn a_rate_of_zero_never_limits_and_a_missing_burst_is_one_second() {
        let mut b = Bucket::new(0, 0);
        for _ in 0..10_000 {
            assert_eq!(b.take(), Ok(()));
        }
        let mut b = Bucket::new(3, 0);
        let t0 = b.at;
        for _ in 0..3 {
            assert_eq!(b.take_at(t0), Ok(()));
        }
        assert!(b.take_at(t0).is_err());
    }
}
