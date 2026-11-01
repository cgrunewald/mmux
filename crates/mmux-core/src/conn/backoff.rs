//! Reconnect backoff (§7): exponential 0.25 s → 10 s, ±20 % jitter so hosts
//! behind one VPN don't reconnect in lockstep (F12).

use std::time::Duration;

#[derive(Debug, Clone)]
pub struct Backoff {
    pub min: Duration,
    pub max: Duration,
    /// Fraction of each delay randomised (0.2 = ±20 %).
    pub jitter: f64,
    next: Duration,
    pub attempts: u32,
    rng: u64,
}

impl Default for Backoff {
    fn default() -> Self { Self::new(Duration::from_millis(250), Duration::from_secs(10)) }
}

fn seed() -> u64 {
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(1);
    let x = &t as *const u64 as u64;
    (t ^ x.rotate_left(17) ^ u64::from(std::process::id()).rotate_left(41)) | 1
}

impl Backoff {
    pub fn new(min: Duration, max: Duration) -> Self { Self { min, max, jitter: 0.2, next: min, attempts: 0, rng: seed() } }

    /// Same, without jitter (deterministic tests).
    pub fn exact(mut self) -> Self {
        self.jitter = 0.0;
        self
    }

    fn rand_unit(&mut self) -> f64 {
        // xorshift64*
        self.rng ^= self.rng >> 12;
        self.rng ^= self.rng << 25;
        self.rng ^= self.rng >> 27;
        (self.rng.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 11) as f64 / (1u64 << 53) as f64
    }

    /// Delay before the next attempt: min, 2·min, 4·min, … capped at max,
    /// each scaled by a random factor in [1 − jitter, 1 + jitter].
    pub fn next_delay(&mut self) -> Duration {
        let d = self.next;
        self.next = (self.next * 2).min(self.max);
        self.attempts += 1;
        if self.jitter > 0.0 {
            let f = 1.0 + self.jitter * (2.0 * self.rand_unit() - 1.0);
            d.mul_f64(f)
        } else {
            d
        }
    }

    pub fn reset(&mut self) {
        self.next = self.min;
        self.attempts = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spec_sequence() {
        let mut b = Backoff::default().exact();
        let got: Vec<u64> = (0..9).map(|_| b.next_delay().as_millis() as u64).collect();
        assert_eq!(got, [250, 500, 1000, 2000, 4000, 8000, 10000, 10000, 10000]);
        assert_eq!(b.attempts, 9);
        b.reset();
        assert_eq!(b.next_delay(), Duration::from_millis(250));
    }

    #[test]
    fn custom_and_cap() {
        let mut b = Backoff::new(Duration::from_millis(3), Duration::from_millis(10)).exact();
        let got: Vec<u64> = (0..4).map(|_| b.next_delay().as_millis() as u64).collect();
        assert_eq!(got, [3, 6, 10, 10]);
    }

    /// F12: delays are spread ±20 % around the nominal value.
    #[test]
    fn jitter_bounds_and_spread() {
        let mut seen = std::collections::HashSet::new();
        for _ in 0..200 {
            let mut b = Backoff::default();
            for nominal in [250u64, 500, 1000, 2000] {
                let d = b.next_delay().as_micros() as f64 / 1000.0;
                assert!(d >= nominal as f64 * 0.8 - 0.01 && d <= nominal as f64 * 1.2 + 0.01, "{d} vs {nominal}");
                if nominal == 250 {
                    seen.insert(d as u64);
                }
            }
        }
        assert!(seen.len() > 20, "no spread: {seen:?}");
    }
}
