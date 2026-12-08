package bifrost

import (
	"context"
	"encoding/json"
	"errors"
	"net/http"
	"net/http/httptest"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	"github.com/3-lines-studio/bifrost/internal/renderproc"
)

type slowFakeProcess struct {
	delay time.Duration
}

func (p *slowFakeProcess) Render(ctx context.Context, _ string, _ json.RawMessage, sink renderproc.Sink) error {
	select {
	case <-time.After(p.delay):
	case <-ctx.Done():
		return ctx.Err()
	}
	if err := sink.Head([]byte("<title>OK</title>")); err != nil {
		return err
	}
	return sink.Body([]byte("<main>ok</main>"))
}

func (p *slowFakeProcess) Healthy(context.Context) error { return nil }
func (p *slowFakeProcess) Recover()                      {}
func (p *slowFakeProcess) Close(context.Context) error   { return nil }

type noopRenderSink struct{}

func (noopRenderSink) Head([]byte) error { return nil }
func (noopRenderSink) Body([]byte) error { return nil }

func TestProductionRendererPressureExceedsOneUnderBurst(t *testing.T) {
	worker := &rendererWorker{process: &slowFakeProcess{delay: 100 * time.Millisecond}}
	idle := make(chan *rendererWorker, 1)
	idle <- worker
	r := &productionRenderer{
		admission: make(chan struct{}, 1),
		idle:      idle,
		workers:   []*rendererWorker{worker},
		queueWait: 15 * time.Millisecond,
		pressure:  newPressureTracker(1),
	}

	var wg sync.WaitGroup
	var okCount, busyCount int
	var mu sync.Mutex
	for range 6 {
		wg.Add(1)
		go func() {
			defer wg.Done()
			err := r.Render(context.Background(), renderRequest{Pattern: "/", Entry: "ssr/app.js"}, noopRenderSink{})
			mu.Lock()
			defer mu.Unlock()
			if err == nil {
				okCount++
			} else if errors.Is(err, ErrRendererBusy) {
				busyCount++
			}
		}()
	}

	time.Sleep(45 * time.Millisecond)
	peak := r.Pressure()
	t.Logf("Go burst pressure peak: pressure=%.2f (busy=%d/%d, arrivals=%d, admissions=%d, rejected=%d)",
		peak.Pressure, peak.BusySlots, peak.Capacity, peak.Arrivals, peak.Admissions, peak.Rejected)
	if peak.Capacity != 1 || peak.BusySlots != 1 {
		t.Fatalf("expected busy=1/1, got %+v", peak)
	}
	if peak.Pressure <= 2.0 {
		t.Fatalf("expected Little's Law pressure > 2.0 under 6x burst, got %+v", peak)
	}

	wg.Wait()
	if okCount != 1 || busyCount != 5 {
		t.Fatalf("expected ok=1 busy=5, got ok=%d busy=%d", okCount, busyCount)
	}
	if drained := r.Pressure(); drained.BusySlots != 0 {
		t.Fatalf("expected busy=0 after drain, got %+v", drained)
	}
}

func TestReadyEndpointEmitsPressureHeader(t *testing.T) {
	app, state := runtimeFixture(t, &conformanceRenderer{mode: "buffered", head: "<title>t</title>", body: "<main>b</main>", renderCalls: new(atomic.Int64)})
	app.runtime = state
	req := httptest.NewRequest(http.MethodGet, "/_bifrost/ready", nil)
	rec := httptest.NewRecorder()
	app.Handler().ServeHTTP(rec, req)
	if rec.Code != http.StatusNoContent {
		t.Fatalf("status = %d, want 204", rec.Code)
	}
	if rec.Header().Get("X-Bifrost-Pressure") == "" {
		t.Fatalf("missing X-Bifrost-Pressure header on /_bifrost/ready")
	}
}
