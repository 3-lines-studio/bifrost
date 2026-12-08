package bifrost

import (
	"bytes"
	"compress/gzip"
	"context"
	"net/http"
	"slices"
	"strconv"
	"strings"
	"sync"
	"time"
)

const (
	pageCacheMaxEntries  = 256
	pageCacheMaxBytes    = 256 << 10
	pageCacheMaxVariants = 32
	pageCacheMinGzipSize = 1024
)

type headerTrackerKey struct{}

type headerReadTracker struct {
	mu      sync.Mutex
	headers []string
}

func withHeaderReadTracker(req *http.Request) (*http.Request, *headerReadTracker) {
	tracker := &headerReadTracker{}
	return req.WithContext(context.WithValue(req.Context(), headerTrackerKey{}, tracker)), tracker
}

func (t *headerReadTracker) record(name string) {
	lower := strings.ToLower(strings.TrimSpace(name))
	if lower == "" {
		return
	}
	t.mu.Lock()
	defer t.mu.Unlock()
	if !slices.Contains(t.headers, lower) {
		t.headers = append(t.headers, lower)
	}
}

func (t *headerReadTracker) snapshot() []string {
	if t == nil {
		return nil
	}
	t.mu.Lock()
	defer t.mu.Unlock()
	return slices.Clone(t.headers)
}

// Header reads a request header value (like req.Header.Get(name)) and, on
// public cacheable routes, automatically records the header for Vary and
// in-memory SWR cache isolation (Go counterpart to Rust's Ctx::header).
func Header(req *http.Request, name string) string {
	if req == nil {
		return ""
	}
	if tracker, ok := req.Context().Value(headerTrackerKey{}).(*headerReadTracker); ok && tracker != nil {
		tracker.record(name)
	}
	return req.Header.Get(name)
}

// parsePublicCachePolicy parses Cache-Control for safe in-memory public SSR
// caching (requires "public" + positive s-maxage or max-age, and rejects
// private/no-store/no-cache).
func parsePublicCachePolicy(header string) (ttl, swr time.Duration, ok bool) {
	isPublic := false
	var sMaxAge, maxAge, swrSec int64
	hasSMaxAge := false
	hasMaxAge := false

	for part := range strings.SplitSeq(header, ",") {
		trimmed := strings.TrimSpace(part)
		if trimmed == "" {
			continue
		}
		if strings.EqualFold(trimmed, "private") || strings.EqualFold(trimmed, "no-store") || strings.EqualFold(trimmed, "no-cache") {
			return 0, 0, false
		}
		if strings.EqualFold(trimmed, "public") {
			isPublic = true
			continue
		}
		k, v, hasEq := strings.Cut(trimmed, "=")
		if !hasEq {
			continue
		}
		k = strings.TrimSpace(k)
		v = strings.Trim(strings.TrimSpace(v), `"`)
		n, err := strconv.ParseInt(v, 10, 64)
		if err != nil || n < 0 {
			continue
		}
		switch {
		case strings.EqualFold(k, "s-maxage"):
			sMaxAge = n
			hasSMaxAge = true
		case strings.EqualFold(k, "max-age"):
			maxAge = n
			hasMaxAge = true
		case strings.EqualFold(k, "stale-while-revalidate"):
			swrSec = n
		}
	}
	if !isPublic {
		return 0, 0, false
	}
	ttlSec := int64(0)
	if hasSMaxAge {
		ttlSec = sMaxAge
	} else if hasMaxAge {
		ttlSec = maxAge
	}
	if ttlSec <= 0 {
		return 0, 0, false
	}
	return time.Duration(ttlSec) * time.Second, time.Duration(swrSec) * time.Second, true
}

