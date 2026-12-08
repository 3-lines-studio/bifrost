//! Volume-agnostic circuit breaker backed by an exact one-sided binomial test.
//!
//! Instead of a fixed error count per time window (which is too sensitive at high
//! RPS and too blunt at low RPS), the breaker opens when observing `k` failures in
//! the most recent `n` outcomes would be statistically improbable (`p <= 1 - confidence`)
//! if the worker's true failure rate were at or below `failure_ceiling`:
//!
//! ```text
//! sum_{i=k..=n} C(n, i) * c^i * (1 - c)^(n - i) <= 1 - confidence
//! ```
//!
//! For example, with `failure_ceiling = 0.10` and `confidence = 0.999`, the breaker
//! opens at `6` failures in `10` requests and at `131` failures in `1,000` requests.

use std::sync::Mutex;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BreakerState {
    Closed,
    Open,
    HalfOpen,
}

#[derive(Debug, Clone, Copy)]
pub struct BinomialBreakerConfig {
    /// Sliding ring-buffer size of recent requests (`n`).
    pub window: usize,
    /// Minimum observed samples before evaluating the binomial test.
    pub min_samples: usize,
    /// Healthy failure-rate ceiling `c` in `(0, 1)`.
    pub failure_ceiling: f64,
    /// Statistical confidence `gamma` in `(0, 1)` (e.g. `0.999`).
    pub confidence: f64,
    /// Cooldown before an open breaker admits a single probe request.
    pub probe_interval: Duration,
}

impl Default for BinomialBreakerConfig {
    fn default() -> Self {
        Self {
            window: 100,
            min_samples: 5,
            failure_ceiling: 0.10,
            confidence: 0.999,
            probe_interval: Duration::from_secs(5),
        }
    }
}

/// Computes the exact upper-tail binomial probability `P(X >= k)` for `X ~ Bin(n, c)`
/// using log-space starting term + exact multiplicative recurrence (overflow-safe
/// for large `n` such as `n = 1000` with zero external dependencies).
pub fn binomial_upper_tail(n: usize, k: usize, c: f64) -> f64 {
    if k == 0 {
        return 1.0;
    }
    if k > n || c <= 0.0 {
        return 0.0;
    }
    if c >= 1.0 {
        return 1.0;
    }
    let ln_c = c.ln();
    let ln_1mc = (1.0 - c).ln();
    let ln_comb = ln_factorial(n) - ln_factorial(k) - ln_factorial(n - k);
    let mut term = (ln_comb + (k as f64) * ln_c + ((n - k) as f64) * ln_1mc).exp();
    let mut sum = term;
    let odds = c / (1.0 - c);
    for i in k..n {
        term *= ((n - i) as f64 / (i + 1) as f64) * odds;
        sum += term;
        if term < 1e-16 * sum {
            break;
        }
    }
    sum.min(1.0)
}

fn ln_factorial(n: usize) -> f64 {
    let mut acc = 0.0f64;
    for i in 2..=n {
        acc += (i as f64).ln();
    }
    acc
}

struct Inner {
    ring: Vec<bool>,
    cursor: usize,
    count: usize,
    failures: usize,
    state: BreakerState,
    opened_at: Option<Instant>,
    probe_in_flight: bool,
    last_error: Option<String>,
}

pub struct BinomialBreaker {
    cfg: BinomialBreakerConfig,
    inner: Mutex<Inner>,
}

impl BinomialBreaker {
    pub fn new(cfg: BinomialBreakerConfig) -> Self {
        let window = cfg.window.max(1);
        Self {
            cfg: BinomialBreakerConfig { window, ..cfg },
            inner: Mutex::new(Inner {
                ring: vec![false; window],
                cursor: 0,
                count: 0,
                failures: 0,
                state: BreakerState::Closed,
                opened_at: None,
                probe_in_flight: false,
                last_error: None,
            }),
        }
    }

