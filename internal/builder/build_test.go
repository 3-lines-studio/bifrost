package builder

import (
	"os"
	"path/filepath"
	"strings"
	"testing"

	"github.com/3-lines-studio/bifrost/internal/protocol"
	"github.com/3-lines-studio/bifrost/internal/renderproc"
	"github.com/3-lines-studio/bifrost/internal/view"
)

func TestPlanViewsDeduplicatesSharedViews(t *testing.T) {
	describe := protocol.DescribeResult{Spec: protocol.Spec{Routes: []protocol.RouteSpec{
		{Pattern: "/a", View: "pages/shared.tsx", Kind: "server"},
		{Pattern: "/b", View: "pages/shared.tsx", Kind: "static"},
		{Pattern: "/client", View: "pages/shared.tsx", Kind: "client"},
	}}}
	plans, routes, _, err := planViews(describe, t.TempDir(), nil, view.Default())
	if err != nil {
		t.Fatal(err)
	}
	if got, want := len(plans), 2; got != want {
		t.Fatalf("plans = %d, want %d", got, want)
	}
	if routes["/a"] != routes["/b"] {
		t.Fatal("server and static routes did not share hydrate view")
	}
	if routes["/a"] == routes["/client"] {
		t.Fatal("hydrate and mount views shared an ID")
	}
}

func TestCollectExternalDevelopmentViewsUsesGeneratedEntries(t *testing.T) {
	root := t.TempDir()
	entry := filepath.Join(root, "entries", "client.tsx")
	if err := os.MkdirAll(filepath.Dir(entry), 0o755); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(entry, []byte("export {}"), 0o644); err != nil {
		t.Fatal(err)
	}
	plan := viewPlan{ID: digest("view"), Source: "pages/app.tsx", Mode: "mount", ClientFile: entry}
	views, files, err := collectExternalDevelopmentViews(root, []viewPlan{plan}, view.Default())
	if err != nil {
		t.Fatal(err)
	}
	if len(views) != 1 || len(files) != 1 || views[0].Client.Entry != files[0] {
		t.Fatalf("views = %+v files = %+v", views, files)
	}
	if files[0].Path != "entries/client.tsx" {
		t.Fatalf("entry path = %q", files[0].Path)
	}
}

func TestViteManifestDependencyTraversal(t *testing.T) {
	manifest := viteManifest{
		"entry.tsx": {File: "assets/entry.js", Name: "entry", IsEntry: true, Imports: []string{"shared.js"}, CSS: []string{"assets/entry.css"}},
		"shared.js": {File: "assets/shared.js", Imports: []string{"base.js"}, CSS: []string{"assets/shared.css"}},
		"base.js":   {File: "assets/base.js"},
	}
	key, _, err := viteEntry(manifest, "entry")
	if err != nil {
		t.Fatal(err)
	}
	imports, styles := viteClientDependencies(manifest, key)
	if strings.Join(imports, ",") != "assets/shared.js,assets/base.js" {
		t.Fatalf("imports = %v", imports)
	}
	if strings.Join(styles, ",") != "assets/entry.css,assets/shared.css" {
		t.Fatalf("styles = %v", styles)
	}
}

func TestFileRefsMatch(t *testing.T) {
	root := t.TempDir()
	filePath := filepath.Join(root, "entry.tsx")
	if err := os.WriteFile(filePath, []byte("one"), 0o644); err != nil {
		t.Fatal(err)
	}
	ref, err := fileRef(root, filePath)
	if err != nil {
		t.Fatal(err)
	}
	if !fileRefsMatch(root, []protocol.FileRef{ref}) {
		t.Fatal("matching file was rejected")
	}
	if err := os.WriteFile(filePath, []byte("two"), 0o644); err != nil {
		t.Fatal(err)
	}
	if fileRefsMatch(root, []protocol.FileRef{ref}) {
		t.Fatal("changed file was accepted")
	}
}

func TestSupportedToolVersions(t *testing.T) {
	if !supportedBunVersion("1.3.14") || supportedBunVersion("1.2.9") || supportedBunVersion("2.0.0") {
		t.Fatal("unexpected Bun version policy")
	}
	if !supportedViteVersion("8.2.1") || supportedViteVersion("7.0.0") {
		t.Fatal("unexpected Vite version policy")
	}
}

func TestReadPackageVersionWalksMonorepoParents(t *testing.T) {
	root := t.TempDir()
	app := filepath.Join(root, "apps", "site")
	packageDir := filepath.Join(root, "node_modules", "vite")
	if err := os.MkdirAll(app, 0o755); err != nil {
		t.Fatal(err)
	}
	if err := os.MkdirAll(packageDir, 0o755); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(packageDir, "package.json"), []byte(`{"version":"8.2.1"}`), 0o644); err != nil {
		t.Fatal(err)
	}
	if got := view.PackageVersion(app, "vite"); got != "8.2.1" {
		t.Fatalf("version = %q", got)
	}
}

