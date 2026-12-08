package bifrost

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"sync/atomic"
	"testing"
	"testing/fstest"

	"github.com/3-lines-studio/bifrost/internal/protocol"
)

type conformanceSpec struct {
	Name         string            `json:"name"`
	Description  string            `json:"description"`
	KnownFailure []string          `json:"known_failure"`
	Setup        conformanceSetup  `json:"setup"`
	Steps        []conformanceStep `json:"steps"`
}

type conformanceSetup struct {
	Kind         string             `json:"kind"`
	Pattern      string             `json:"pattern"`
	Navigation   bool               `json:"navigation"`
	CacheControl string             `json:"cache_control"`
	Renderer     string             `json:"renderer"`
	Head         string             `json:"head"`
	Body         string             `json:"body"`
	Loader       *conformanceLoader `json:"loader"`
	AssetPath    string             `json:"asset_path"`
	AssetBody    string             `json:"asset_body"`
	AssetHash    string             `json:"asset_hash"`
}

type conformanceLoader struct {
	Props      map[string]any    `json:"props"`
	EchoHeader string            `json:"echo_header"`
	Status     int               `json:"status"`
	Headers    map[string]string `json:"headers"`
	Error      string            `json:"error"`
	NotFound   bool              `json:"not_found"`
}

type conformanceStep struct {
	Request conformanceRequest `json:"request"`
	Expect  conformanceExpect  `json:"expect"`
}

type conformanceRequest struct {
	Method  string            `json:"method"`
	Path    string            `json:"path"`
	Headers map[string]string `json:"headers"`
}

type conformanceExpect struct {
	Status          int               `json:"status"`
	HeadersExact    map[string]string `json:"headers_exact"`
	HeadersContains map[string]string `json:"headers_contains"`
	HeadersAbsent   []string          `json:"headers_absent"`
	BodyContains    []string          `json:"body_contains"`
	BodyNotContains []string          `json:"body_not_contains"`
	BodyEmpty       *bool             `json:"body_empty"`
	LoaderCalls     *int              `json:"loader_calls"`
	RenderCalls     *int              `json:"render_calls"`
}

type conformanceRenderer struct {
	mode        string
	head        string
	body        string
	renderCalls *atomic.Int64
}

func (r *conformanceRenderer) Render(_ context.Context, _ renderRequest, sink renderSink) error {
	r.renderCalls.Add(1)
	switch r.mode {
	case "overloaded":
		return ErrRendererBusy
	case "error":
		return errors.New("super-secret-stacktrace")
	case "stream":
		if err := sink.Head([]byte(r.head)); err != nil {
			return err
		}
		mid := len(r.body) / 2
		if err := sink.Body([]byte(r.body[:mid])); err != nil {
			return err
		}
		return sink.Body([]byte(r.body[mid:]))
	default:
		if err := sink.Head([]byte(r.head)); err != nil {
			return err
		}
		return sink.Body([]byte(r.body))
	}
}

func (r *conformanceRenderer) Ready(context.Context) error { return nil }
func (r *conformanceRenderer) Close(context.Context) error { return nil }