// resolveCacheVaryHeaders checks whether a loader response is safe to store in
// the shared in-memory SWR cache and returns the normalized list of extra Vary
// header names. Auto-tracked header reads are also appended to responseHeaders'
// Vary header so downstream CDNs/proxies vary consistently.
func resolveCacheVaryHeaders(responseHeaders http.Header, tracked []string) ([]string, bool) {
	if responseHeaders != nil {
		if len(responseHeaders.Values("Set-Cookie")) > 0 {
			return nil, false
		}
		for _, cc := range responseHeaders.Values("Cache-Control") {
			for part := range strings.SplitSeq(cc, ",") {
				tok := strings.TrimSpace(part)
				if strings.EqualFold(tok, "private") || strings.EqualFold(tok, "no-store") || strings.EqualFold(tok, "no-cache") {
					return nil, false
				}
			}
		}
	}

	var explicitVary []string
	if responseHeaders != nil {
		for _, v := range responseHeaders.Values("Vary") {
			for tok := range strings.SplitSeq(v, ",") {
				lower := strings.ToLower(strings.TrimSpace(tok))
				if lower == "*" {
					return nil, false
				}
				if lower != "" && !slices.Contains(explicitVary, lower) {
					explicitVary = append(explicitVary, lower)
				}
			}
		}
	}

	var varyNames []string
	add := func(raw string) {
		switch raw {
		case "", "accept", "accept-encoding", "cookie", "authorization":
			return
		}
		if !slices.Contains(varyNames, raw) {
			varyNames = append(varyNames, raw)
		}
	}
	for _, h := range explicitVary {
		add(h)
	}
	for _, h := range tracked {
		add(h)
	}
	slices.Sort(varyNames)

	if responseHeaders != nil {
		for _, name := range varyNames {
			if !slices.Contains(explicitVary, name) {
				responseHeaders.Add("Vary", http.CanonicalHeaderKey(name))
			}
		}
	}
	return varyNames, true
}

type cachedPage struct {
	contentType  string
	cacheControl string
	extraHeaders http.Header
	identity     []byte
	gzip         []byte
	freshUntil   time.Time
	staleUntil   time.Time
}

func (c *cachedPage) writeTo(w http.ResponseWriter, suppressBody, wantGzip bool) {
	body := c.identity
	gzipped := false
	if wantGzip && !suppressBody && len(c.gzip) > 0 {
		body = c.gzip
		gzipped = true
	}
	h := w.Header()
	applyResponseHeaders(h, c.extraHeaders)
	h.Set("Content-Type", c.contentType)
	h.Set("Cache-Control", c.cacheControl)
	if gzipped {
		h.Set("Content-Encoding", "gzip")
		h.Add("Vary", "Accept, Accept-Encoding")
	} else {
		h.Add("Vary", "Accept")
	}
	h.Set("Content-Length", strconv.Itoa(len(body)))
	w.WriteHeader(http.StatusOK)
	if !suppressBody {
		_, _ = w.Write(body)
	}
}

type cachedVariant struct {
	key  string
	page *cachedPage
}

type cacheBucket struct {
	single      *cachedPage
	varyHeaders []string
	variants    []cachedVariant
}

func (b *cacheBucket) newestStaleUntil() time.Time {
	if b.single != nil {
		return b.single.staleUntil
	}
	var newest time.Time
	for _, v := range b.variants {
		if v.page.staleUntil.After(newest) {
			newest = v.page.staleUntil
		}
	}
	return newest
}

func (b *cacheBucket) oldestFreshUntil() time.Time {
	if b.single != nil {
		return b.single.freshUntil
	}
	var oldest time.Time
	for i, v := range b.variants {
		if i == 0 || v.page.freshUntil.Before(oldest) {
			oldest = v.page.freshUntil
		}
	}
	return oldest
}

func extractVaryKey(reqHeaders http.Header, varyHeaders []string) string {
	var b strings.Builder
	for i, name := range varyHeaders {
		if i > 0 {
			b.WriteByte(0)
		}
		vals := reqHeaders.Values(name)
		for j, v := range vals {
			if j > 0 {
				b.WriteString(", ")
			}
			b.WriteString(v)
		}
	}
	return b.String()
}

type pageCache struct {
	mu         sync.RWMutex
	entries    map[string]*cacheBucket
	refreshMu  sync.Mutex
	refreshing map[string]struct{}
}

func newPageCache() *pageCache {
	return &pageCache{
		entries:    make(map[string]*cacheBucket),
		refreshing: make(map[string]struct{}),
	}
}

