package bifrost

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"io/fs"
	"log/slog"
	"maps"
	"mime"
	"net/http"
	"net/http/httputil"
	"net/url"
	"os"
	"path"
	"path/filepath"
	"slices"
	"strconv"
	"strings"
	"sync"
	"time"

	"github.com/3-lines-studio/bifrost/internal/dochtml"
	"github.com/3-lines-studio/bifrost/internal/protocol"
	viewlayer "github.com/3-lines-studio/bifrost/internal/view"
)

type renderRequest struct {
	Pattern  string
	Entry    string
	Props    json.RawMessage
	HeadOnly bool
}

type renderSink interface {
	Head([]byte) error
	Body([]byte) error
}

type pageRenderSink interface {
	renderSink
	finish() error
	committed() bool
}

type renderer interface {
	Render(context.Context, renderRequest, renderSink) error
	Close(context.Context) error
}

type runtimeState struct {
	assets         fs.FS
	manifest       *compiledManifest
	renderer       renderer
	handlers       map[string]http.Handler
	serverPatterns map[string]struct{}
	files          map[string]protocol.FileRef
	public         map[string]protocol.FileRef
	encodings      map[string]map[string]protocol.FileRef
	devProxy       http.Handler
}

func newDevelopmentProxy(port int) http.Handler {
	target := &url.URL{Scheme: "http", Host: "127.0.0.1:" + strconv.Itoa(port)}
	proxy := httputil.NewSingleHostReverseProxy(target)
	proxy.FlushInterval = -1
	return proxy
}

