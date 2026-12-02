# Bifrost

Bifrost is a full-stack web framework with a file-based **App Router** (`app/`) backed by Go (`net/http`) or Rust (`Axum`), Vite-built React, SolidJS, or Svelte views, and Bun streaming SSR. Vite owns frontend builds, plugins, assets, and development HMR. Bun executes streaming SSR. Your Go or Rust backend owns routing, loaders, APIs, middleware, validation, and deployment.

> **Always use the App Router (`app/`).** You do not write `main.go`, `bifrost.New(...)`, or `zz_bifrost_gen.go` by hand — `bifrost dev` and `bifrost build` discover routes under `app/` and generate the server entrypoint automatically.

```sh
app/
  layout.tsx          # shared root layout (stays mounted across navigations)
  page.tsx            # GET /
  page.go             # Go loader / static generator / mode / cache for /
  posts/
    slug_/
      page.tsx        # GET /posts/{slug}
      page.go         # Go loader for /posts/{slug}
  api/
    health/
      route.go        # GET /api/health
  middleware.go       # middleware wrapping all routes below it
  server.go           # optional Configure(*bifrost.Config) / Serve override
```

```go
// app/page.go
package app

import (
	"net/http"

	"github.com/3-lines-studio/bifrost"
)

type HomeProps struct {
	Name string `json:"name"`
}

func Load(r *http.Request) (any, error) {
	return bifrost.PageData{
		Props:    HomeProps{Name: r.URL.Query().Get("name")},
		Document: bifrost.Document{Lang: "en", Class: "theme-dark", Dir: "ltr"},
	}, nil
}
```

```tsx
// app/page.tsx
export const metadata = {
  title: "Bifrost",
};

export default function Page({ name }: { name: string }) {
  return <main className="p-6"><h1>Hello {name}</h1></main>;
}
```

## Commands

```sh
go run github.com/3-lines-studio/bifrost/cmd/bifrost init ./myapp
cd myapp
go tool bifrost dev .
go tool bifrost build .
go tool bifrost routes .
go tool bifrost version
```

`init` scaffolds an App Router project under `app/`, resolves the module with `go get -tool`, and runs `bun install` (`--no-install` skips both). Pass `--framework react|solid|svelte` to choose the view layer (defaults to `react` for Go and `svelte` for Rust), or `--lang rust` for a Rust/Axum project. The tool directive makes `go tool bifrost` runnable offline from the module graph.

Flags precede the package path. `build` accepts `--sourcemaps`, `--static-workers`, `--output`, `--embed-bun`, `--vite-config`, `--render-concurrency`, `--render-queue`, `--target` (`linux/amd64` or `linux/arm64` cross-builds cleanly from macOS or Linux), `--asset-base` (CDN/R2 origin for `/_bifrost/dist/` assets, overridable at runtime with `BIFROST_ASSET_BASE`), `--export` (static site export for Cloudflare Pages, Workers Static Assets, R2, or S3), and `--oci` / `--oci-ref` / `--oci-base` / `--oci-copy` / `--oci-env` (builds a standalone OCI/Docker image archive directly from Go without requiring a local Docker daemon). `dev` accepts `--poll`, `--vite-port` (zero picks a free port), and `--vite-config`. `routes` prints the route table (views, API handlers, and middleware) without building the app (`-C` and `--vite-config`).

`dev` runs one validated bootstrap build, then owns a Bun process hosting Vite's development server and the SSR bridge. The bridge outlives Go child restarts, so a Go edit never discards frontend module state. Browser assets are proxied through your Go origin at `/_bifrost/dev/`, so HMR, module loads, and page requests share one origin and the Vite server never has to be reachable from the browser. Server and Static pages include stylesheet links from Vite's live SSR module graph, so development pages keep their styles instead of flashing unstyled content. Go replacement is detected by a long-poll to `/_bifrost/build-id` that holds until the process is replaced, so idle development generates almost no requests.