func (c *pageCache) get(key string, reqHeaders http.Header, now time.Time) (*cachedPage, bool) {
	c.mu.RLock()
	bucket, ok := c.entries[key]
	if !ok {
		c.mu.RUnlock()
		return nil, false
	}
	var page *cachedPage
	if bucket.single != nil {
		page = bucket.single
	} else {
		vkey := extractVaryKey(reqHeaders, bucket.varyHeaders)
		for _, v := range bucket.variants {
			if v.key == vkey {
				page = v.page
				break
			}
		}
	}
	c.mu.RUnlock()
	if page == nil {
		return nil, false
	}
	if now.Before(page.freshUntil) {
		return page, false
	}
	if now.Before(page.staleUntil) {
		return page, true
	}
	return nil, false
}

func (c *pageCache) insert(key string, varyHeaders []string, reqHeaders http.Header, entry *cachedPage) {
	c.mu.Lock()
	defer c.mu.Unlock()
	if len(c.entries) >= pageCacheMaxEntries {
		if _, exists := c.entries[key]; !exists {
			now := time.Now()
			for k, b := range c.entries {
				if !now.Before(b.newestStaleUntil()) {
					delete(c.entries, k)
				}
			}
			if len(c.entries) >= pageCacheMaxEntries {
				var oldestKey string
				var oldestTime time.Time
				first := true
				for k, b := range c.entries {
					t := b.oldestFreshUntil()
					if first || t.Before(oldestTime) {
						oldestKey = k
						oldestTime = t
						first = false
					}
				}
				if oldestKey != "" {
					delete(c.entries, oldestKey)
				}
			}
		}
	}
	if len(varyHeaders) == 0 {
		c.entries[key] = &cacheBucket{single: entry}
		return
	}
	vkey := extractVaryKey(reqHeaders, varyHeaders)
	existing, ok := c.entries[key]
	if ok && existing.single == nil && slices.Equal(existing.varyHeaders, varyHeaders) {
		for i := range existing.variants {
			if existing.variants[i].key == vkey {
				existing.variants[i].page = entry
				return
			}
		}
		if len(existing.variants) >= pageCacheMaxVariants {
			now := time.Now()
			kept := existing.variants[:0]
			for _, v := range existing.variants {
				if now.Before(v.page.staleUntil) {
					kept = append(kept, v)
				}
			}
			existing.variants = kept
			if len(existing.variants) >= pageCacheMaxVariants {
				oldestIdx := 0
				for i := 1; i < len(existing.variants); i++ {
					if existing.variants[i].page.freshUntil.Before(existing.variants[oldestIdx].page.freshUntil) {
						oldestIdx = i
					}
				}
				existing.variants = append(existing.variants[:oldestIdx], existing.variants[oldestIdx+1:]...)
			}
		}
		existing.variants = append(existing.variants, cachedVariant{key: vkey, page: entry})
		return
	}
	c.entries[key] = &cacheBucket{
		varyHeaders: slices.Clone(varyHeaders),
		variants:    []cachedVariant{{key: vkey, page: entry}},
	}
}

func (c *pageCache) tryBeginRefresh(key string) bool {
	c.refreshMu.Lock()
	defer c.refreshMu.Unlock()
	if _, active := c.refreshing[key]; active {
		return false
	}
	c.refreshing[key] = struct{}{}
	return true
}

func (c *pageCache) endRefresh(key string) {
	c.refreshMu.Lock()
	delete(c.refreshing, key)
	c.refreshMu.Unlock()
}

func gzipBytesIfSmaller(data []byte) []byte {
	if len(data) < pageCacheMinGzipSize {
		return nil
	}
	var buf bytes.Buffer
	gw, err := gzip.NewWriterLevel(&buf, gzip.BestSpeed)
	if err != nil {
		return nil
	}
	if _, err := gw.Write(data); err != nil {
		return nil
	}
	if err := gw.Close(); err != nil {
		return nil
	}
	if buf.Len() >= len(data) {
		return nil
	}
	return buf.Bytes()
}

// memoryResponseWriter captures a rendered response in memory when populating
// the SWR cache (or performing background stale-while-revalidate refresh).
type memoryResponseWriter struct {
	header http.Header
	status int
	body   bytes.Buffer
}

func newMemoryResponseWriter() *memoryResponseWriter {
	return &memoryResponseWriter{header: make(http.Header, 4), status: http.StatusOK}
}

func (m *memoryResponseWriter) Header() http.Header         { return m.header }
func (m *memoryResponseWriter) WriteHeader(code int)        { m.status = code }
func (m *memoryResponseWriter) Write(p []byte) (int, error) { return m.body.Write(p) }