func runConformanceSpecGo(t *testing.T, spec conformanceSpec) error {
	t.Helper()
	kind := spec.Setup.Kind
	if kind == "" {
		kind = "server"
	}
	pattern := spec.Setup.Pattern
	if pattern == "" {
		pattern = "/"
	}
	head := spec.Setup.Head
	if head == "" {
		head = "<title>Spec</title>"
	}
	body := spec.Setup.Body
	if body == "" {
		body = "<main>hello</main>"
	}
	rendererMode := spec.Setup.Renderer
	if rendererMode == "" {
		rendererMode = "buffered"
	}
	assetPath := spec.Setup.AssetPath
	if assetPath == "" {
		assetPath = "dist/app.js"
	}
	assetBody := spec.Setup.AssetBody
	if assetBody == "" {
		assetBody = "console.log('spec');"
	}

	var loaderCalls atomic.Int64
	var renderCalls atomic.Int64

	var route Route
	switch kind {
	case "server":
		var loader Loader
		if spec.Setup.Loader != nil {
			cfg := spec.Setup.Loader
			loader = func(req *http.Request) (any, error) {
				loaderCalls.Add(1)
				if cfg.Error != "" {
					return nil, errors.New(cfg.Error)
				}
				props := make(map[string]any, len(cfg.Props)+1)
				for k, v := range cfg.Props {
					props[k] = v
				}
				if cfg.EchoHeader != "" {
					props["header"] = Header(req, cfg.EchoHeader)
				}
				if cfg.Status != 0 || len(cfg.Headers) > 0 {
					hdr := make(http.Header)
					for k, v := range cfg.Headers {
						hdr.Add(k, v)
					}
					return PageData{
						Props:   props,
						Status:  cfg.Status,
						Headers: hdr,
					}, nil
				}
				return props, nil
			}
		}
		route = Server(pattern, "pages/spec.tsx", loader)
		if spec.Setup.Navigation {
			route = route.WithNavigation()
		}
		if spec.Setup.CacheControl != "" {
			route = route.WithCache(spec.Setup.CacheControl)
		}
	case "client":
		route = Client(pattern, "pages/spec.tsx")
	default:
		return fmt.Errorf("unsupported setup kind %q", kind)
	}

	app, err := newApp(Config{
		SourceRoot: t.TempDir(),
		Routes:     []Route{route},
	})
	if err != nil {
		return fmt.Errorf("newApp: %w", err)
	}

	files := fstest.MapFS{}
	clientRef := addFixtureFile(files, assetPath, assetBody)
	if spec.Setup.AssetHash != "" {
		clientRef.Hash = spec.Setup.AssetHash
	}
	serverRef := addFixtureFile(files, "ssr/spec.js", "export function render() {}")
	runtimeRef := addFixtureFile(files, "runtime/bifrost-renderer", "runtime")

	viewID := digestString("spec-view")
	builtView := protocol.BuiltView{
		ID:     viewID,
		Source: "pages/spec.tsx",
		Mode:   "hydrate",
		Client: protocol.AssetSet{Entry: clientRef},
		Server: &protocol.ServerAssets{Entry: serverRef},
	}
	if kind == "client" {
		builtView.Mode = "mount"
		builtView.Server = nil
	}

	wireManifest := protocol.Manifest{
		Schema:   protocol.Schema,
		SpecHash: app.specHash,
		BuildID:  digestString("conformance-build"),
		Toolchain: protocol.Toolchain{
			Bifrost:     "1.5.0",
			Bun:         "1-test",
			Vite:        "8.2.1",
			View:        "react",
			ViewVersion: "19.2.0",
		},
		Runtime:     &runtimeRef,
		ClientFiles: []protocol.FileRef{clientRef},
		Views:       []protocol.BuiltView{builtView},
		Routes: []protocol.BuiltRoute{
			{Pattern: pattern, Kind: kind, ViewID: viewID},
		},
	}
	manifest, err := validateManifest(files, app.spec, app.specHash, wireManifest)
	if err != nil {
		return fmt.Errorf("validateManifest: %w", err)
	}

	rend := &conformanceRenderer{
		mode:        rendererMode,
		head:        head,
		body:        body,
		renderCalls: &renderCalls,
	}
	state, err := compileRuntime(app, files, manifest, rend)
	if err != nil {
		return fmt.Errorf("compileRuntime: %w", err)
	}
	app.runtime = state
	handler := app.Handler()

	for stepIdx, step := range spec.Steps {
		method := step.Request.Method
		if method == "" {
			method = http.MethodGet
		}
		req := httptest.NewRequest(method, step.Request.Path, nil)
		for k, v := range step.Request.Headers {
			req.Header.Set(k, v)
		}
		rec := httptest.NewRecorder()
		handler.ServeHTTP(rec, req)

		if err := assertConformanceStep(stepIdx, step.Expect, rec, int(loaderCalls.Load()), int(renderCalls.Load())); err != nil {
			return err
		}
	}
	return nil
}