func compileRuntime(app *App, assets fs.FS, manifest *compiledManifest, render renderer) (*runtimeState, error) {
	if app == nil || manifest == nil {
		return nil, errors.New("bifrost: incomplete runtime input")
	}
	state := &runtimeState{
		assets:         assets,
		manifest:       manifest,
		renderer:       render,
		handlers:       make(map[string]http.Handler, len(app.routes)),
		serverPatterns: make(map[string]struct{}),
		files:          make(map[string]protocol.FileRef),
		public:         manifest.public,
		encodings:      manifest.encodings,
	}
	maps.Copy(state.files, manifest.clientFiles)
	for _, route := range manifest.routes {
		for _, document := range route.Documents {
			state.files[document.File.Path] = document.File
		}
	}

	declarations := make(map[string]Route, len(app.routes))
	for _, route := range app.routes {
		declarations[route.pattern] = route
	}
	devDir := os.Getenv("BIFROST_DEV_DIR")
	if devDir != "" {
		port, portErr := strconv.Atoi(os.Getenv("BIFROST_VITE_PORT"))
		if portErr != nil || port < 1 || port > 65535 {
			return nil, errors.New("bifrost: invalid BIFROST_VITE_PORT")
		}
		state.devProxy = newDevelopmentProxy(port)
	}
	assetBase := ""
	if devDir == "" {
		rawBase := os.Getenv("BIFROST_ASSET_BASE")
		if rawBase == "" {
			rawBase = manifest.manifest.AssetBase
		}
		var baseErr error
		assetBase, baseErr = dochtml.NormalizeAssetBase(rawBase)
		if baseErr != nil {
			return nil, baseErr
		}
	}
	fw, err := viewlayer.For(manifest.manifest.Toolchain.View)
	if err != nil {
		return nil, err
	}
	for pattern, builtRoute := range manifest.routes {
		declaration := declarations[pattern]
		view := manifest.views[builtRoute.ViewID]
		viewFW := fw
		if view.Framework != "" {
			viewFW, err = viewlayer.For(view.Framework)
			if err != nil {
				return nil, fmt.Errorf("bifrost: compile route %q framework: %w", pattern, err)
			}
		}
		clientAssets := view.Client
		serverEntry := ""
		if view.Server != nil {
			serverEntry = view.Server.Entry.Path
		}
		if devDir != "" {
			clientName, serverName := viewFW.EntryFiles(view.ID)
			clientFile := filepath.Join(devDir, "entries", clientName)
			clientModule := (&url.URL{Path: dochtml.DevPrefix + "@fs" + filepath.ToSlash(clientFile)}).EscapedPath()
			clientAssets = protocol.AssetSet{Entry: protocol.FileRef{Path: clientModule}}
			if view.Mode == "hydrate" {
				serverFile := filepath.Join(devDir, "entries", serverName)
				serverEntry = (&url.URL{Path: "/@fs" + filepath.ToSlash(serverFile)}).EscapedPath()
			}
		}
		shell, err := dochtml.NewShellWithBase(clientAssets, viewFW, assetBase)
		if err != nil {
			return nil, fmt.Errorf("bifrost: compile route %q shell: %w", pattern, err)
		}

		var handler http.Handler
		switch declaration.kind {
		case routeServer:
			if render == nil || serverEntry == "" {
				return nil, fmt.Errorf("bifrost: server route %q has no renderer", pattern)
			}
			state.serverPatterns["GET "+pattern] = struct{}{}
			page := &serverPageHandler{
				pattern:      pattern,
				load:         declaration.load,
				entry:        serverEntry,
				shell:        shell,
				render:       render,
				hooks:        app.hooks,
				limits:       app.limits,
				logger:       app.logger,
				cacheControl: declaration.cacheControl,
			}
			if devDir == "" {
				if ttl, swr, ok := parsePublicCachePolicy(declaration.cacheControl); ok {
					page.pageCache = newPageCache()
					page.cacheTTL = ttl
					page.cacheSWR = swr
				}
			}
			routeCap := declaration.maxConcurrency
			if routeCap <= 0 {
				routeCap = app.maxRouteConcurrency
			}
			if routeCap > 0 {
				page.routeGate = make(chan struct{}, routeCap)
			}
			if declaration.navigation {
				page.navigationView = view.ID
				page.navigationBuild = manifest.manifest.BuildID
				page.shell = shell.WithNavigation(page.navigationBuild)
			}
			handler = page
		case routeStatic:
			if devDir != "" {
				if render == nil || serverEntry == "" {
					return nil, fmt.Errorf("bifrost: static development route %q has no renderer", pattern)
				}
				pages := make(map[string]developmentStaticPage, len(builtRoute.Documents))
				for _, document := range builtRoute.Documents {
					props := document.Props
					if len(props) == 0 {
						props = emptyProps
					}
					pages[document.Path] = developmentStaticPage{props: props, document: documentFromProtocol(document.Document)}
				}
				handler = &developmentStaticHandler{pages: pages, page: &serverPageHandler{pattern: pattern, entry: serverEntry, shell: shell, render: render, hooks: app.hooks, limits: app.limits, logger: app.logger}}
			} else {
				files := make(map[string]preparedArtifact, len(builtRoute.Documents))
				budget := int64(maxPreloadedArtifactBytes)
				for _, document := range builtRoute.Documents {
					artifact := prepareArtifact(document.File, manifest.encodings[document.File.Path], "text/html; charset=utf-8")
					preloadArtifact(assets, &artifact, &budget)
					files[document.Path] = artifact
				}
				handler = &staticPageHandler{assets: assets, files: files, headers: app.hooks.assetHeaders}
			}
		case routeClient:
			document, err := shell.ClientDocument(emptyProps)
			if err != nil {
				return nil, fmt.Errorf("bifrost: compile client route %q: %w", pattern, err)
			}
			handler = &clientPageHandler{document: document, contentLength: strconv.Itoa(len(document))}
		default:
			return nil, fmt.Errorf("bifrost: route %q has invalid kind", pattern)
		}

		if len(app.hooks.responseHooks) > 0 {
			handler = &responseObserver{pattern: pattern, next: handler, hooks: app.hooks.responseHooks}
		}
		for i := len(app.hooks.middleware) - 1; i >= 0; i-- {
			handler = app.hooks.middleware[i](handler)
			if handler == nil {
				return nil, fmt.Errorf("bifrost: middleware %d returned nil for route %q", i, pattern)
			}
		}
		state.handlers[pattern] = handler
	}
	return state, nil
}

