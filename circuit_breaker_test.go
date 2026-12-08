package bifrost

import (
	"testing"
	"time"
)

func TestBinomialUpperTailMatchesReferenceThresholds(t *testing.T) {
	alpha := 1.0 - 0.999
	if p := binomialUpperTail(10, 5, 0.10); p <= alpha {
		t.Fatalf("5/10 should stay closed: p=%g <= %g", p, alpha)
	}
	if p := binomialUpperTail(10, 6, 0.10); p > alpha {
		t.Fatalf("6/10 should open: p=%g > %g", p, alpha)
	}
	if p := binomialUpperTail(1000, 130, 0.10); p <= alpha {
		t.Fatalf("130/1000 should stay closed: p=%g <= %g", p, alpha)
	}
	if p := binomialUpperTail(1000, 131, 0.10); p > alpha {
		t.Fatalf("131/1000 should open: p=%g > %g", p, alpha)
	}
}

func TestBinomialBreakerPreservesRootCauseAndProbes(t *testing.T) {
	now := time.Now()
	br := newBinomialBreaker(BinomialBreakerConfig{
		Window:         10,
		MinSamples:     5,
		FailureCeiling: 0.10,
		Confidence:     0.999,
		ProbeInterval:  50 * time.Millisecond,
	})
	for range 5 {
		br.RecordSuccess()
	}
	for range 5 {
		br.RecordFailure(now, "dial unix: connection refused")
	}
	if br.State() != breakerClosed {
		t.Fatalf("expected closed at 5/10, got %v", br.State())
	}
	br.RecordFailure(now, "eof reading frame header")
	if br.State() != breakerOpen {
		t.Fatalf("expected open at 6/10, got %v", br.State())
	}

	ok, cause := br.Allow(now.Add(10 * time.Millisecond))
	if ok {
		t.Fatal("expected open breaker to reject")
	}
	if cause != "eof reading frame header" {
		t.Fatalf("expected preserved root cause, got %q", cause)
	}

	// After probe interval, exactly one probe is allowed
	ok1, _ := br.Allow(now.Add(60 * time.Millisecond))
	if !ok1 {
		t.Fatal("expected single half-open probe to be allowed")
	}
	ok2, _ := br.Allow(now.Add(60 * time.Millisecond))
	if ok2 {
		t.Fatal("expected second concurrent probe to be rejected")
	}

	br.RecordSuccess()
	if br.State() != breakerClosed {
		t.Fatalf("expected closed after probe success, got %v", br.State())
	}
}
