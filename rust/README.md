# Bifrost for Rust (`rust/`)

Serve Vite-built **Svelte 5** (plus React and SolidJS) pages from an ordinary **Axum** application using Bifrost's file-based **App Router** (`app/`), with Bun SSR behind a pluggable `Renderer` trait, static prerendering, single-binary asset embedding, Markdown resolution, observability hooks, systemd socket activation, scale-to-zero idle shutdown, and Dockerless OCI packaging.

> **Always use the App Router (`app/`).** `src/main.rs` is a single `include!("../.bifrost/app/app_router.rs");` line — `bifrost dev` and `bifrost build` discover routes, loaders, APIs, and middleware under `app/` automatically.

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

> Note: the Go CLI also supports Rust projects via `bifrost init --lang rust` and Cargo auto-detection.

## App Router conventions (`app/`)

```sh
app/
  layout.svelte       # shared root layout (stays mounted across navigations)
  layout.rs           # optional shared layout loader (props merge into child pages)
  page.svelte         # GET /
  page.rs             # optional Rust loader / static generator / mode / cache
  posts/
    slug_/
      page.svelte     # GET /posts/{slug}
      page.rs         # loader for /posts/{slug}
  api/
    health/
      route.rs        # GET /api/health
  middleware.rs       # directory-scoped Axum middleware
  server.rs           # optional configure(Router) / serve(Router) overrides
  not-found.svelte    # 404 boundary
  error.svelte        # error boundary
```

```rust
// app/page.rs
use bifrost::prelude::*;

#[derive(Serialize)]
pub struct HomeProps {
    pub name: String,
}

pub async fn load(ctx: Ctx) -> LoaderResult<HomeProps> {
    let name = ctx.query("name").unwrap_or("World").to_string();
    Ok(HomeProps { name })
}
```

```svelte
<!-- app/page.svelte -->
<script module>
  export const metadata = { title: "Bifrost" };
</script>

<script lang="ts">
  let { name = "World" } = $props();
</script>

<main class="p-6">
  <h1 class="text-2xl font-bold">Hello {name}</h1>
</main>
```

File reference:

- `app/layout.svelte` (or `layout.tsx`) — shared nested layouts (state preserved across client navigations via `virtual:bifrost/navigation`)
- `app/**/layout.rs` — optional Rust layout loader (`pub async fn load(ctx: Ctx) -> LoaderResult<T>` or `Request`), whose props merge down into every server-rendered page below it
- `app/**/page.svelte` (or `page.tsx`) — route view (`<svelte:head>`, `export const metadata`, or `export function generateMetadata(props)`)
- `app/**/page.rs` — optional Rust loader / form action / static generator / mode / cache:
  - `pub (async) fn load(ctx: Ctx) -> LoaderResult<T>` (or `PageData<T>`, or `axum::extract::Request`)
  - `pub async fn action(ctx: Ctx, Form(input): Form<T>) -> impl IntoResponse` — co-located `POST` handler for `<Form method="post">` on the same route URL
  - `pub async fn static_pages() -> Result<Vec<bifrost::StaticPage>, bifrost::Error>`
  - `pub const MODE: &str = "static" | "client" | "server";`
  - `pub const CACHE: &str = "public, s-maxage=60";` or `pub fn cache(req: &axum::extract::Request) -> Option<String>`
- `app/**/route.rs` — Axum API handlers (`pub async fn get|post|put|patch|delete|head|options`)
- `app/**/middleware.rs` — directory-scoped Axum middleware (`pub async fn middleware(req: Request, next: Next) -> Response`), supporting static, dynamic (`slug_/`), and catch-all (`slug__/`) subtrees
- `app/server.rs` — optional root hooks: `pub (async) fn state() -> AppState` (accessible via `ctx.state::<crate::server::AppState>()` and `Extension<AppState>`), `pub fn configure_builder(builder: bifrost::Builder) -> bifrost::Builder` (hooks, `AppPlugin`s, limits, custom renderer), `pub fn configure(router: axum::Router) -> axum::Router`, and/or `pub async fn serve(router: axum::Router) -> Result<(), Box<dyn std::error::Error>>`
- `vite.config.ts` and `svelte.config.js` are optional: when absent, Bifrost auto-configures Svelte/React/Solid + Tailwind from `package.json`.
- `commands/mod.rs` (or `commands.rs` / `src/commands.rs`) — optional one-off CLI subcommands (`pub async fn run(args: &[String]) -> Result<bool, Box<dyn std::error::Error>>` or sync `pub fn run`) executed before starting Bun or the HTTP server
- `app/**/not-found.svelte` & `app/**/error.svelte` — 404 and error boundaries
- Dynamic segments use `slug_/` (`/{slug}`), catch-all segments use `slug__/` (`/{slug...}`), route groups use `group~/`, and private folders use `_name/`, matching Bifrost Go.
- `bifrost build`, `dev`, and `routes` statically extract `pub struct ...Props` into `bifrost.d.ts` (without requiring `#[derive(TS)]`) alongside `.bifrost/types.d.ts` route params.

See [examples/svelte-app-router](examples/svelte-app-router/src/main.rs) for a complete App Router project.

## Commands & Checks

```sh
bifrost routes ./rust/examples/svelte-app-router
bifrost dev ./rust/examples/svelte-app-router
bifrost build ./rust/examples/svelte-app-router
bifrost build --bin-out ./myapp ./rust/examples/svelte-app-router
bifrost build --oci ./app.tar --oci-ref myapp:latest ./rust/examples/svelte-app-router
```

From the repository root:

```sh
make rust-test         # cargo test across rust/ workspace
make rust-clippy       # cargo clippy --all-targets -- -D warnings
make rust-integration  # Playwright Chromium E2E (SSR, Svelte 5 hydration, client nav, boundaries, static)
```

## Advanced: low-level builder API

99% of Rust applications should use the file-based App Router (`app/`) above. `Bifrost::builder()` is the underlying runtime API targeted by the App Router code generator; only call it directly in advanced embedding scenarios where a custom host binary must own `main.rs` and wire Axum routes manually.
