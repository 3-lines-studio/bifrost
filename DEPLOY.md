# Deploy

Bifrost deploys as one Go binary plus a Bun process that renders Server pages. The build machine needs Bun, Vite and `node_modules`; the host needs the binary and, unless the app embeds Bun, a `bun` executable.

## What you ship

| App | Binary | Bun on the host |
| --- | --- | --- |
| App Router, default build | 9.4 MB | yes |
| App Router, `--embed-bun` | 118 MB | no |
| Classic router, Server routes, `--embed-bun` | 118 MB | no |
| Classic router, only Static and Client routes | 9 MB | no |

App Router pages default to Server rendering, so a dynamic App Router deploy carries the renderer (either `bun` on the host or `--embed-bun`). Pages that export `Static` or `const Mode = "static"` / `"client"` in `page.go` prerender at build time or mount on the client; an app with only Static and Client routes never starts Bun at runtime.

## Build

```sh
go tool bifrost build .
go tool bifrost build --target linux/amd64 .
go tool bifrost build --target linux/arm64 --oci app.tar --oci-ref registry.example.com/site:v1 .
go tool bifrost build --asset-base https://cdn.example.com .
go tool bifrost build --export ./out .
```

For the App Router this writes `.bifrost/bifrost-app`: the deployable binary, built with `-trimpath -buildvcs=false -ldflags=-s -w`. For the classic router it writes `.bifrost` and the generated `zz_bifrost_gen.go`, and you run `CGO_ENABLED=0 go build -trimpath -ldflags='-s -w' -o app .` yourself.

- `--target linux/amd64|linux/arm64` cross-compiles cleanly from macOS or Linux: the `describe` and `generate` phases stay native to the build host, while the final Go binary (and `--embed-bun` renderer) targets the requested platform with `CGO_ENABLED=0`.
- `--asset-base https://cdn.example.com` prefixes `/_bifrost/dist/` asset URLs in Vite and the emitted HTML so immutable build assets can be served from Cloudflare R2 or a CDN (`BIFROST_ASSET_BASE` can also override the origin at runtime).
- `--export ./out` exports a Static/Client-only app to a static hosting directory (`index.html`, `<route>/index.html`, `_bifrost/dist/*`, `public/*`, and `_headers` with one-year immutable caching), ready for Cloudflare Pages, Workers Static Assets, R2, or S3.
- `--oci app.tar` packages a standards-compliant OCI + Docker-loadable image archive directly from Go with no local Docker daemon required. Static/Client-only and `--embed-bun` apps build from `scratch`; host-Bun Server apps layer your ~9 MB binary on top of `--oci-base` (`oven/bun:1-slim` by default, with base blobs cached locally). The same image runs web (`/app/app`), Go workers (`/app/app worker`), sidecars (`/app/app sidecar`), and migrations (`/app/app migrate`) via `commands/`.

`--embed-bun` compiles Bun into the binary and removes the Bun dependency. Keep the default for hosts or OCI images where Bun is available: the app layer stays ~9.4 MB instead of 118 MB.

The build needs Go 1.27 or newer and `bun` plus `node_modules`, because Vite and the Static prerender run there. Run `bun install --frozen-lockfile` first in CI. Those are build-only: the runtime image needs neither.

## Run

```sh
BIFROST_BUN=/usr/local/bin/bun .bifrost/bifrost-app
```

| Variable | Use |
| --- | --- |
| `BIFROST_ADDR` | Listen address, `:8080` by default. |
| `BIFROST_ASSET_BASE` | Optional external CDN base URL for `/_bifrost/dist/` assets (overrides manifest `assetBase`). |
| `BIFROST_BUN` | `bun` executable for the renderer. Falls back to `PATH`. |
| `BIFROST_IDLE_TIMEOUT` | Exit after this long without connections, for socket-activated stacks. |
| `LISTEN_FDS` / `LISTEN_PID` | systemd socket activation. `bifrost.Serve` serves the inherited socket. |
| `BIFROST_RENDERER_SOCKET` | Attach to a renderer owned by a supervisor instead of starting one. |
| `BIFROST_RUNTIME_SCRIPT` | Publish the extracted renderer script at this path for that supervisor. |

`bifrost.Serve` installs the idle shutdown and the inherited socket, and generated App Router mains use it.

## Health and readiness

`GET /_bifrost/ready` answers without rendering a page: 204 when the renderer is reachable, 503 when it is not. Use it as the health path; a static route exercises less.

## Saturation

A Server page waits up to two seconds for renderer capacity. Past that wait the app answers 503 with `Retry-After: 1`, so a burst degrades instead of failing at the first full queue.

A small page renders in about 32 us and one renderer worker holds about 20 MB of RSS at rest, 55 MB under load. Two workers served 60k requests per second on a Ryzen 5 9600X with p99 at 116 us idle; the process that renders is CPU-bound, so raise workers with cores and memory, not with traffic alone. `RenderConcurrency` (App Router: `bifrost build --render-concurrency N`) sets the count.

## Renderer runtime cache

The build artifacts extract to `$XDG_CACHE_HOME/bifrost/bifrost-runtime-<build id>` (or the OS cache directory) on first start and are reused afterwards; stale directories are pruned after seven days. The directory must be writable: on a read-only filesystem, point `XDG_CACHE_HOME` at a writable path. With the host Bun the extraction is under 1 MB; with `--embed-bun` it is about 105 MB, once per build id.

## Containers

```dockerfile
FROM oven/bun:1.4.4-slim
COPY .bifrost/bifrost-app /app/app
ENV BIFROST_ADDR=:8080 XDG_CACHE_HOME=/tmp
EXPOSE 8080
ENTRYPOINT ["/app/app"]
```

Pin the image tag to the Bun version the app was built against, and build in an earlier stage where Vite and `node_modules` exist.

## bee

[bee](https://github.com/3-lines-studio/bee) is the deployment target Bifrost is tuned for: a native Go binary on systemd, with no Dockerfile and no registry.

```yaml
name: site
host: vultr-1
runtime: go
main: .
domains:
  - site.example.com
web:
  health_path: /_bifrost/ready
  scale_to_zero: 2m
```

- bee runs `go tool bifrost build`, needs `bun` and `node_modules`, and installs Bun on the host with `bee host setup`.
- The build defaults to the host Bun, so the artifact stays around 9 MB.
- bee sets `BIFROST_ADDR`, `BIFROST_BUN`, `BIFROST_RENDERER_SOCKET` and `BIFROST_RUNTIME_SCRIPT` per slot, and keeps one warm renderer alive while the app sleeps, so a wake skips the Bun boot.
- `web.scale_to_zero` stops the app after the idle window; a systemd socket holds the port and wakes it on the next request.
- `bifrost.render_concurrency` sets the renderer worker count; it defaults to one when `scale_to_zero` is set.

## Limits

- Linux amd64 and arm64. Windows is not supported; the renderer process model needs Unix sockets.
- The renderer is a subprocess. Platforms that cannot spawn one, like edge runtimes, cannot run App Router pages.
- Build on Linux against a libc the host has, or older.