type serverPageHandler struct {
	navigationView  string
	navigationBuild string
	pattern         string
	load            Loader
	entry           string
	shell           dochtml.Shell
	render          renderer
	hooks           registeredHooks
	limits          Limits
	logger          *slog.Logger
	cacheControl    string
	pageCache       *pageCache
	cacheTTL        time.Duration
	cacheSWR        time.Duration
	routeGate       chan struct{}
}

func (h *serverPageHandler) ServeHTTP(w http.ResponseWriter, request *http.Request) {
	isNavigation := h.navigationView != "" && request.Header.Get("Accept") == navigationMediaType && request.Method == http.MethodGet
	isMarkdown := markdownRequested(request.Context())
	isHead := request.Method == http.MethodHead

	var cacheKey string
	if h.pageCache != nil && !isNavigation && (request.Method == http.MethodGet || isHead) && request.Header.Get("Authorization") == "" && request.Header.Get("Cookie") == "" {
		pq := request.URL.RequestURI()
		if pq == "" {
			pq = "/"
		}
		if isMarkdown {
			cacheKey = "md:" + pq
		} else {
			cacheKey = "html:" + pq
		}
		if cached, isStale := h.pageCache.get(cacheKey, request.Header, time.Now()); cached != nil {
			if isStale && h.pageCache.tryBeginRefresh(cacheKey) {
				bgReq := request.Clone(context.Background())
				bgKey := cacheKey
				go func() {
					defer h.pageCache.endRefresh(bgKey)
					bgW := newMemoryResponseWriter()
					h.serveUncached(bgW, bgReq, bgKey)
				}()
			}
			cached.writeTo(w, isHead, acceptsGzip(request.Header.Get("Accept-Encoding")))
			return
		}
	}

	h.serveUncached(w, request, cacheKey)
}

func (h *serverPageHandler) serveUncached(w http.ResponseWriter, request *http.Request, cacheKey string) {
	if h.navigationView != "" {
		w.Header().Add("Vary", "Accept")
	}
	var tracker *headerReadTracker
	if cacheKey != "" {
		request, tracker = withHeaderReadTracker(request)
	}
	props := any(nil)
	if h.load != nil {
		var started time.Time
		if len(h.hooks.loadHooks) > 0 {
			started = time.Now()
		}
		loaded, err := h.load(request)
		if len(h.hooks.loadHooks) > 0 {
			event := LoadEvent{Pattern: h.pattern, Duration: time.Since(started), Err: err}
			for _, hook := range h.hooks.loadHooks {
				hook(request.Context(), event)
			}
		}
		if err != nil {
			h.serveError(w, request, err)
			return
		}
		props = loaded
	}

	status := http.StatusOK
	errorFallbacks := 0
	var headers http.Header
	switch data := props.(type) {
	case PageData:
		errorFallbacks = data.ErrorFallbacks
		headers = data.Headers
		if data.Status != 0 {
			status = data.Status
		}
	case *PageData:
		if data != nil {
			errorFallbacks = data.ErrorFallbacks
			headers = data.Headers
			if data.Status != 0 {
				status = data.Status
			}
		}
	}
	if status < 200 || status > 599 {
		h.serveError(w, request, fmt.Errorf("invalid page status %d", status))
		return
	}
	props, document, err := splitPageData(props)
	if err != nil {
		h.serveError(w, request, fmt.Errorf("encode document metadata: %w", err))
		return
	}
	propsJSON, err := marshalProps(props)
	if err == nil && len(propsJSON) > h.limits.MaxPropsBytes {
		err = fmt.Errorf("page props exceed %d bytes", h.limits.MaxPropsBytes)
	}
	if err != nil {
		h.serveError(w, request, fmt.Errorf("encode page props: %w", err))
		return
	}

	var cacheVary []string
	shouldCache := false
	if cacheKey != "" && status == http.StatusOK {
		if headers == nil {
			headers = make(http.Header)
		} else {
			headers = headers.Clone()
		}
		cacheVary, shouldCache = resolveCacheVaryHeaders(headers, tracker.snapshot())
	}

	if h.routeGate != nil {
		select {
		case h.routeGate <- struct{}{}:
			defer func() { <-h.routeGate }()
		default:
			if len(h.hooks.queueHooks) > 0 {
				event := QueueEvent{Pattern: h.pattern, Wait: 0, Err: ErrRendererBusy}
				for _, hook := range h.hooks.queueHooks {
					hook(request.Context(), event)
				}
			}
			w.Header().Set("Retry-After", renderRetryAfter)
			http.Error(w, http.StatusText(http.StatusServiceUnavailable), http.StatusServiceUnavailable)
			return
		}
	}

	if shouldCache {
		h.renderPropsCached(w, request, propsJSON, document, status, errorFallbacks, headers, cacheKey, cacheVary)
		return
	}

	h.renderProps(w, request, propsJSON, document, status, errorFallbacks, headers)
}

