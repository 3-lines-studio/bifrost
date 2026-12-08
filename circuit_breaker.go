package bifrost

import (
	"math"
	"sync"
	"time"
)

// BinomialBreakerConfig tunes a volume-agnostic one-sided binomial circuit breaker.
// The breaker opens when k failures in the most recent n calls have upper-tail
// probability P(Bin(n, FailureCeiling) >= k) <= 1 - Confidence.
type BinomialBreakerConfig struct {
	Window         int
	MinSamples     int
	FailureCeiling float64
	Confidence     float64
	ProbeInterval  time.Duration
}

func defaultBinomialBreakerConfig() BinomialBreakerConfig {
	return BinomialBreakerConfig{
		Window:         100,
		MinSamples:     5,
		FailureCeiling: 0.10,
		Confidence:     0.999,
		ProbeInterval:  5 * time.Second,
	}
}

type breakerState int

const (
	breakerClosed breakerState = iota
	breakerOpen
	breakerHalfOpen
)

// binomialUpperTail computes P(X >= k) for X ~ Bin(n, c) in log-space + recurrence.
func binomialUpperTail(n, k int, c float64) float64 {
	if k <= 0 {
		return 1.0
	}
	if k > n || c <= 0.0 {
		return 0.0
	}
	if c >= 1.0 {
		return 1.0
	}
	lnC := math.Log(c)
	ln1mC := math.Log(1.0 - c)
	lnComb := lnFactorial(n) - lnFactorial(k) - lnFactorial(n-k)
	term := math.Exp(lnComb + float64(k)*lnC + float64(n-k)*ln1mC)
	sum := term
	odds := c / (1.0 - c)
	for i := k; i < n; i++ {
		term *= (float64(n-i) / float64(i+1)) * odds
		sum += term
		if term < 1e-16*sum {
			break
		}
	}
	if sum > 1.0 {
		return 1.0
	}
	return sum
}

func lnFactorial(n int) float64 {
	acc := 0.0
	for i := 2; i <= n; i++ {
		acc += math.Log(float64(i))
	}
	return acc
}

type binomialBreaker struct {
	cfg           BinomialBreakerConfig
	mu            sync.Mutex
	ring          []bool
	cursor        int
	count         int
	failures      int
	state         breakerState
	openedAt      time.Time
	probeInFlight bool
	lastError     string
}

func newBinomialBreaker(cfg BinomialBreakerConfig) *binomialBreaker {
	if cfg.Window < 1 {
		cfg.Window = 100
	}
	if cfg.MinSamples < 1 {
		cfg.MinSamples = 5
	}
	if cfg.FailureCeiling <= 0 || cfg.FailureCeiling >= 1 {
		cfg.FailureCeiling = 0.10
	}
	if cfg.Confidence <= 0 || cfg.Confidence >= 1 {
		cfg.Confidence = 0.999
	}
	if cfg.ProbeInterval <= 0 {
		cfg.ProbeInterval = 5 * time.Second
	}
	return &binomialBreaker{
		cfg:  cfg,
		ring: make([]bool, cfg.Window),
	}
}

// Allow reports whether a request may execute. When open, returns (false, lastRootCause)
// so callers retain the real underlying error instead of masking it.
func (b *binomialBreaker) Allow(now time.Time) (bool, string) {
	b.mu.Lock()
	defer b.mu.Unlock()
	switch b.state {
	case breakerClosed:
		return true, ""
	case breakerOpen:
		if now.Sub(b.openedAt) >= b.cfg.ProbeInterval {
			b.state = breakerHalfOpen
			b.probeInFlight = true
			return true, ""
		}
		if b.lastError != "" {
			return false, b.lastError
		}
		return false, "renderer dependency unhealthy"
	case breakerHalfOpen:
		if !b.probeInFlight {
			b.probeInFlight = true
			return true, ""
		}
		if b.lastError != "" {
			return false, b.lastError
		}
		return false, "renderer probe in flight"
	default:
		return true, ""
	}
}

func (b *binomialBreaker) RecordSuccess() {
	b.mu.Lock()
	defer b.mu.Unlock()
	if b.state == breakerHalfOpen {
		b.state = breakerClosed
		b.probeInFlight = false
		b.openedAt = time.Time{}
		b.lastError = ""
		clear(b.ring)
		b.cursor = 0
		b.count = 0
		b.failures = 0
	}
	b.pushLocked(false)
}

func (b *binomialBreaker) RecordFailure(now time.Time, rootCause string) {
	b.mu.Lock()
	defer b.mu.Unlock()
	b.lastError = rootCause
	if b.state == breakerHalfOpen {
		b.state = breakerOpen
		b.probeInFlight = false
		b.openedAt = now
		return
	}
	b.pushLocked(true)
	if b.count >= b.cfg.MinSamples {
		p := binomialUpperTail(b.count, b.failures, b.cfg.FailureCeiling)
		if p <= 1.0-b.cfg.Confidence {
			b.state = breakerOpen
			b.openedAt = now
			b.probeInFlight = false
		}
	}
}

func (b *binomialBreaker) State() breakerState {
	b.mu.Lock()
	defer b.mu.Unlock()
	return b.state
}

func (b *binomialBreaker) pushLocked(failed bool) {
	win := len(b.ring)
	if b.count == win {
		if b.ring[b.cursor] {
			b.failures--
		}
	} else {
		b.count++
	}
	b.ring[b.cursor] = failed
	if failed {
		b.failures++
	}
	b.cursor = (b.cursor + 1) % win
}