    /// Checks whether a request may proceed. If the circuit is `Open`, returns
    /// `Err(last_root_cause)` so callers never lose the underlying failure reason.
    pub fn allow(&self) -> Result<bool, String> {
        let mut g = self.inner.lock().unwrap();
        match g.state {
            BreakerState::Closed => Ok(false),
            BreakerState::Open => {
                let elapsed = g
                    .opened_at
                    .map(|t| t.elapsed())
                    .unwrap_or(self.cfg.probe_interval);
                if elapsed >= self.cfg.probe_interval {
                    g.state = BreakerState::HalfOpen;
                    g.probe_in_flight = true;
                    Ok(true) // this caller is the single half-open probe
                } else {
                    Err(g
                        .last_error
                        .clone()
                        .unwrap_or_else(|| "renderer dependency unhealthy".to_string()))
                }
            }
            BreakerState::HalfOpen => {
                if !g.probe_in_flight {
                    g.probe_in_flight = true;
                    Ok(true)
                } else {
                    Err(g
                        .last_error
                        .clone()
                        .unwrap_or_else(|| "renderer probe in flight".to_string()))
                }
            }
        }
    }

    pub fn record_success(&self) {
        let mut g = self.inner.lock().unwrap();
        if g.state == BreakerState::HalfOpen {
            g.state = BreakerState::Closed;
            g.probe_in_flight = false;
            g.opened_at = None;
            g.last_error = None;
            g.ring.fill(false);
            g.cursor = 0;
            g.count = 0;
            g.failures = 0;
        }
        Self::push_outcome(&mut g, false);
    }

    pub fn record_failure(&self, root_cause: impl Into<String>) {
        let mut g = self.inner.lock().unwrap();
        let cause = root_cause.into();
        g.last_error = Some(cause);
        if g.state == BreakerState::HalfOpen {
            g.state = BreakerState::Open;
            g.probe_in_flight = false;
            g.opened_at = Some(Instant::now());
            return;
        }
        Self::push_outcome(&mut g, true);
        if g.count >= self.cfg.min_samples {
            let p = binomial_upper_tail(g.count, g.failures, self.cfg.failure_ceiling);
            if p <= 1.0 - self.cfg.confidence {
                g.state = BreakerState::Open;
                g.opened_at = Some(Instant::now());
                g.probe_in_flight = false;
            }
        }
    }

    pub fn state(&self) -> BreakerState {
        self.inner.lock().unwrap().state
    }

    fn push_outcome(g: &mut Inner, failed: bool) {
        let win = g.ring.len();
        if g.count == win {
            if g.ring[g.cursor] {
                g.failures = g.failures.saturating_sub(1);
            }
        } else {
            g.count += 1;
        }
        g.ring[g.cursor] = failed;
        if failed {
            g.failures += 1;
        }
        g.cursor = (g.cursor + 1) % win;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn binomial_thresholds_match_shopify_reference_points() {
        // c = 0.10, confidence = 0.999 (alpha = 0.001):
        // 5/10 stays closed, 6/10 opens; 130/1000 stays closed, 131/1000 opens.
        let alpha = 1.0 - 0.999;
        assert!(binomial_upper_tail(10, 5, 0.10) > alpha);
        assert!(binomial_upper_tail(10, 6, 0.10) <= alpha);
        assert!(binomial_upper_tail(1000, 130, 0.10) > alpha);
        assert!(binomial_upper_tail(1000, 131, 0.10) <= alpha);
    }

    #[test]
    fn breaker_opens_preserves_root_cause_and_recovers_on_probe() {
        let br = BinomialBreaker::new(BinomialBreakerConfig {
            window: 10,
            min_samples: 5,
            failure_ceiling: 0.10,
            confidence: 0.999,
            probe_interval: Duration::from_millis(20),
        });
        for _ in 0..5 {
            br.record_success();
        }
        for _ in 0..5 {
            br.record_failure("connection refused");
        }
        // 5 failures in 10 requests -> p = 0.001635 > 0.001 -> stays Closed
        assert_eq!(br.state(), BreakerState::Closed);
        // 6th failure replaces oldest success -> 6/10 -> p = 0.000147 <= 0.001 -> Opens
        br.record_failure("broken pipe on worker 0");
        assert_eq!(br.state(), BreakerState::Open);

        // Open breaker preserves the real root cause error
        let err = br.allow().unwrap_err();
        assert!(err.contains("broken pipe on worker 0"), "err={err}");

        // After probe_interval, exactly ONE probe is admitted
        std::thread::sleep(Duration::from_millis(25));
        assert!(br.allow().unwrap());
        assert!(br.allow().is_err(), "concurrent second probe must be rejected");

        // Probe succeeds -> circuit closes cleanly
        br.record_success();
        assert_eq!(br.state(), BreakerState::Closed);
        assert!(br.allow().is_ok());
    }
}