func (h *serverPageHandler) renderPropsCached(w http.ResponseWriter, request *http.Request, propsJSON json.RawMessage, document Document, status, errorFallbacks int, headers http.Header, cacheKey string, cacheVary []string) {
	capture := newMemoryResponseWriter()
	renderReq := request
	if request.Method == http.MethodHead {
		renderReq = request.Clone(request.Context())
		renderReq.Method = http.MethodGet
	}
	var sink pageRenderSink
	isMarkdown := markdownRequested(renderReq.Context())
	if isMarkdown {
		sink = &markdownRenderSink{writer: capture, limits: h.limits}
	} else {
		sink, _ = h.newSink(capture, renderReq, propsJSON, document, status, headers)
	}
	var started time.Time
	if len(h.hooks.renderHooks) > 0 {
		started = time.Now()
	}
	err := h.render.Render(request.Context(), renderRequest{Pattern: h.pattern, Entry: h.entry, Props: propsJSON}, sink)
	if err == nil {
		err = sink.finish()
	}
	if len(h.hooks.renderHooks) > 0 {
		event := RenderEvent{Pattern: h.pattern, Duration: time.Since(started), Err: err}
		for _, hook := range h.hooks.renderHooks {
			hook(request.Context(), event)
		}
	}
	if err != nil {
		if errorFallbacks > 0 && h.renderError(w, request, document, propsJSON, err, errorFallbacks) {
			return
		}
		h.serveError(w, request, err)
		return
	}
	identity := slices.Clone(capture.body.Bytes())
	contentType := "text/html; charset=utf-8"
	if isMarkdown {
		contentType = "text/markdown; charset=utf-8"
	}
	if capture.status == http.StatusOK && len(identity) <= pageCacheMaxBytes {
		now := time.Now()
		var gz []byte
		if !isMarkdown {
			gz = gzipBytesIfSmaller(identity)
		}
		entry := &cachedPage{
			contentType:  contentType,
			cacheControl: h.cacheControl,
			extraHeaders: headers.Clone(),
			identity:     identity,
			gzip:         gz,
			freshUntil:   now.Add(h.cacheTTL),
			staleUntil:   now.Add(h.cacheTTL + h.cacheSWR),
		}
		h.pageCache.insert(cacheKey, cacheVary, request.Header, entry)
		entry.writeTo(w, request.Method == http.MethodHead, acceptsGzip(request.Header.Get("Accept-Encoding")))
		return
	}
	applyResponseHeaders(w.Header(), capture.header)
	w.WriteHeader(capture.status)
	if request.Method != http.MethodHead {
		_, _ = w.Write(identity)
	}
}

