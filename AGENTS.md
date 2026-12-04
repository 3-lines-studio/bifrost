# Bifrost Agent Instructions

## Always use the App Router (`app/`)

When creating, modifying, or explaining a Bifrost application (Go or Rust):

1. **ALWAYS use the file-based App Router under `app/`.**
2. **NEVER use the classic / programmatic router** unless the user explicitly asks for low-level manual wiring (such as embedding Bifrost inside Wails or a pre-existing custom host binary).
   - **DO NOT** pass `--classic` to `bifrost init`.
   - **DO NOT** create a manual `main.go` calling `bifrost.New(...)`, `bifrost.Server(...)`, `bifrost.Static(...)`, `bifrost.Client(...)`, `app.Register(...)`, or `bifrost.Building()`.
   - **DO NOT** create `zz_bifrost_gen.go` or a `pages/` directory.
   - **DO NOT** replace `src/main.rs` (`include!("../.bifrost/app/app_router.rs");`) with manual `Bifrost::builder()` route declarations in Rust projects.
3. **Why:** `bifrost dev` and `bifrost build` automatically discover the `app/` directory, generate the server entrypoint (`.bifrost/app/main.go` or `.bifrost/app/app_router.rs`), generate TypeScript types (`.bifrost/types.d.ts`), wire nested layouts/templates/loading/error/not-found boundaries, SPA client-side navigation, `route.go`/`route.rs` API endpoints, middleware, `/_bifrost/ready`, Markdown resolution, and single-binary compilation.

## App Router Quick Reference

### Scaffolding & CLI

- Go (React default, or `--framework solid|svelte`):
  ```sh
  go run github.com/3-lines-studio/bifrost/cmd/bifrost init ./myapp
  cd myapp
  go tool bifrost dev .
  go tool bifrost build .
  go tool bifrost routes .
  ```
- Rust (Svelte default, or `--framework react|solid`):
  ```sh
  bifrost init ./myapp
  cd myapp
  bun install
  bifrost dev .
  bifrost build .
  bifrost routes .
  ```

### Folder & Route Naming

Do not use `[slug]`, `[...slug]`, or `(group)` folders (Go cannot import paths with brackets/parentheses):

- `app/posts/page.tsx` (or `page.svelte`) → `/posts`
- `app/posts/slug_/page.tsx` → `/posts/{slug}` (trailing `_` = dynamic segment)
- `app/docs/slug__/page.tsx` → `/docs/{slug...}` (trailing `__` = catch-all segment)
- `app/marketing~/about/page.tsx` → `/about` (trailing `~` = route group, omitted from URL)
- `app/_components/Card.tsx` → private folder (never routed; note: shared Go packages should live in a normal folder like `app/store` or `internal/`, not `_...`, because Go tools ignore `_` directories)

### Special Files under `app/`

| File | Purpose |
| --- | --- |
| `page.tsx` / `page.svelte` | Route view (`Page` or default export). Optional `Head`, `metadata`, or `generateMetadata(props)`. Only `page.*` may export `Head`. |
| `layout.tsx` / `layout.svelte` | Nested layout (`Layout` or default export); persists across SPA navigations. |
| `template.tsx` / `template.svelte` | Like layout, but remounts on every navigation. |
| `loading.tsx` / `loading.svelte` | Loading UI shown during route navigation. |
| `error.tsx` / `error.svelte` | Error boundary receiving `error` and `reset`. |
| `not-found.tsx` / `not-found.svelte` | 404 boundary for the directory subtree. |
| `page.go` / `page.rs` | Optional loader (`Load` / `load`), static generator (`Static` / `static_pages`), `Mode` / `MODE` (`"server" \| "static" \| "client"`), and `Cache` / `CACHE`. |
| `layout.rs` | (Rust) Optional shared layout loader (`pub async fn load`) whose props merge into child server pages. |
| `route.go` / `route.rs` | HTTP API handlers (`Get`, `Post`, `Put`, `Patch`, `Delete`, `Head`, `Options` in Go; lowercase in Rust). |
| `middleware.go` / `middleware.rs` | Directory-scoped middleware wrapping all pages and APIs below it. |
| `server.go` / `server.rs` | Root-only hooks: `Configure` (plugins/limits/logger in Go; `configure_builder(Builder)` for plugins/hooks/limits and `configure(Router)` in Rust) and `Serve` / `serve`. |
| `commands/` | (Go & Rust, project root) Optional `Run(ctx, args) (bool, error)` in Go or `run(args: &[String]) -> Result<bool, ...>` (`commands/mod.rs` / `commands.rs`) in Rust for one-off CLI subcommands in the same binary. |
| `public/` | Static files served verbatim at `/`. |

### Client Navigation & Types

- Use standard `<a href="...">` or import `Link`, `Form`, `navigate`, `replace`, `refresh`, `submit`, `usePathname`, `useParams`, `useSearchParams`, `useRouter` from `virtual:bifrost/navigation`.
- Import `href` and `routes` from `virtual:bifrost/routes`.
- Reference examples:
  - Go App Router: `example/app-router-demo/`
  - Rust App Router: `rust/examples/svelte-app-router/`
