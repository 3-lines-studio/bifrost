# Bifrost for Rust (`rust/`)

Serve Vite-built **Svelte 5** (plus React and SolidJS) pages from an ordinary **Axum** application, with Bun SSR behind a pluggable `Renderer` trait, static prerendering, single-binary asset embedding, Markdown resolution, observability hooks, systemd socket activation, scale-to-zero idle shutdown, and Dockerless OCI packaging.

Zero Go required: `rust/crates/bifrost-cli` provides the native Rust `bifrost` CLI (`init`, `routes`, `dev`, `build`, `version`).

## Install the Rust CLI

```sh
cargo install --path rust/crates/bifrost-cli
```

## Quick start

Scaffold a new Rust + Svelte 5 App Router project (or pass `--framework react|solid`):

```sh
bifrost init ./myapp
cd myapp
bun install
bifrost dev .
```

Pass `--classic` for the explicit Axum builder router instead of the file-based App Router:

```sh
bifrost init --classic ./myapp
```

> Note: the Go CLI also supports Rust projects via `bifrost init --lang rust` and Cargo auto-detection.

## App Router conventions (`app/`)

- `app/layout.svelte` — shared nested layouts (state preserved across client navigations via `virtual:bifrost/navigation`)
- `app/**/page.svelte` — route view (`<svelte:head>`, `export const metadata`, or `export function generateMetadata(props)`)
- `app/**/page.rs` — optional Rust loader / static generator / mode / cache:
  - `pub async fn load(req: axum::extract::Request) -> Result<bifrost::PageData<T>, bifrost::LoaderError>`
  - `pub async fn static_pages() -> Result<Vec<bifrost::StaticPage>, bifrost::Error>`
  - `pub const MODE: &str = "static" | "client" | "server";`
  - `pub const CACHE: &str = "public, s-maxage=60";`
- `app/**/route.rs` — Axum API handlers (`pub async fn get|post|put|patch|delete|head|options`)
- `app/**/middleware.rs` — directory-scoped Axum middleware (`pub async fn middleware(req: Request, next: Next) -> Response`)
- `app/**/not-found.svelte` & `app/**/error.svelte` — 404 and error boundaries
- Dynamic segments use `slug_/` (`/{slug}`) and catch-all segments use `slug__/` (`/{slug...}`), matching Bifrost Go.

## Classic Router + Typegen (`bifrost::TS`)

```rust
use axum::routing::get;
use axum::{Json, Router};
use bifrost::{Bifrost, PageData, TS};
use include_dir::{include_dir, Dir};
use serde::Serialize;

static ASSETS: Dir<'_> = include_dir!("$CARGO_MANIFEST_DIR/.bifrost");

#[derive(Serialize, TS)]
#[ts(crate = "bifrost::ts_rs")]
struct HomeProps {
    name: String,
}

// `server_typed` automatically emits `bifrost.d.ts` with `PageProps<"/{$}">` for Svelte.
```

See [examples/svelte-basic](examples/svelte-basic/src/main.rs) and [examples/svelte-app-router](examples/svelte-app-router/src/main.rs).

## Commands & Checks

```sh
bifrost routes ./rust/examples/svelte-app-router
bifrost dev ./rust/examples/svelte-app-router
bifrost build ./rust/examples/svelte-app-router
bifrost build --oci ./app.tar --oci-ref myapp:latest ./rust/examples/svelte-app-router
```

From the repository root:

```sh
make rust-test         # cargo test across rust/ workspace
make rust-clippy       # cargo clippy --all-targets -- -D warnings
make rust-integration  # Playwright Chromium E2E (SSR, Svelte 5 hydration, client nav, boundaries, static)
```