`build` discovers the App Router tree under `app/`, generates the entrypoint and `.bifrost/types.d.ts`, runs Vite to build each unique client and SSR view, prerenders Static routes through Bun, compiles the Bun renderer only when `--embed-bun` is passed, validates Vite's manifests, writes a strict Bifrost manifest, and compiles the deployable binary at `.bifrost/bifrost-app`.

## App Router files

Bifrost follows Next.js App Router file conventions. See [example/app-router-demo](example/app-router-demo/README.md) for a complete app exercising every feature.

The project root is the route root, or the `app` directory when it exists (recommended). A directory becomes a route when it contains `page.tsx` (or `page.svelte` for Svelte), and its path is the URL path.

Go cannot compile an import path containing brackets, parentheses, or `@`, so directory markers replace the bracketed forms other frameworks use:

```sh
app/posts/page.tsx            # /posts
app/posts/post-id_/page.tsx   # /posts/{post-id}
app/docs/slug__/page.tsx      # /docs/{slug...}
app/marketing~/about/page.tsx # /about
app/_components/Card.tsx      # never routed
```

One trailing `_` marks a one-segment parameter; two mark a parameter that captures the rest of the path, which must be last. A trailing `~` marks a route group, which organizes files without appearing in the URL. A leading `_` keeps a directory out of routing, and a `page.tsx` or `route.go` inside one is a build error. Bracketed folders like `[slug]` fail with an error naming the folder to use instead.

Go needs a legal identifier for every path value, so Bifrost replaces characters one cannot contain: `post-id_` registers `/posts/{post_id}` while `r.PathValue("post-id")` still returns the captured segment.

Files in a route directory:

