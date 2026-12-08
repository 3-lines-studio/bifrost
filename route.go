package bifrost

import (
	"context"
	"encoding/json"
	"net/http"
)

// Loader returns JSON-encodable props for one server-rendered request.
type Loader func(*http.Request) (any, error)

// RawProps lets an advanced loader provide pre-encoded JSON. Bifrost validates,
// compacts, and safely escapes it before rendering.
type RawProps json.RawMessage

// Document describes request-scoped attributes on the root HTML element.
// Empty Lang defaults to "en". Dir may be empty, "ltr", "rtl", or "auto".
// Nonce, when set, is emitted as a CSP nonce attribute on Bifrost script tags.
type Document struct {
	Lang  string
	Class string
	Dir   string
	Nonce string
}

// PageData lets a Server loader return props, root document attributes, HTTP
// status, and custom response headers. A loader may still return plain props
// when it needs none of these.
type PageData struct {
	Props          any
	Document       Document
	Status         int
	Headers        http.Header
	ErrorFallbacks int
}

// StaticPage describes one document emitted by a static route.
type StaticPage struct {
	Path     string
	Props    any
	Document Document
}

// Generator returns all documents emitted by a static route.
type Generator func(context.Context) ([]StaticPage, error)

type routeKind uint8

const (
	routeInvalid routeKind = iota
	routeServer
	routeStatic
	routeClient
)

func (k routeKind) String() string {
	switch k {
	case routeServer:
		return "server"
	case routeStatic:
		return "static"
	case routeClient:
		return "client"
	default:
		return "invalid"
	}
}

// Route is an immutable low-level page declaration used by generated App Router
// mains and advanced programmatic apps. Standard applications should define
// routes with files under app/ instead of constructing Route values directly.
type Route struct {
	pattern        string
	view           string
	kind           routeKind
	framework      string
	load           Loader
	generate       Generator
	navigation     bool
	cacheControl   string
	maxConcurrency int
}

// Server declares a page rendered on each request for the low-level
// programmatic router. Standard applications should use app/**/page.tsx (or
// page.svelte) with an optional Load function in page.go instead.
func Server(pattern, view string, load Loader) Route {
	return Route{
		pattern: pattern,
		view:    view,
		kind:    routeServer,
		load:    load,
	}
}

// Static declares a page rendered during the production build for the low-level
// programmatic router. Standard applications should export Static or
// Mode = "static" in app/**/page.go instead.
func Static(pattern, view string, generate Generator) Route {
	return Route{
		pattern:  pattern,
		view:     view,
		kind:     routeStatic,
		generate: generate,
	}
}

// Client declares a page mounted only in the browser for the low-level
// programmatic router. Standard applications should export Mode = "client" in
// app/**/page.go instead.
func Client(pattern, view string) Route {
	return Route{
		pattern: pattern,
		view:    view,
		kind:    routeClient,
	}
}

func (r Route) WithNavigation() Route {
	r.navigation = true
	return r
}

// WithFramework overrides the view framework ("react", "solid", or "svelte")
// for this route when mixing frameworks in one application.
func (r Route) WithFramework(framework string) Route {
	r.framework = framework
	return r
}

// WithCache sets the Cache-Control header of the server-rendered document.
// Routes default to private, no-cache, no-store, max-age=0, must-revalidate,
// which keeps browsers and shared caches from serving a page whose props came
// from a request. The client-side navigation
// response is never cacheable, and a static route caches the HTML the build
// prerendered.
func (r Route) WithCache(cacheControl string) Route {
	r.cacheControl = cacheControl
	return r
}

// WithMaxConcurrency caps simultaneous in-flight SSR renders for this route
// (0 = use Config.MaxRouteConcurrency / unlimited). Excess requests immediately
// shed load with 503 Retry-After: 1 so one slow route cannot starve fast routes.
func (r Route) WithMaxConcurrency(limit int) Route {
	if limit > 0 {
		r.maxConcurrency = limit
	}
	return r
}