func assertConformanceStep(stepIdx int, expect conformanceExpect, rec *httptest.ResponseRecorder, loaderCalls, renderCalls int) error {
	if rec.Code != expect.Status {
		return fmt.Errorf("step %d: status = %d, want %d (body=%q)", stepIdx, rec.Code, expect.Status, rec.Body.String())
	}
	for k, want := range expect.HeadersExact {
		got := strings.Join(rec.Header().Values(k), ", ")
		if got != want {
			return fmt.Errorf("step %d: header %q = %q, want exact %q", stepIdx, k, got, want)
		}
	}
	for k, sub := range expect.HeadersContains {
		got := strings.Join(rec.Header().Values(k), ", ")
		if !strings.Contains(strings.ToLower(got), strings.ToLower(sub)) {
			return fmt.Errorf("step %d: header %q = %q does not contain %q", stepIdx, k, got, sub)
		}
	}
	for _, k := range expect.HeadersAbsent {
		if len(rec.Header().Values(k)) > 0 {
			return fmt.Errorf("step %d: header %q expected absent, got %v", stepIdx, k, rec.Header().Values(k))
		}
	}
	body := rec.Body.String()
	for _, sub := range expect.BodyContains {
		if !strings.Contains(body, sub) {
			return fmt.Errorf("step %d: body does not contain %q (body=%q)", stepIdx, sub, body)
		}
	}
	for _, sub := range expect.BodyNotContains {
		if strings.Contains(body, sub) {
			return fmt.Errorf("step %d: body unexpectedly contains %q", stepIdx, sub)
		}
	}
	if expect.BodyEmpty != nil {
		isEmpty := len(body) == 0
		if isEmpty != *expect.BodyEmpty {
			return fmt.Errorf("step %d: body_empty = %v, want %v (len=%d)", stepIdx, isEmpty, *expect.BodyEmpty, len(body))
		}
	}
	if expect.LoaderCalls != nil && loaderCalls != *expect.LoaderCalls {
		return fmt.Errorf("step %d: loader_calls = %d, want %d", stepIdx, loaderCalls, *expect.LoaderCalls)
	}
	if expect.RenderCalls != nil && renderCalls != *expect.RenderCalls {
		return fmt.Errorf("step %d: render_calls = %d, want %d", stepIdx, renderCalls, *expect.RenderCalls)
	}
	return nil
}

func TestConformanceSpecs(t *testing.T) {
	entries, err := filepath.Glob(filepath.Join("specs", "conformance", "*.json"))
	if err != nil {
		t.Fatal(err)
	}
	if len(entries) == 0 {
		t.Fatal("no conformance specs found under specs/conformance/*.json")
	}
	slices.Sort(entries)

	for _, file := range entries {
		data, err := os.ReadFile(file)
		if err != nil {
			t.Fatalf("read %s: %v", file, err)
		}
		var spec conformanceSpec
		dec := json.NewDecoder(bytes.NewReader(data))
		dec.DisallowUnknownFields()
		if err := dec.Decode(&spec); err != nil {
			t.Fatalf("parse %s (strict schema): %v", file, err)
		}
		if spec.Name == "" {
			t.Fatalf("%s: missing name", file)
		}

		t.Run(spec.Name, func(t *testing.T) {
			knownFail := slices.Contains(spec.KnownFailure, "go")
			runErr := runConformanceSpecGo(t, spec)
			if knownFail {
				if runErr == nil {
					t.Fatalf("STRICT RATCHET: spec %q is marked known_failure for \"go\" but now PASSES; remove \"go\" from known_failure in %s", spec.Name, file)
				}
				t.Logf("expected known_failure for go: %v", runErr)
				return
			}
			if runErr != nil {
				t.Fatal(runErr)
			}
		})
	}
}