func (h *serverPageHandler) renderProps(w http.ResponseWriter, request *http.Request, propsJSON json.RawMessage, document Document, status, errorFallbacks int, headers http.Header) {
	var sink pageRenderSink
	headOnly := false
	if markdownRequested(request.Context()) {
		sink = &markdownRenderSink{writer: w, limits: h.limits}
	} else {
		if request.Method != http.MethodHead && acceptsGzip(request.Header.Get("Accept-Encoding")) {
			encoded := newDocumentWriter(w, request)
			defer encoded.Close()
			w = encoded
		}
		sink, headOnly = h.newSink(w, request, propsJSON, document, status, headers)
	}
	var started time.Time
	if len(h.hooks.renderHooks) > 0 {
		started = time.Now()
	}
	err := h.render.Render(request.Context(), renderRequest{Pattern: h.pattern, Entry: h.entry, Props: propsJSON, HeadOnly: headOnly}, sink)
	if err == nil {
		err = sink.finish()
	}
	if len(h.hooks.renderHooks) > 0 {
		event := RenderEvent{Pattern: h.pattern, Duration: time.Since(started), Err: err}
		for _, hook := range h.hooks.renderHooks {
			hook(request.Context(), event)
		}
	}
	if err != nil {
		if !sink.committed() && errorFallbacks > 0 {
			if h.renderError(w, request, document, propsJSON, err, errorFallbacks) {
				return
			}
		}
		if !sink.committed() {
			h.serveError(w, request, err)
		} else if h.logger != nil {
			h.logger.Error("bifrost render failed after response commit", "pattern", h.pattern, "error", err)
		}
	}
}

func (h *serverPageHandler) renderError(w http.ResponseWriter, request *http.Request, document Document, propsJSON json.RawMessage, renderErr error, fallbacks int) bool {
	message := http.StatusText(http.StatusInternalServerError)
	if os.Getenv("BIFROST_DEV_DIR") != "" {
		message = renderErr.Error()
	}
	for level := fallbacks - 1; level >= 0; level-- {
		props, err := errorProps(propsJSON, message, level)
		if err != nil {
			return false
		}
		sink, headOnly := h.newSink(w, request, props, document, http.StatusInternalServerError, nil)
		err = h.render.Render(request.Context(), renderRequest{Pattern: h.pattern, Entry: h.entry, Props: props, HeadOnly: headOnly}, sink)
		if err == nil {
			err = sink.finish()
		}
		if err == nil {
			return true
		}
		if sink.committed() {
			if h.logger != nil {
				h.logger.Error("bifrost error page failed after response commit", "pattern", h.pattern, "error", err)
			}
			return true
		}
	}
	return false
}

func errorProps(base json.RawMessage, message string, level int) (json.RawMessage, error) {
	props := map[string]any{}
	if err := json.Unmarshal(base, &props); err != nil {
		props = map[string]any{}
	}
	delete(props, "__bifrostNotFound")
	props["__bifrostError"] = message
	props["__bifrostErrorLevel"] = level
	return marshalProps(props)
}

type developmentStaticPage struct {
	props    json.RawMessage
	document Document
}

type developmentStaticHandler struct {
	pages map[string]developmentStaticPage
	page  *serverPageHandler
}

func (h *developmentStaticHandler) ServeHTTP(w http.ResponseWriter, request *http.Request) {
	page, exists := h.pages[request.URL.Path]
	if !exists {
		http.NotFound(w, request)
		return
	}
	h.page.renderProps(w, request, page.props, page.document, http.StatusOK, 0, nil)
}

// statusClientClosedRequest is the nginx convention for a request the client
// abandoned before the response was produced.
const statusClientClosedRequest = 499

func (h *serverPageHandler) serveError(w http.ResponseWriter, request *http.Request, err error) {
	if request.Context().Err() == context.Canceled && errors.Is(err, context.Canceled) {
		w.WriteHeader(statusClientClosedRequest)
		return
	}
	if h.hooks.errorHandler != nil {
		h.hooks.errorHandler(w, request, err)
		return
	}
	serveDefaultError(w, request, err)
}

// defaultDocumentCacheControl keeps a rendered document with request props out
// of browsers and shared caches, including the ones that only read max-age.
const defaultDocumentCacheControl = "private, no-cache, no-store, max-age=0, must-revalidate"

type httpRenderSink struct {
	writer       http.ResponseWriter
	shell        dochtml.Shell
	props        json.RawMessage
	document     Document
	status       int
	headers      http.Header
	started      bool
	finished     bool
	suppressBody bool
	limits       Limits
	cacheControl string
}

