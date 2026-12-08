package bifrost

import (
	"context"
	"encoding/binary"
	"errors"
	"io"
	"net"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"runtime"
	"strings"
	"sync"
	"testing"
	"testing/fstest"
	"time"

	"github.com/3-lines-studio/bifrost/internal/protocol"
	"github.com/3-lines-studio/bifrost/internal/renderproc"
)

func TestGoPerRouteFairnessPreventsStarvation(t *testing.T) {
	app, err := newApp(Config{
		SourceRoot: t.TempDir(),
		Routes: []Route{
			Server("/slow", "pages/slow.tsx", nil).WithMaxConcurrency(1),
			Server("/fast", "pages/fast.tsx", nil),
		},
	})
	if err != nil {
		t.Fatal(err)
	}

	files := fstest.MapFS{}
	clientRef := addFixtureFile(files, "dist/app.js", "console.log('ok')")
	slowRef := addFixtureFile(files, "ssr/slow.js", "export function render() {}")
	fastRef := addFixtureFile(files, "ssr/fast.js", "export function render() {}")
	runtimeRef := addFixtureFile(files, "runtime/bifrost-renderer", "runtime")

	slowViewID := digestString("slow-view")
	fastViewID := digestString("fast-view")
	wireManifest := protocol.Manifest{
		Schema:   protocol.Schema,
		SpecHash: app.specHash,
		BuildID:  digestString("fairness-build"),
		Toolchain: protocol.Toolchain{
			Bifrost:     "1.5.0",
			Bun:         "1-test",
			Vite:        "8.2.1",
			View:        "react",
			ViewVersion: "19.2.0",
		},
		Runtime:     &runtimeRef,
		ClientFiles: []protocol.FileRef{clientRef},
		Views: []protocol.BuiltView{
			{ID: slowViewID, Source: "pages/slow.tsx", Mode: "hydrate", Client: protocol.AssetSet{Entry: clientRef}, Server: &protocol.ServerAssets{Entry: slowRef}},
			{ID: fastViewID, Source: "pages/fast.tsx", Mode: "hydrate", Client: protocol.AssetSet{Entry: clientRef}, Server: &protocol.ServerAssets{Entry: fastRef}},
		},
		Routes: []protocol.BuiltRoute{
			{Pattern: "/slow", Kind: "server", ViewID: slowViewID},
			{Pattern: "/fast", Kind: "server", ViewID: fastViewID},
		},
	}
	manifest, err := validateManifest(files, app.spec, app.specHash, wireManifest)
	if err != nil {
		t.Fatal(err)
	}

	rend := &fakeRenderer{render: func(_ context.Context, req renderRequest, sink renderSink) error {
		if strings.Contains(req.Entry, "slow") {
			time.Sleep(100 * time.Millisecond)
		}
		if err := sink.Head([]byte("<title>Fair</title>")); err != nil {
			return err
		}
		return sink.Body([]byte("<main>ok</main>"))
	}}
	state, err := compileRuntime(app, files, manifest, rend)
	if err != nil {
		t.Fatal(err)
	}
	app.runtime = state
	handler := app.Handler()

	var wg sync.WaitGroup
	var slow1Code int
	wg.Add(1)
	go func() {
		defer wg.Done()
		rec := httptest.NewRecorder()
		handler.ServeHTTP(rec, httptest.NewRequest(http.MethodGet, "/slow", nil))
		slow1Code = rec.Code
	}()

	time.Sleep(15 * time.Millisecond)

	// 2nd /slow request sheds load immediately with 503 Retry-After: 1
	recSlow2 := httptest.NewRecorder()
	handler.ServeHTTP(recSlow2, httptest.NewRequest(http.MethodGet, "/slow", nil))
	if recSlow2.Code != http.StatusServiceUnavailable {
		t.Fatalf("2nd /slow status = %d, want 503", recSlow2.Code)
	}
	if recSlow2.Header().Get("Retry-After") != "1" {
		t.Fatalf("expected Retry-After: 1, got %q", recSlow2.Header().Get("Retry-After"))
	}

	// /fast succeeds immediately despite /slow being saturated
	recFast := httptest.NewRecorder()
	handler.ServeHTTP(recFast, httptest.NewRequest(http.MethodGet, "/fast", nil))
	if recFast.Code != http.StatusOK {
		t.Fatalf("/fast status = %d, want 200", recFast.Code)
	}

	wg.Wait()
	if slow1Code != http.StatusOK {
		t.Fatalf("1st /slow status = %d, want 200", slow1Code)
	}
}

func TestGoOversizeFrameIsRemoteErrorNotUnavailable(t *testing.T) {
	sock := filepath.Join(t.TempDir(), "oversize.sock")
	ln, err := net.Listen("unix", sock)
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = ln.Close() }()

	go func() {
		for {
			conn, err := ln.Accept()
			if err != nil {
				return
			}
			go func(c net.Conn) {
				defer func() { _ = c.Close() }()
				for {
					var lenBuf [4]byte
					if _, err := io.ReadFull(c, lenBuf[:]); err != nil {
						return
					}
					n := binary.BigEndian.Uint32(lenBuf[:])
					if n == 0 {
						_, _ = c.Write([]byte{3, 0, 0, 0, 0})
						continue
					}
					req := make([]byte, n)
					if _, err := io.ReadFull(c, req); err != nil {
						return
					}
					if strings.Contains(string(req), "oversize") {
						var hdr [5]byte
						hdr[0] = 2
						binary.BigEndian.PutUint32(hdr[1:], 20<<20)
						_, _ = c.Write(hdr[:])
						return
					}
					writeFrame := func(kind byte, data []byte) {
						var hdr [5]byte
						hdr[0] = kind
						binary.BigEndian.PutUint32(hdr[1:], uint32(len(data)))
						_, _ = c.Write(hdr[:])
						if len(data) > 0 {
							_, _ = c.Write(data)
						}
					}
					writeFrame(1, []byte("<title>OK</title>"))
					writeFrame(2, []byte("<main>ok</main>"))
					writeFrame(3, nil)
				}
			}(conn)
		}
	}()

	proc, err := renderproc.Attach(sock)
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = proc.Close(context.Background()) }()

	err = proc.Render(context.Background(), "ssr/oversize.js", []byte(`{}`), noopRenderSink{})
	var remoteErr *renderproc.RemoteError
	var unavailErr *renderproc.UnavailableError
	if !errors.As(err, &remoteErr) {
		t.Fatalf("expected *renderproc.RemoteError for oversize frame, got %T (%v)", err, err)
	}
	if errors.As(err, &unavailErr) {
		t.Fatalf("oversize frame must NOT be *renderproc.UnavailableError (would kill Bun worker)")
	}

	// Worker process remains usable for subsequent healthy renders
	if err := proc.Render(context.Background(), "ssr/good.js", []byte(`{}`), noopRenderSink{}); err != nil {
		t.Fatalf("subsequent healthy render failed: %v", err)
	}
}

func TestGoLinuxRSSWatchdogReadsCurrentProcess(t *testing.T) {
	if runtime.GOOS != "linux" {
		t.Skip("linux-only /proc/<pid>/statm test")
	}
	rss, ok := processRSSBytes(os.Getpid())
	if !ok || rss <= 1<<20 {
		t.Fatalf("expected Linux RSS > 1 MiB, got rss=%d ok=%v", rss, ok)
	}
	t.Logf("Go current process RSS: %.2f MiB", float64(rss)/(1024*1024))
}
