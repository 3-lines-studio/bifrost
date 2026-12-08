package builder

import (
	"os"
	"path/filepath"
	"regexp"
	"slices"
	"strings"
	"testing"

	"github.com/3-lines-studio/bifrost/internal/protocol"
	"github.com/3-lines-studio/bifrost/internal/view"
)

func TestNavigationRouteTableMatchesClientPatterns(t *testing.T) {
	root := t.TempDir()
	output := t.TempDir()
	if err := os.Mkdir(filepath.Join(output, "entries"), 0o755); err != nil {
		t.Fatal(err)
	}
	for _, name := range []string{"a.tsx", "b.tsx", "c.tsx", "d.tsx"} {
		if err := os.WriteFile(filepath.Join(root, name), []byte("export function Page() { return null }"), 0o644); err != nil {
			t.Fatal(err)
		}
	}
	describe := protocol.DescribeResult{Spec: protocol.Spec{Routes: []protocol.RouteSpec{
		{Pattern: "/posts/{slug}", View: "a.tsx", Kind: "server", Navigation: true},
		{Pattern: "/posts/new", View: "b.tsx", Kind: "server", Navigation: true},
		{Pattern: "/docs/{rest...}", View: "c.tsx", Kind: "server", Navigation: true},
		{Pattern: "GET /explicit", View: "d.tsx", Kind: "server", Navigation: true},
	}}}
	plans, _, client, err := planViews(describe, output, map[string][]string{"/posts/{slug}": {"post-id"}}, view.Default())
	if err != nil {
		t.Fatal(err)
	}
	if err := writeEntries(root, output, plans, client, "", view.Default()); err != nil {
		t.Fatal(err)
	}
	router, err := os.ReadFile(filepath.Join(output, "entries", "navigation.tsx"))
	if err != nil {
		t.Fatal(err)
	}
	matches := regexp.MustCompile(`new RegExp\(("[^"]+")\)`).FindAllStringSubmatch(string(router), -1)
	patterns := make([]string, 0, len(matches))
	for _, match := range matches {
		patterns = append(patterns, match[1])
	}
	want := []string{`"^/posts/new$"`, `"^/posts/([^/]+)$"`, `"^/docs/(.*)$"`}
	if !slices.Equal(patterns, want) {
		t.Fatalf("patterns = %v, want %v", patterns, want)
	}
	if !strings.Contains(string(router), `params: ["post-id"]`) {
		t.Fatalf("router lost the parameter names: %s", router)
	}
	if strings.Contains(string(router), "explicit") {
		t.Fatalf("router matched an unsupported pattern: %s", router)
	}
}

func TestNavigationEntriesShareRouterAndLazyViews(t *testing.T) {
	root := t.TempDir()
	output := t.TempDir()
	if err := os.Mkdir(filepath.Join(output, "entries"), 0o755); err != nil {
		t.Fatal(err)
	}
	for _, name := range []string{"a.tsx", "b.tsx", "plain.tsx"} {
		if err := os.WriteFile(filepath.Join(root, name), []byte("export function Page() { return null }"), 0o644); err != nil {
			t.Fatal(err)
		}
	}
	resolvedRoot, err := filepath.EvalSymlinks(root)
	if err != nil {
		t.Fatal(err)
	}
	describe := protocol.DescribeResult{Spec: protocol.Spec{Routes: []protocol.RouteSpec{
		{Pattern: "/a", View: "a.tsx", Kind: "server", Navigation: true},
		{Pattern: "/b", View: "b.tsx", Kind: "server", Navigation: true},
		{Pattern: "/plain", View: "plain.tsx", Kind: "server"},
		{Pattern: "/same-source", View: "a.tsx", Kind: "server"},
	}}}
	plans, routes, _, err := planViews(describe, output, nil, view.Default())
	if err != nil {
		t.Fatal(err)
	}
	if routes["/a"] == routes["/same-source"] {
		t.Fatal("navigation and document entries shared an ID")
	}
	if err := writeEntries(root, output, plans, nil, "", view.Default()); err != nil {
		t.Fatal(err)
	}
	router, err := os.ReadFile(filepath.Join(output, "entries", "navigation.tsx"))
	if err != nil {
		t.Fatal(err)
	}
	if !strings.Contains(string(router), `import("`+filepath.Join(resolvedRoot, "a.tsx")+`")`) || !strings.Contains(string(router), `import("`+filepath.Join(resolvedRoot, "b.tsx")+`")`) || strings.Contains(string(router), "plain.tsx") {
		t.Fatalf("router = %s", router)
	}
	api, err := os.ReadFile(filepath.Join(output, "entries", "navigation-api.ts"))
	if err != nil {
		t.Fatal(err)
	}
	for _, expected := range []string{"export async function navigate", "export async function refresh", "export function setRouter"} {
		if !strings.Contains(string(api), expected) {
			t.Fatalf("navigation API lacks %q", expected)
		}
	}
	if !strings.Contains(string(router), `import { setRouter } from "./navigation-api.ts"`) {
		t.Fatal("router does not use the shared navigation API")
	}
	for _, plan := range plans {
		entry, err := os.ReadFile(plan.ClientFile)
		if err != nil {
			t.Fatal(err)
		}
		if strings.Contains(string(entry), "start(page)") != plan.Navigation {
			t.Fatalf("entry = %s", entry)
		}
	}
}

func TestWriteNavigationEmitsAPIFilesWithoutNavigationRoutes(t *testing.T) {
	root := t.TempDir()
	output := t.TempDir()
	if err := os.Mkdir(filepath.Join(output, "entries"), 0o755); err != nil {
		t.Fatal(err)
	}
	fw, err := view.For("svelte")
	if err != nil {
		t.Fatal(err)
	}
	plans := []viewPlan{{ID: "v0", Source: "page.svelte", Mode: "client", Navigation: false}}
	if err := writeNavigation(root, output, plans, nil, fw); err != nil {
		t.Fatal(err)
	}
	if _, err := os.Stat(filepath.Join(output, "entries", "navigation-api.svelte")); err != nil {
		t.Fatalf("expected navigation-api.svelte: %v", err)
	}
	if _, err := os.Stat(filepath.Join(output, "entries", "navigation.tsx")); !os.IsNotExist(err) {
		t.Fatalf("expected no navigation.tsx when no routes enable navigation, got err=%v", err)
	}
}