func applyResponseHeaders(dst, src http.Header) {
	for name, values := range src {
		for _, value := range values {
			dst.Add(name, value)
		}
	}
}

func (s *httpRenderSink) Head(head []byte) error {
	if len(head) > s.limits.MaxHeadBytes {
		return fmt.Errorf("renderer head exceeds %d bytes", s.limits.MaxHeadBytes)
	}
	if s.started {
		return errors.New("bifrost: renderer emitted head more than once")
	}
	applyResponseHeaders(s.writer.Header(), s.headers)
	if s.writer.Header().Get("Cache-Control") == "" {
		cacheControl := s.cacheControl
		if cacheControl == "" {
			cacheControl = defaultDocumentCacheControl
		}
		s.writer.Header().Set("Cache-Control", cacheControl)
	}
	s.writer.Header().Set("Content-Type", "text/html; charset=utf-8")
	s.writer.WriteHeader(s.status)
	s.started = true
	if s.suppressBody {
		return nil
	}
	if err := s.shell.WritePreamble(s.writer, head, protocolDocument(s.document)); err != nil {
		return err
	}
	if flusher, ok := s.writer.(http.Flusher); ok {
		flusher.Flush()
	}
	return nil
}

func (s *httpRenderSink) Body(body []byte) error {
	if len(body) > s.limits.MaxFrameBytes {
		return fmt.Errorf("renderer frame exceeds %d bytes", s.limits.MaxFrameBytes)
	}
	if !s.started {
		return errors.New("bifrost: renderer emitted body before head")
	}
	if s.finished {
		return errors.New("bifrost: renderer emitted body after completion")
	}
	if s.suppressBody {
		return nil
	}
	_, err := s.writer.Write(body)
	return err
}

func (s *httpRenderSink) committed() bool { return s.started }

func (s *httpRenderSink) finish() error {
	if !s.started {
		return errors.New("bifrost: renderer did not emit head")
	}
	if s.finished {
		return errors.New("bifrost: renderer completed more than once")
	}
	s.finished = true
	if s.suppressBody {
		return nil
	}
	return s.shell.WriteSuffixWithNonce(s.writer, s.props, s.document.Nonce)
}

const (
	maxPreloadedVariantBytes  = 256 << 10
	maxPreloadedArtifactBytes = 16 << 20
)

type artifactVariant struct {
	path          string
	etag          string
	contentLength string
	encoding      string
	data          []byte
}

type preparedArtifact struct {
	contentType string
	identity    artifactVariant
	br          *artifactVariant
	gzip        *artifactVariant
}

func preloadVariant(assets fs.FS, variant *artifactVariant, budget *int64) {
	if assets == nil || variant == nil || *budget <= 0 {
		return
	}
	size, err := strconv.ParseInt(variant.contentLength, 10, 64)
	if err != nil || size <= 0 || size > maxPreloadedVariantBytes || size > *budget {
		return
	}
	data, err := fs.ReadFile(assets, variant.path)
	if err != nil || int64(len(data)) != size {
		return
	}
	variant.data = data
	*budget -= size
}

func preloadArtifact(assets fs.FS, artifact *preparedArtifact, budget *int64) {
	if assets == nil || artifact == nil {
		return
	}
	preloadVariant(assets, &artifact.identity, budget)
	preloadVariant(assets, artifact.br, budget)
	preloadVariant(assets, artifact.gzip, budget)
}

func prepareVariant(file protocol.FileRef, encoding string) artifactVariant {
	etag := `"` + file.Hash
	if encoding != "" {
		etag += "-" + encoding
	}
	etag += `"`
	return artifactVariant{
		path:          file.Path,
		etag:          etag,
		contentLength: strconv.FormatInt(file.Size, 10),
		encoding:      encoding,
	}
}

func prepareArtifact(file protocol.FileRef, encoded map[string]protocol.FileRef, contentType string) preparedArtifact {
	artifact := preparedArtifact{
		contentType: contentType,
		identity:    prepareVariant(file, ""),
	}
	if br, ok := encoded["br"]; ok {
		v := prepareVariant(br, "br")
		artifact.br = &v
	}
	if gz, ok := encoded["gzip"]; ok {
		v := prepareVariant(gz, "gzip")
		artifact.gzip = &v
	}
	return artifact
}

