package main

import (
	"os"
	"path/filepath"
	"strings"
	"testing"

	"github.com/3-lines-studio/bifrost/internal/view"
)

func TestPrepareRustAppRouterGeneratesEntryAndValidatesConflicts(t *testing.T) {
	t.Cleanup(func() {
		viewLayer = view.Default()
		viewStyles = viewLayer.Names()
	})
	root := t.TempDir()
	mustWrite := func(rel, content string) {
		t.Helper()
		full := filepath.Join(root, filepath.FromSlash(rel))
		if err := os.MkdirAll(filepath.Dir(full), 0o755); err != nil {
			t.Fatal(err)
		}
		if err := os.WriteFile(full, []byte(content), 0o644); err != nil {
			t.Fatal(err)
		}
	}

	mustWrite("Cargo.toml", "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2024\"\n")
	mustWrite("package.json", `{"dependencies":{"svelte":"^5.0.0"}}`)
	mustWrite("app/layout.svelte", `<script>let { children } = $props();</script>{@render children?.()}`)
	mustWrite("app/not-found.svelte", `<main>404</main>`)
	mustWrite("app/error.svelte", `<main>500</main>`)
	mustWrite("app/page.svelte", `<main>home</main>`)
	mustWrite("app/page.rs", "#[derive(serde::Serialize, bifrost::TS)]\n#[ts(crate = \"bifrost::ts_rs\")]\npub struct HomeProps { pub name: String }\npub async fn load(_req: axum::extract::Request) -> Result<bifrost::PageData<HomeProps>, bifrost::LoaderError> { todo!() }\npub const CACHE: &str = \"public, s-maxage=30\";\n")
	mustWrite("app/server.rs", "pub fn configure(r: axum::Router) -> axum::Router { r }\n")
	mustWrite("app/about/page.svelte", `<main>about</main>`)
	mustWrite("app/about/page.rs", "pub const MODE: &str = \"static\";\n")
	mustWrite("app/api/items/route.rs", "pub async fn get() {}\npub async fn post() {}\n")
	mustWrite("app/middleware.rs", "pub async fn middleware(req: axum::extract::Request, next: axum::middleware::Next) -> axum::response::Response { next.run(req).await }\n")

	routeRoot, ok := isRustAppRouter(root)
	if !ok {
		t.Fatal("expected isRustAppRouter to detect app/")
	}
	prepared, err := prepareRustAppRouter(root, routeRoot, 2, 32)
	if err != nil {
		t.Fatal(err)
	}
	if prepared.Output != filepath.Join(root, ".bifrost", "app", "build") {
		t.Fatalf("unexpected output dir %q", prepared.Output)
	}
	entry, err := os.ReadFile(filepath.Join(root, ".bifrost", "app", "app_router.rs"))
	if err != nil {
		t.Fatal(err)
	}
	text := string(entry)
	for _, want := range []string{
		`include_dir::include_dir!("$CARGO_MANIFEST_DIR/.bifrost/app/build")`,
		`.render_concurrency(2)`,
		`.render_queue(32)`,
		`.with_cache("public, s-maxage=30")`,
		`.with_props_type::<__bifrost_page_`,
		`__bifrost_server::configure(router)`,
		`bifrost::redirect_trailing_slash`,
		`bifrost::app_router::enrich_static_pages`,
		`bifrost::app_router::not_found_page`,
		`.route("/api/items", axum::routing::MethodRouter::new().get(`,
		`.post(`,
		`axum::middleware::from_fn(`,
		`bifrost::serve(app.resolve_markdown(router))`,
	} {
		if !strings.Contains(text, want) {
			t.Fatalf("generated app_router.rs missing %q:\n%s", want, text)
		}
	}

	// Verify GET conflict with page.svelte is rejected
	mustWrite("app/about/route.rs", "pub async fn get() {}\n")
	if _, err := prepareRustAppRouter(root, routeRoot, 0, 0); err == nil || !strings.Contains(err.Error(), "conflicts with page.svelte") {
		t.Fatalf("expected GET conflict error, got %v", err)
	}
}

func TestPrepareRustAppRouterMixesReactAndSvelte(t *testing.T) {
	t.Cleanup(func() { useFramework(t.TempDir()) })
	root := t.TempDir()
	mustWrite := func(rel, content string) {
		t.Helper()
		full := filepath.Join(root, filepath.FromSlash(rel))
		if err := os.MkdirAll(filepath.Dir(full), 0o755); err != nil {
			t.Fatal(err)
		}
		if err := os.WriteFile(full, []byte(content), 0o644); err != nil {
			t.Fatal(err)
		}
	}

	mustWrite("Cargo.toml", "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2024\"\n")
	mustWrite("package.json", `{"dependencies":{"react":"19.2.4","react-dom":"19.2.4","svelte":"^5.0.0"}}`)
	mustWrite("app/page.tsx", "export default function Page() { return <h1>React</h1> }\n")
	mustWrite("app/about/page.svelte", "<h1>Svelte</h1>\n")

	routeRoot, ok := isRustAppRouter(root)
	if !ok {
		t.Fatal("expected mixed Rust App Router detection")
	}
	if _, err := prepareRustAppRouter(root, routeRoot, 0, 0); err != nil {
		t.Fatal(err)
	}
	entry, err := os.ReadFile(filepath.Join(root, ".bifrost", "app", "app_router.rs"))
	if err != nil {
		t.Fatal(err)
	}
	text := string(entry)
	if !strings.Contains(text, `.framework("react")`) || !strings.Contains(text, `.with_framework("svelte")`) {
		t.Fatalf("generated app_router.rs missing mixed framework wiring:\n%s", text)
	}
}