- `page.tsx` / `page.svelte` exports `Page` (or default export) and, optionally, `Head` or `metadata` / `generateMetadata`. Only `page.*` can export `Head`.
- `layout.tsx` / `layout.svelte` exports `Layout` (or default export), wraps every route below it, and stays mounted across navigation.
- `template.tsx` / `template.svelte` exports `Template` (or default export), wraps everything below it like a layout, and remounts on every navigation.
- `loading.tsx` / `loading.svelte` exports `Loading` (or default export), and shows while a navigation to that route runs. It covers a route and everything below it, like `layout.*`, and the deepest one wins.
- `error.tsx` / `error.svelte` exports `Error`, and `not-found.tsx` / `not-found.svelte` exports `NotFound`. `Error` receives an `error` object and a `reset` function that re-fetches the route.
- `page.go` exports `Load` (Go loader for server routes), `Static` (generator for static prerendered routes), `Mode` (`"server"`, `"static"`, or `"client"`), and `Cache` (function or string constant for document `Cache-Control`).
- `route.go` exports any of `Get`, `Post`, `Put`, `Patch`, `Delete`, `Head`, and `Options` as standard `http.HandlerFunc` handlers.
- `middleware.go` exports `Middleware` (`func(http.Handler) http.Handler`), which wraps every route below it.
- `server.go` exports `Serve` and/or `Configure(*bifrost.Config)` (optional `error` return) to attach `AppPlugin`s, `Limits`, and `Logger`; it is only valid at the route root.
- `commands/` in the project root exports `Run` and turns the binary into a multi-command one (see [One-off commands](#one-off-commands)).
- `public/` holds files served as they are.

Every view accepts a default export instead of the named one, so `export default function Page` and `export default function Layout({ children })` work.

Every page receives `params`, `searchParams`, and `pathname` merged into its loader props, so a page reads `params.slug` and `searchParams.tab` without asking the loader. `params` keys by folder name, a catch-all parameter is an array of segments, and a repeated query key is an array too. A loader may return a map with string keys, a Go struct (or pointer to struct), `bifrost.RawProps`, or a `bifrost.PageData` wrapping one.

`bifrost build`, `dev`, and `routes` inspect your Go route packages with `go/parser` and generate `.bifrost/types.d.ts` with typed `BifrostRouteParams`, `BifrostPageProps`, `PageProps<Pattern>`, and typed `href(pattern, params)` overloads derived directly from your Go `Load` structs and route tree.

A layout or a page can export `metadata`, and Bifrost merges the objects from the outer layouts down to the page, so a page overrides one key and inherits the rest. A page that exports `Head` cannot also export `metadata`. It renders `title`, `description`, `keywords`, `alternates.canonical`, `robots.index`, `robots.follow`, and `openGraph` (`title`, `description`, `url`, `images`). `generateMetadata(props)` covers what depends on the request: it receives the page props, may be async, and merges the same way.

Rendered documents default to `Cache-Control: private, no-cache, no-store, max-age=0, must-revalidate`, because their props usually come from the request. Declare a route as cacheable by exporting `Cache` in `page.go` (for example `const Cache = "public, s-maxage=60"`). The document keeps `Vary: Accept`, and client-side navigation responses stay `no-store` and never reach a shared cache.

App Router apps automatically serve server-rendered pages as Markdown for a `.md` path suffix or a preferred `Accept: text/markdown` media type, leaving static pages, client pages, public files, and API handlers unchanged.

## App Router navigation

Use normal `<a href="/posts/hello">` links or `<Link href="/posts/hello">`. After the first server render, an App Router app fetches the next route through the same Go middleware and loader, lazy-loads its Vite module (preloading the route's JS chunk on pointer hover/focus without triggering the Go loader), and updates in place. Shared layouts stay mounted across React, SolidJS, and Svelte, and back/forward, scroll, hash links, focus, page head, and root document attributes follow the route.

Page-local state resets when the pathname changes, dynamic parameters included (`/posts/one` → `/posts/two`). Query changes keep page state but reload props; hash-only changes keep state without running the loader. Layouts keep state while they stay in the tree. Back/forward restores scroll, not unmounted page state.

The current page stays visible with `aria-busy="true"` on `#app` while a navigation runs. When a `loading.*` covers the target route, the client renders the target tree with the loading view instead of the page and swaps in the page when the props arrive; a navigation that keeps the pathname, such as a query or hash change, never shows it, so page state survives. A newer navigation or refresh cancels the previous request. Loaders run on route navigation and refresh, including back/forward between paths or queries; add `data-bifrost-no-prefetch` to a link to disable JS chunk preloading on hover/focus.

External links, downloads, new tabs, and modified clicks keep browser behavior; `data-bifrost-reload` on a link forces a document load. Unsupported responses, incompatible builds, and heads with scripts, base tags, or HTTP-equivalent metadata fall back to document navigation. Direct visits and links without JavaScript still use SSR.

Navigation responses carry props and server-rendered head metadata, not page HTML. Bifrost requests head-only renders (`headOnly`) from Bun during SPA navigation so body SSR is skipped when head metadata is independent of the body. Custom middleware must preserve the navigation `Accept` header and `Vary: Accept`, and must not cache these responses.

### Programmatic navigation, refresh, and progressive forms

App Router apps can import `navigate`, `replace`, `refresh`, `submit`, `Link`, `Form`, and the navigation hooks from `virtual:bifrost/navigation`. Call `navigate`, `replace`, `refresh`, and `submit` from browser event handlers or effects, not during rendering:

```tsx
import { Form, navigate, refresh } from "virtual:bifrost/navigation";

export function Actions() {
  return <>
    <button onClick={() => navigate("/posts")}>Posts</button>
    <button onClick={() => refresh()}>Refresh</button>
    <Form action="/api/items" method="post">
      <input name="title" />
      <button type="submit">Create</button>
    </Form>
  </>;
}
```

- `navigate(href)` follows the same path as an internal link and adds a history entry. Relative URLs resolve against the current browser URL; external HTTP(S) URLs use a document load, and other URL schemes reject with `TypeError`.
- `replace(href)` does the same but replaces the current history entry.
- `refresh()` reruns the current URL's middleware and loader without adding a history entry, updating props and head metadata while keeping page/layout state, focus, and scroll. Call `await refresh()` after a successful mutation to display fresh server data. If the server redirects, Bifrost replaces the current history entry and applies normal route state and focus rules.
- `Form` and `submit(formOrFormData, options?)` submit progressive-enhancement HTML forms to `route.go` or standard Go handlers without a full page reload, set `data-bifrost-pending="true"` and `aria-busy="true"` while in flight, follow redirects via `navigate`/`replace`, and automatically call `refresh()` on 2xx responses. Without JavaScript, `<Form>` submits as a standard HTML `<form>`.
- They return `Promise<void>` (`submit` returns `Promise<Response>`), resolving after the client update, a superseding request, or initiation of a document fallback; they do not wait for a fallback document to load. Importing them during SSR is safe, but calling them without a mounted client router rejects.

The hooks read the current route. Bifrost provides the values on the server and on the client, so a component that renders them hydrates without a mismatch:

```tsx
import { Link, useParams, usePathname, useSearchParams, useRouter } from "virtual:bifrost/navigation";

export function Nav() {
  const pathname = usePathname();
  const params = useParams();
  const tab = useSearchParams().get("tab");
  const router = useRouter();
  return <nav>
    <Link href="/posts" aria-current={pathname === "/posts" ? "page" : undefined}>{tab}</Link>
    <button onClick={() => router.push("/posts")}>Posts</button>
  </nav>;
}
```

- `usePathname()` returns the current pathname, percent-encoded as the browser reports it.
- `useParams()` returns the route parameters, the same object the page receives; in a layout they are the parameters of the page below it.
- `useSearchParams()` returns a `URLSearchParams` built from the query string.
- `useRouter()` returns `push`, `replace`, `refresh`, `back`, and `forward`; `back` and `forward` use browser history.
- `Link` renders an anchor that navigates in place on click, exactly like any other internal link, and loads a document when JavaScript is off.

`bifrost init` writes the matching `bifrost.d.ts` declarations automatically. Run `bash scripts/navigation-integration.sh` for production and development browser checks (requires Chromium).

## View module contract

```tsx
export function Head(props) {
  return <title>{props.title}</title>;
}

export function Page(props) {
  return <main>{props.title}</main>;
}
```

`Page` (or default export) is required and `Head` is optional (in Svelte, the `.svelte` file is the default export and `<svelte:head>` or `export const metadata` supplies head tags). Only `page.*` can export `Head`: every other view file rejects it, because the renderer keeps a single head per route. Server and Static pages hydrate; client pages mount into an empty shell. Loader and generator props reach the browser, so never return secrets as props. Hydrated React pages follow React Client Component rules: page components cannot be async, and streamed deferred UI uses `React.lazy` with `Suspense`.

A Server loader in `page.go` may return request-scoped root document attributes, CSP nonces, HTTP status, and custom response headers without putting them in component props:

```go
headers := make(http.Header)
headers.Add("Set-Cookie", "theme=dark; Path=/")
return bifrost.PageData{
    Props:    pageProps,
    Document: bifrost.Document{Lang: "pt-BR", Class: "dark", Dir: "ltr", Nonce: nonce},
    Headers:  headers,
}, nil
```

`StaticPage.Document` provides the same attributes for generated static pages (returned from `func Static(ctx context.Context) ([]bifrost.StaticPage, error)` in `page.go`). Bifrost validates the language, class, direction, and nonce before writing the response, and emits `nonce="..."` on Bifrost script tags when `Nonce` is set.

## One-off commands

A project with a `commands` package in the root of the module answers its own arguments. The generated App Router main calls it before anything else: no renderer, no Bun, no port, no health check.

```go
// commands/ops.go
package commands

import (
	"context"
	"errors"
)

func Run(ctx context.Context, args []string) (bool, error) {
	if len(args) == 0 {
		return false, nil // no command: start the server
	}
	switch args[0] {
	case "cleanup":
		return true, cleanup(ctx)
	case "migrate":
		return true, migrate(ctx, args[1:])
	}
	return false, errors.New("unknown command " + args[0])
}
```

```sh
./app migrate          # runs the command and exits
./app                  # starts the server
```

The first return value says whether `Run` handled the arguments: `false` falls through to the server, so an app without arguments behaves as it always did. An error exits 1 with the message, as any startup failure does. This is what a cron job or a migrator needs: one artifact to ship instead of a second binary, and the same code and modules the server already has.

`bifrost build` adds the import only when the package exists and exports `Run`, so every other project builds exactly as before.

## SSR concurrency contract

Bifrost uses two isolated Bun renderer processes by default, about 40 MB of RSS each; pass `bifrost build --render-concurrency N` (or set `cfg.RenderConcurrency` in `app/server.go`'s `Configure(*bifrost.Config)`) to start N production renderers, each handling one render at a time. `1` is enough for a single-core box. Development always serializes SSR through its one Vite module graph. This keeps simultaneous requests from racing through one JavaScript module graph while allowing explicit production scaling.

Module globals persist between sequential requests handled by the same worker, so keep locale, user, authentication, and request data out of module-level variables: derive them from props or request-local context.

The App Router serves `GET /_bifrost/ready` automatically with `app.Ready`; point health checks there instead of rendering a page.

`build` uses the Bun on the host by default and writes the renderer script instead of compiling Bun into the app, which keeps the binary about 105 MB smaller; at runtime the app runs the script with `bun`, from `BIFROST_BUN` or `PATH`. `build --embed-bun` compiles Bun into the app for a self-contained binary. A supervisor can keep one renderer process alive and have app instances attach through `BIFROST_RENDERER_SOCKET`; set `BIFROST_RUNTIME_SCRIPT` so every app start publishes the script for the supervisor. One shared renderer serves one worker at a time; `render_concurrency` above 1 is capped and logged.

`bifrost.Serve` listens on `BIFROST_ADDR`, or on the systemd socket when `LISTEN_FDS=1`, and exits cleanly after `BIFROST_IDLE_TIMEOUT` with no connections. The App Router uses it automatically.

## Frontend plugins

Use normal Vite module and build plugins in `vite.config.ts`. Bifrost enforces its entry points, output roots, SSR bundling, and asset base while preserving user plugins and transforms. Bifrost owns dynamic HTML streaming, so plugins that require an HTML entry or `transformIndexHtml` are outside the current contract.

```ts
import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";
import tailwindcss from "@tailwindcss/vite";

export default defineConfig({
  plugins: [react(), tailwindcss()],
});
```

Tailwind then uses its normal CSS entry:

```css
@import "tailwindcss";
```

## Frontend route metadata

Bifrost resolves `virtual:bifrost/routes` to the route table in production builds and development, and invalidates it when routes change:

```tsx
import { href, routes } from "virtual:bifrost/routes";

export function Nav() {
  return <nav>{routes.map((route) => route.pattern)}</nav>;
}
```

`href(pattern, params)` interpolates `http.ServeMux` patterns such as `/posts/{slug}` and `/docs/{slug...}` with full type checking from `.bifrost/types.d.ts`.

## Browser performance

Bifrost emits render-blocking styles first, preloads every static client import, and gives module preloads low fetch priority so they do not compete with high-priority LCP images. Vite owns tree shaking and chunking; hashed build assets use one-year immutable caching.

`bifrost build` writes a Brotli and a gzip variant next to every compressible artifact and records both in the manifest. The runtime negotiates them through `Accept-Encoding` (`br`, then `gzip`, then identity), sets `Vary: Accept-Encoding`, and gives each representation its own ETag, so conditional requests keep working. Rendered documents and client-navigation payloads are compressed per request with gzip, because their bytes are not known at build time. Measured on a real app: 825 KB of page assets and a 67 KB document go out as 198 KB and 10.5 KB, and slow-4G LCP drops from 4.5 s to 1.7 s.

Compressing again in the HTTP server, CDN, or reverse proxy is unnecessary; leave it alone or let it pass the encoded bytes through. Import long-lived assets through Vite when possible so they receive hashed immutable URLs; files copied from `public/` keep stable URLs, revalidate by default, and are served uncompressed.

Track compressed transfer bytes, request count, LCP, CLS, and hydration time under network and CPU throttling; local uncompressed load time is not a useful production browser metric.

## Go application plugins

Attach `AppPlugin`s, custom `Limits`, or a structured `Logger` in `app/server.go` via `Configure`:

```go
// app/server.go
package app

import "github.com/3-lines-studio/bifrost"

func Configure(cfg *bifrost.Config) {
	cfg.AppPlugins = append(cfg.AppPlugins, observability)
}
```

```go
type AppPlugin interface {
    Name() string
    Register(*bifrost.AppRegistry) error
}
```

`AppPlugin`s register once during startup. They add validated page routes, standard Go middleware, typed error handling, asset headers, and runtime observation hooks. Frontend transforms belong to Vite. There is no global Go registry or generic event bus.

## Guarantees

- Standard `http.ServeMux` patterns and path values.
- Props are encoded once and safely embedded for hydration.
- Immutable startup model and strict stale-manifest checks; Vite manifests are authoritative, and Go hashes but never renames Vite output.
- Tailwind, React Compiler, Vite aliases, linked workspace packages, virtual modules, CSS Modules, assets, and shared client/SSR chunks are covered by integration tests.
- Static and client requests do no render work; SSR streams head and body frames over a Unix socket, without HTTP between Go and Bun.
- Isolated renderer workers with bounded concurrency and queue, readiness checks, and restart after transport failure.
- The extracted renderer runtime is cached and reused across starts; stale builds are pruned after a week.
- Queueing is bounded by time, not by an instant reject: a request waits up to two seconds for renderer capacity and then returns 503 with `Retry-After`.
- `--host-bun` (the build default) keeps the renderer out of the app binary, and `BIFROST_RENDERER_SOCKET` lets several app processes share one warm renderer.
- End-to-end request cancellation through Go, Bun, and React streams.
- Required build failures fail the whole build.

## Deploy

See [DEPLOY.md](DEPLOY.md) for artifact sizes, environment variables, readiness, saturation, containers, and the bee setup.

## Platforms

Linux amd64 and arm64 production, containers, and macOS development. Windows is not supported.

## Rust + Svelte (and React / SolidJS)

Bifrost also ships an Axum-native Rust App Router runtime (`rust/crates/bifrost`) and a standalone Rust CLI (`rust/crates/bifrost-cli`, zero Go required) under [rust/](rust/README.md), sharing the exact same Schema 5 build protocol, Vite pipeline, Svelte/React/Solid view layers, Bun IPC renderer, and Dockerless `--oci` packager:

```sh
cargo install --path rust/crates/bifrost-cli
bifrost init ./myapp
cd myapp
bun install
bifrost dev .
```

See [rust/README.md](rust/README.md) and [rust/examples/svelte-app-router](rust/examples/svelte-app-router/src/main.rs).

## Advanced: low-level programmatic API

99% of applications should use the file-based App Router (`app/`) above — it handles layouts, nested error/loading/not-found boundaries, client-side navigation, typegen, `route.go`/`route.rs` APIs, middleware, readiness checks, Markdown resolution, and binary compilation automatically.

The underlying programmatic runtime (`bifrost.New` / `bifrost.Server` / `bifrost.Static` / `bifrost.Client` in Go, or `Bifrost::builder()` in Rust) is the low-level engine targeted by the App Router code generator. Only use it directly in advanced embedding scenarios where a file-based `app/` entrypoint cannot own `main` (for example, embedding Bifrost inside a Wails desktop host — see [example/wails](example/wails/README.md)).

## Checks

```sh
make check # test race vet, the App Router release gate, and the App Router demo
make gate # only the App Router release gate
make integration
make dev-integration
make reproducible
make bench
make throughput
make rust-test
make rust-clippy
make rust-integration
```

The integration scripts serve on `127.0.0.1:8080`, `:8081` and `:8082`. Set `BIFROST_TEST_PORT` to move the whole range, for example `BIFROST_TEST_PORT=8090 make integration` when 8080 is taken.

See [DESIGN.md](DESIGN.md), [QUESTIONNAIRE.md](QUESTIONNAIRE.md), and [IMPLEMENTATION.md](IMPLEMENTATION.md) for the model, decisions, completed scope, and measured limits.