func (a *preparedArtifact) selectVariant(acceptEncoding string) artifactVariant {
	if (a.br == nil && a.gzip == nil) || acceptEncoding == "" {
		return a.identity
	}
	brQ, gzipQ := parseKnownEncodings(acceptEncoding)
	best := a.identity
	bestQ := 0.0
	if a.br != nil && brQ > bestQ {
		best = *a.br
		bestQ = brQ
	}
	if a.gzip != nil && gzipQ > bestQ {
		best = *a.gzip
	}
	return best
}

// etagMatches checks If-None-Match per RFC 9110 weak comparison, handling
// wildcard "*", weak tags (W/"..."), and comma-separated entity-tag lists.
func etagMatches(header, etag string) bool {
	if header == "" {
		return false
	}
	if header == etag {
		return true
	}
	trimmed := strings.TrimSpace(header)
	if trimmed == "*" {
		return true
	}
	target := strings.TrimPrefix(etag, "W/")
	for trimmed != "" {
		var candidate string
		if idx := strings.IndexByte(trimmed, ','); idx >= 0 {
			candidate = strings.TrimSpace(trimmed[:idx])
			trimmed = trimmed[idx+1:]
		} else {
			candidate = strings.TrimSpace(trimmed)
			trimmed = ""
		}
		if candidate == "*" || strings.TrimPrefix(candidate, "W/") == target {
			return true
		}
	}
	return false
}

type staticPageHandler struct {
	assets  fs.FS
	files   map[string]preparedArtifact
	headers AssetHeaderHook
}

func (h *staticPageHandler) ServeHTTP(w http.ResponseWriter, request *http.Request) {
	artifact, exists := h.files[request.URL.Path]
	if !exists {
		http.NotFound(w, request)
		return
	}
	servePreparedArtifact(w, request, h.assets, &artifact, "no-cache", h.headers, false)
}

type clientPageHandler struct {
	document      []byte
	contentLength string
}

func (h *clientPageHandler) ServeHTTP(w http.ResponseWriter, request *http.Request) {
	w.Header().Set("Content-Type", "text/html; charset=utf-8")
	w.Header().Set("Cache-Control", "no-cache")
	w.Header().Set("Content-Length", h.contentLength)
	w.WriteHeader(http.StatusOK)
	if request.Method != http.MethodHead {
		_, _ = w.Write(h.document)
	}
}

type publicAssetHandler struct {
	assets   fs.FS
	artifact preparedArtifact
	headers  AssetHeaderHook
}

func newPublicAssetHandler(assets fs.FS, file protocol.FileRef, headers AssetHeaderHook) *publicAssetHandler {
	extension := path.Ext(file.Path)
	contentType := mime.TypeByExtension(extension)
	if extension == ".webmanifest" {
		contentType = "application/manifest+json"
	}
	if contentType == "" {
		contentType = "application/octet-stream"
	}
	artifact := prepareArtifact(file, nil, contentType)
	budget := int64(maxPreloadedVariantBytes)
	preloadArtifact(assets, &artifact, &budget)
	return &publicAssetHandler{
		assets:   assets,
		artifact: artifact,
		headers:  headers,
	}
}

func (h *publicAssetHandler) ServeHTTP(w http.ResponseWriter, request *http.Request) {
	servePreparedArtifact(w, request, h.assets, &h.artifact, "public, max-age=3600", h.headers, true)
}

type assetHandler struct {
	assets  fs.FS
	files   map[string]preparedArtifact
	headers AssetHeaderHook
}

func newAssetHandler(assets fs.FS, files map[string]protocol.FileRef, encodings map[string]map[string]protocol.FileRef, headers AssetHeaderHook) *assetHandler {
	prepared := make(map[string]preparedArtifact, len(files))
	budget := int64(maxPreloadedArtifactBytes)
	for key, file := range files {
		contentType := mime.TypeByExtension(path.Ext(key))
		if contentType == "" {
			contentType = "application/octet-stream"
		}
		artifact := prepareArtifact(file, encodings[file.Path], contentType)
		preloadArtifact(assets, &artifact, &budget)
		prepared[key] = artifact
	}
	return &assetHandler{assets: assets, files: prepared, headers: headers}
}