func TestCopyPublicRejectsSymlink(t *testing.T) {
	root := t.TempDir()
	if err := os.Mkdir(filepath.Join(root, "public"), 0o755); err != nil {
		t.Fatal(err)
	}
	outside := filepath.Join(t.TempDir(), "secret")
	if err := os.WriteFile(outside, []byte("secret"), 0o644); err != nil {
		t.Fatal(err)
	}
	if err := os.Symlink(outside, filepath.Join(root, "public", "secret")); err != nil {
		t.Fatal(err)
	}
	if _, err := copyPublic(root, t.TempDir()); err == nil || !strings.Contains(err.Error(), "public symlink") {
		t.Fatalf("copy error = %v", err)
	}
}

func TestCopyPublicRejectsServeMuxMetacharacters(t *testing.T) {
	root := t.TempDir()
	if err := os.Mkdir(filepath.Join(root, "public"), 0o755); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(root, "public", "page{x}.txt"), []byte("x"), 0o644); err != nil {
		t.Fatal(err)
	}
	if _, err := copyPublic(root, t.TempDir()); err == nil || !strings.Contains(err.Error(), "URL escaping") {
		t.Fatalf("copy error = %v", err)
	}
}

func TestResolveSourceFileRejectsSymlinkEscape(t *testing.T) {
	root := t.TempDir()
	outside := t.TempDir()
	if err := os.WriteFile(filepath.Join(outside, "page.tsx"), []byte("export function Page() {}"), 0o644); err != nil {
		t.Fatal(err)
	}
	if err := os.Symlink(outside, filepath.Join(root, "pages")); err != nil {
		t.Fatal(err)
	}
	if _, err := resolveSourceFile(root, "pages/page.tsx"); err == nil || !strings.Contains(err.Error(), "escapes source root") {
		t.Fatalf("resolve error = %v", err)
	}
}

func TestGeneratedEmbedSupportsChildOutputDirectory(t *testing.T) {
	root := t.TempDir()
	output := filepath.Join(root, "generated", "web")
	if err := ensureGeneratedEmbed(root, "main", output, true); err != nil {
		t.Fatal(err)
	}
	data, err := os.ReadFile(filepath.Join(root, "zz_bifrost_gen.go"))
	if err != nil {
		t.Fatal(err)
	}
	if !strings.Contains(string(data), "//go:embed all:generated/web") || !strings.Contains(string(data), `fs.Sub(bifrostEmbedded, "generated/web")`) {
		t.Fatalf("bad generated embed:\n%s", data)
	}
}

func TestGeneratedEmbedForBuildPhasesOnlyEmbedsThePlaceholder(t *testing.T) {
	root := t.TempDir()
	output := filepath.Join(root, "generated", "web")
	if err := ensureGeneratedEmbed(root, "main", output, false); err != nil {
		t.Fatal(err)
	}
	data, err := os.ReadFile(filepath.Join(root, "zz_bifrost_gen.go"))
	if err != nil {
		t.Fatal(err)
	}
	if !strings.Contains(string(data), "//go:embed generated/web/embed.placeholder") || strings.Contains(string(data), "all:") {
		t.Fatalf("bad phase embed:\n%s", data)
	}
	if _, err := os.Stat(filepath.Join(output, "embed.placeholder")); err != nil {
		t.Fatal(err)
	}
}

func TestWriteEntriesPassesAbortSignalToReact(t *testing.T) {
	root := t.TempDir()
	if err := os.MkdirAll(filepath.Join(root, "entries"), 0o755); err != nil {
		t.Fatal(err)
	}
	if err := os.MkdirAll(filepath.Join(root, "pages"), 0o755); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(root, "pages", "app.tsx"), []byte("export function Page() {}"), 0o644); err != nil {
		t.Fatal(err)
	}
	plan := viewPlan{
		ID:         digest("view"),
		Source:     "pages/app.tsx",
		Mode:       "hydrate",
		ClientFile: filepath.Join(root, "entries", "client.tsx"),
		ServerFile: filepath.Join(root, "entries", "server.tsx"),
	}
	if err := writeEntries(root, root, []viewPlan{plan}, nil, "", view.Default()); err != nil {
		t.Fatal(err)
	}
	data, err := os.ReadFile(plan.ServerFile)
	if err != nil {
		t.Fatal(err)
	}
	generated := string(data)
	if !strings.Contains(generated, "render(props, signal, options)") || !strings.Contains(generated, "{ signal, onError") {
		t.Fatalf("generated SSR entry does not propagate cancellation:\n%s", generated)
	}
}

