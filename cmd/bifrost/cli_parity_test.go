package main

import (
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"testing"
)

func TestCLIParityGoVsRustAndCommentStripping(t *testing.T) {
	t.Cleanup(func() { useFramework(t.TempDir()) })
	tmp := t.TempDir()
	appDir := filepath.Join(tmp, "app")
	for _, sub := range []string{
		"",
		"posts/slug_",
		"docs/slug__",
		"marketing~/about",
		"api/health",
	} {
		if err := os.MkdirAll(filepath.Join(appDir, sub), 0o755); err != nil {
			t.Fatal(err)
		}
	}

	write := func(rel, content string) {
		t.Helper()
		if err := os.WriteFile(filepath.Join(tmp, rel), []byte(content), 0o644); err != nil {
			t.Fatal(err)
		}
	}

	write("package.json", `{"dependencies":{"svelte":"^5.0.0"}}`)
	write("Cargo.toml", "[package]\nname = \"parity-fixture\"\nversion = \"0.1.0\"\nedition = \"2024\"\n")
	write("app/layout.svelte", "<script>\n/*\nexport function Head() { return null; }\n*/\nlet { children } = $props();\n</script>{@render children()}\n")
	write("app/page.svelte", "<h1>Home</h1>\n")
	write("app/page.rs", `
/*
pub const MODE: &str = "static";
pub async fn static_pages() -> Vec<String> { vec![] }
*/
// pub const CACHE: &str = "public, max-age=999";
pub async fn load(_ctx: bifrost::Ctx) -> bifrost::LoaderResult<serde_json::Value> {
    Ok(serde_json::json!({"ok": true}))
}
`)
	write("app/posts/slug_/page.svelte", "<h1>Post</h1>\n")
	write("app/posts/slug_/middleware.rs", "pub async fn middleware() {}\n")
	write("app/docs/slug__/page.svelte", "<h1>Docs</h1>\n")
	write("app/marketing~/about/page.svelte", "<h1>About</h1>\n")
	write("app/api/health/route.rs", `
/*
pub async fn delete() {}
*/
// pub async fn post() {}
pub async fn get() {}
`)

	// 1. Verify Go CLI ignores commented-out MODE/static_pages/delete/post
	goPrepared, err := prepareRustAppRouter(tmp, appDir, 0, 0)
	if err != nil {
		t.Fatalf("Go prepareRustAppRouter failed: %v", err)
	}
	goRows := goPrepared.routeRows()
	foundGet := false
	for _, row := range goRows {
		if strings.Contains(row.pattern, "DELETE") || strings.Contains(row.pattern, "POST") {
			t.Fatalf("Go CLI was fooled by commented-out route method: %+v", row)
		}
		if row.pattern == "GET /api/health" {
			foundGet = true
		}
	}
	if !foundGet {
		t.Fatalf("Go CLI missed GET /api/health in rows: %+v", goRows)
	}

	// 2. Verify Rust CLI produces matching route table and also ignores comments
	repoRoot, err := filepath.Abs("../..")
	if err != nil {
		t.Fatal(err)
	}
	rustDir := filepath.Join(repoRoot, "rust")
	cmd := exec.Command("cargo", "run", "--quiet", "--bin", "bifrost", "--", "routes", tmp)
	cmd.Dir = rustDir
	out, err := cmd.CombinedOutput()
	if err != nil {
		t.Fatalf("Rust CLI `bifrost routes` failed: %v\n%s", err, string(out))
	}
	rustOutput := string(out)

	for _, mustContain := range []string{
		"/{$}",
		"/posts/{slug}",
		"/docs/{slug...}",
		"/about",
		"GET /api/health",
		"/posts/{slug}/*",
	} {
		if !strings.Contains(rustOutput, mustContain) {
			t.Errorf("Rust CLI routes output missing %q:\n%s", mustContain, rustOutput)
		}
	}
	for _, mustNotContain := range []string{
		"DELETE /api/health",
		"POST /api/health",
		"static",
	} {
		if strings.Contains(rustOutput, mustNotContain) {
			t.Errorf("Rust CLI was fooled by commented-out code (%q):\n%s", mustNotContain, rustOutput)
		}
	}

	// Verify Go generated app_router.rs and Rust CLI agree on routes
	goGenBytes, err := os.ReadFile(filepath.Join(tmp, ".bifrost/app/app_router.rs"))
	if err != nil {
		t.Fatal(err)
	}
	goGen := string(goGenBytes)
	for _, pat := range []string{"\"/{$}\"", "\"/posts/{slug}\"", "\"/docs/{slug...}\"", "\"/about\""} {
		if !strings.Contains(goGen, pat) {
			t.Errorf("generated app_router.rs missing route %s", pat)
		}
	}
}