func (h *assetHandler) ServeHTTP(w http.ResponseWriter, request *http.Request) {
	filePath := strings.TrimPrefix(request.URL.Path, dochtml.AssetPrefix)
	artifact, exists := h.files[filePath]
	if !exists {
		http.NotFound(w, request)
		return
	}
	servePreparedArtifact(w, request, h.assets, &artifact, "public, max-age=31536000, immutable", h.headers, false)
}

var artifactBuffers = sync.Pool{New: func() any {
	buffer := make([]byte, 32<<10)
	return &buffer
}}

func servePreparedArtifact(w http.ResponseWriter, request *http.Request, assets fs.FS, artifact *preparedArtifact, cacheControl string, headers AssetHeaderHook, public bool) {
	variant := artifact.selectVariant(request.Header.Get("Accept-Encoding"))
	header := w.Header()
	header.Add("Vary", "Accept-Encoding")
	header.Set("ETag", variant.etag)
	header.Set("Cache-Control", cacheControl)
	header.Set("Content-Type", artifact.contentType)
	if variant.encoding != "" {
		header.Set("Content-Encoding", variant.encoding)
	}
	if headers != nil {
		headers(header, public)
	}
	if etagMatches(request.Header.Get("If-None-Match"), variant.etag) {
		w.WriteHeader(http.StatusNotModified)
		return
	}
	if variant.data != nil {
		header.Set("Content-Length", variant.contentLength)
		w.WriteHeader(http.StatusOK)
		if request.Method != http.MethodHead {
			_, _ = w.Write(variant.data)
		}
		return
	}
	opened, err := assets.Open(variant.path)
	if err != nil {
		http.Error(w, http.StatusText(http.StatusInternalServerError), http.StatusInternalServerError)
		return
	}
	defer func() { _ = opened.Close() }()
	header.Set("Content-Length", variant.contentLength)
	w.WriteHeader(http.StatusOK)
	if request.Method != http.MethodHead {
		buffer := artifactBuffers.Get().(*[]byte)
		_, _ = io.CopyBuffer(w, opened, *buffer)
		artifactBuffers.Put(buffer)
	}
}

type responseObserver struct {
	pattern string
	next    http.Handler
	hooks   []ResponseHook
}

func (h *responseObserver) ServeHTTP(w http.ResponseWriter, request *http.Request) {
	writer := &observedWriter{ResponseWriter: w, status: http.StatusOK}
	started := time.Now()
	h.next.ServeHTTP(writer, request)
	event := ResponseEvent{
		Pattern:  h.pattern,
		Status:   writer.status,
		Bytes:    writer.bytes,
		Duration: time.Since(started),
		Err:      writer.err,
	}
	for _, hook := range h.hooks {
		hook(request.Context(), event)
	}
}

type observedWriter struct {
	http.ResponseWriter
	status      int
	bytes       int64
	err         error
	wroteHeader bool
}

func (w *observedWriter) WriteHeader(status int) {
	if w.wroteHeader {
		return
	}
	w.wroteHeader = true
	w.status = status
	w.ResponseWriter.WriteHeader(status)
}

func (w *observedWriter) Write(data []byte) (int, error) {
	if !w.wroteHeader {
		w.WriteHeader(http.StatusOK)
	}
	count, err := w.ResponseWriter.Write(data)
	w.bytes += int64(count)
	if err != nil && w.err == nil {
		w.err = err
	}
	return count, err
}

func (w *observedWriter) Unwrap() http.ResponseWriter { return w.ResponseWriter }

func (w *observedWriter) Flush() {
	if !w.wroteHeader {
		w.WriteHeader(http.StatusOK)
	}
	if flusher, ok := w.ResponseWriter.(http.Flusher); ok {
		flusher.Flush()
	}
}