func TestWriteEntriesAddsReloadOnlyInDevelopment(t *testing.T) {
	root := t.TempDir()
	if err := os.MkdirAll(filepath.Join(root, "entries"), 0o755); err != nil {
		t.Fatal(err)
	}
	if err := os.MkdirAll(filepath.Join(root, "pages"), 0o755); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(root, "pages", "app.tsx"), []byte("export function Page() {}"), 0o644); err != nil {
		t.Fatal(err)
	}
	plan := viewPlan{
		ID:         digest("view"),
		Source:     "pages/app.tsx",
		Mode:       "mount",
		ClientFile: filepath.Join(root, "entries", "client.tsx"),
	}
	if err := writeEntries(root, root, []viewPlan{plan}, nil, digest("build"), view.Default()); err != nil {
		t.Fatal(err)
	}
	data, err := os.ReadFile(plan.ClientFile)
	if err != nil {
		t.Fatal(err)
	}
	if !strings.Contains(string(data), "/_bifrost/build-id") {
		t.Fatal("development entry has no reload polling")
	}

	if err := writeEntries(root, root, []viewPlan{plan}, nil, "", view.Default()); err != nil {
		t.Fatal(err)
	}
	data, _ = os.ReadFile(plan.ClientFile)
	if strings.Contains(string(data), "/_bifrost/build-id") {
		t.Fatal("production entry contains reload polling")
	}
}

func TestWriteRuntimeScript(t *testing.T) {
	output := t.TempDir()
	ref, err := writeRuntimeScript(output)
	if err != nil {
		t.Fatal(err)
	}
	if ref.Path != "runtime/bifrost-runtime.ts" {
		t.Fatalf("path = %q", ref.Path)
	}
	data, err := os.ReadFile(filepath.Join(output, filepath.FromSlash(ref.Path)))
	if err != nil {
		t.Fatal(err)
	}
	if string(data) != renderproc.RuntimeSource {
		t.Fatal("script does not match the runtime source")
	}
}

func TestGenerateAOTRuntimeSource(t *testing.T) {
	source, err := generateAOTRuntimeSource(renderproc.RuntimeSource, []string{
		"ssr/aaa-server-111.js",
		"ssr/bbb-server-222.js",
	})
	if err != nil {
		t.Fatalf("generateAOTRuntimeSource failed: %v", err)
	}
	for _, want := range []string{
		`import * as m_0 from "../ssr/aaa-server-111.js";`,
		`import * as m_1 from "../ssr/bbb-server-222.js";`,
		`["ssr/aaa-server-111.js", m_0]`,
		`["aaa-server-111.js", m_0]`,
		`["ssr/bbb-server-222.js", m_1]`,
		`staticModules.get(key) ?? staticModules.get(base)`,
	} {
		if !strings.Contains(source, want) {
			t.Fatalf("generated AOT source missing %q", want)
		}
	}
	for _, forbidden := range []string{"node:url", "node:path", "await import("} {
		if strings.Contains(source, forbidden) {
			t.Fatalf("generated AOT source still contains %q", forbidden)
		}
	}
	if _, err := generateAOTRuntimeSource("console.log('drifted')", nil); err == nil {
		t.Fatal("expected error for incompatible runtime template")
	}
}

func TestPruneAOTEmbeddedServerArtifacts(t *testing.T) {
	output := t.TempDir()
	ssrFile := filepath.Join(output, "ssr", "view-server.js")
	if err := os.MkdirAll(filepath.Dir(ssrFile), 0o755); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(ssrFile, []byte("export function render() {}"), 0o644); err != nil {
		t.Fatal(err)
	}
	views := []protocol.BuiltView{
		{
			ID: "abc",
			Server: &protocol.ServerAssets{
				Entry:   protocol.FileRef{Path: "ssr/view-server.js", Hash: "00", Size: 27},
				Imports: []protocol.FileRef{{Path: "ssr/chunks/a.js", Hash: "11", Size: 10}},
			},
		},
	}
	if err := pruneAOTEmbeddedServerArtifacts(output, views); err != nil {
		t.Fatal(err)
	}
	if _, err := os.Stat(filepath.Join(output, "ssr")); !os.IsNotExist(err) {
		t.Fatalf("expected ssr directory to be removed, stat err = %v", err)
	}
	if views[0].Server == nil || views[0].Server.Entry.Path != "ssr/view-server.js" {
		t.Fatal("expected Server.Entry to be preserved as render key")
	}
	if len(views[0].Server.Imports) != 0 {
		t.Fatalf("expected Server.Imports to be cleared, got %v", views[0].Server.Imports)
	}
}
