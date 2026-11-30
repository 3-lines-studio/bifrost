package builder

import (
	"archive/tar"
	"bytes"
	"compress/gzip"
	"context"
	"encoding/json"
	"io"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"strings"
	"sync/atomic"
	"testing"

	"github.com/3-lines-studio/bifrost/internal/protocol"
)

func TestParseTargetAndBunTarget(t *testing.T) {
	for _, tc := range []struct {
		input    string
		wantOS   string
		wantArch string
		wantErr  bool
	}{
		{"", "", "", false},
		{"linux/amd64", "linux", "amd64", false},
		{"linux/arm64", "linux", "arm64", false},
		{"darwin/arm64", "darwin", "arm64", false},
		{"windows/amd64", "", "", true},
		{"linux", "", "", true},
		{"linux/386", "", "", true},
		{"freebsd/amd64", "", "", true},
	} {
		goos, goarch, err := ParseTarget(tc.input)
		if (err != nil) != tc.wantErr {
			t.Fatalf("ParseTarget(%q) err = %v, wantErr = %t", tc.input, err, tc.wantErr)
		}
		if goos != tc.wantOS || goarch != tc.wantArch {
			t.Fatalf("ParseTarget(%q) = %q/%q, want %q/%q", tc.input, goos, goarch, tc.wantOS, tc.wantArch)
		}
	}
	if got := bunCompileTarget("linux", "arm64"); got != "bun-linux-arm64" && got != "" {
		t.Fatalf("bunCompileTarget(linux, arm64) = %q", got)
	}
}

func TestExportStaticWritesPagesAssetsPublicAndHeaders(t *testing.T) {
	buildDir := t.TempDir()
	files := map[string]string{
		"dist/assets/app.js": "console.log('hi');",
		"pages/home.html":    "<!doctype html><h1>Home</h1>",
		"pages/about.html":   "<!doctype html><h1>About</h1>",
		"public/robots.txt":  "User-agent: *\n",
	}
	for rel, content := range files {
		full := filepath.Join(buildDir, filepath.FromSlash(rel))
		if err := os.MkdirAll(filepath.Dir(full), 0o755); err != nil {
			t.Fatal(err)
		}
		if err := os.WriteFile(full, []byte(content), 0o644); err != nil {
			t.Fatal(err)
		}
	}
	manifest := protocol.Manifest{
		Schema:    protocol.Schema,
		AssetBase: "https://cdn.example.com",
		Toolchain: protocol.Toolchain{View: "react"},
		Views: []protocol.BuiltView{
			{ID: "v-static", Mode: "hydrate", Client: protocol.AssetSet{Entry: protocol.FileRef{Path: "dist/assets/app.js"}}},
			{ID: "v-client", Mode: "mount", Client: protocol.AssetSet{Entry: protocol.FileRef{Path: "dist/assets/app.js"}}},
		},
		Routes: []protocol.BuiltRoute{
			{
				Pattern: "/{$}",
				Kind:    "static",
				ViewID:  "v-static",
				Documents: []protocol.Document{
					{Path: "/", File: protocol.FileRef{Path: "pages/home.html"}},
					{Path: "/about", File: protocol.FileRef{Path: "pages/about.html"}},
				},
			},
			{Pattern: "/app", Kind: "client", ViewID: "v-client"},
		},
		ClientFiles: []protocol.FileRef{{Path: "dist/assets/app.js"}},
		Public:      []protocol.PublicAsset{{URL: "/robots.txt", File: protocol.FileRef{Path: "public/robots.txt"}}},
	}
	data, err := json.Marshal(manifest)
	if err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(buildDir, "manifest.json"), data, 0o644); err != nil {
		t.Fatal(err)
	}

	exportDir := filepath.Join(t.TempDir(), "out")
	if err := ExportStatic(buildDir, exportDir); err != nil {
		t.Fatal(err)
	}
	for _, rel := range []string{
		"index.html",
		"about/index.html",
		"app/index.html",
		"_bifrost/dist/assets/app.js",
		"robots.txt",
		"_headers",
	} {
		if _, err := os.Stat(filepath.Join(exportDir, filepath.FromSlash(rel))); err != nil {
			t.Fatalf("export missing %s: %v", rel, err)
		}
	}
	clientDoc, err := os.ReadFile(filepath.Join(exportDir, "app", "index.html"))
	if err != nil {
		t.Fatal(err)
	}
	if !strings.Contains(string(clientDoc), "https://cdn.example.com/_bifrost/dist/assets/app.js") {
		t.Fatalf("exported client doc missing asset base:\n%s", clientDoc)
	}

	// Server routes must be rejected clearly.
	manifest.Routes = append(manifest.Routes, protocol.BuiltRoute{Pattern: "/dynamic", Kind: "server", ViewID: "v-static"})
	badData, _ := json.Marshal(manifest)
	_ = os.WriteFile(filepath.Join(buildDir, "manifest.json"), badData, 0o644)
	if err := ExportStatic(buildDir, exportDir); err == nil || !strings.Contains(err.Error(), "/dynamic") {
		t.Fatalf("expected server route rejection, got %v", err)
	}
}

func TestBuildOCIScratchProducesValidArchive(t *testing.T) {
	dir := t.TempDir()
	binPath := filepath.Join(dir, "app")
	if err := os.WriteFile(binPath, []byte("#!/bin/sh\necho ok\n"), 0o755); err != nil {
		t.Fatal(err)
	}
	outTar := filepath.Join(dir, "app.tar")
	if err := BuildOCI(context.Background(), OCIOptions{
		OutputPath: outTar,
		BinaryPath: binPath,
		ImageRef:   "demo/app:v1",
		TargetOS:   "linux",
		TargetArch: "arm64",
	}); err != nil {
		t.Fatal(err)
	}

	entries := readTarEntries(t, outTar)
	for _, required := range []string{"oci-layout", "index.json", "manifest.json"} {
		if _, ok := entries[required]; !ok {
			t.Fatalf("OCI archive missing %q", required)
		}
	}
	var idx ociIndex
	if err := json.Unmarshal(entries["index.json"], &idx); err != nil {
		t.Fatal(err)
	}
	if len(idx.Manifests) != 1 || idx.Manifests[0].Platform.Architecture != "arm64" || idx.Manifests[0].Annotations["org.opencontainers.image.ref.name"] != "demo/app:v1" {
		t.Fatalf("unexpected OCI index: %+v", idx)
	}
	manifestBlob := entries["blobs/sha256/"+strings.TrimPrefix(idx.Manifests[0].Digest, "sha256:")]
	var man ociManifest
	if err := json.Unmarshal(manifestBlob, &man); err != nil {
		t.Fatal(err)
	}
	if len(man.Layers) != 1 {
		t.Fatalf("scratch layers = %d, want 1", len(man.Layers))
	}
	cfgBlob := entries["blobs/sha256/"+strings.TrimPrefix(man.Config.Digest, "sha256:")]
	var cfg ociImageConfig
	if err := json.Unmarshal(cfgBlob, &cfg); err != nil {
		t.Fatal(err)
	}
	if cfg.Architecture != "arm64" || cfg.OS != "linux" || len(cfg.Config.Entrypoint) != 1 || cfg.Config.Entrypoint[0] != "/app/app" {
		t.Fatalf("unexpected image config: %+v", cfg)
	}
	layerData := entries["blobs/sha256/"+strings.TrimPrefix(man.Layers[0].Digest, "sha256:")]
	layerFiles := readGzipTarEntries(t, layerData)
	if string(layerFiles["app/app"]) != "#!/bin/sh\necho ok\n" {
		t.Fatalf("app/app layer content = %q", layerFiles["app/app"])
	}
}

func TestBuildOCIWithBaseImageAndCache(t *testing.T) {
	baseLayer, baseDiffID, err := buildAppLayer([]byte("base-bun-binary"), "", nil)
	if err != nil {
		t.Fatal(err)
	}
	baseLayerDigest := sha256Digest(baseLayer)
	baseCfgBytes, _ := json.Marshal(ociImageConfig{
		Architecture: "amd64",
		OS:           "linux",
		Config:       ociRuntimeCfg{Env: []string{"PATH=/usr/local/bin:/usr/bin"}},
		RootFS:       ociRootFS{Type: "layers", DiffIDs: []string{baseDiffID}},
		History: []ociHistoryRow{
			{CreatedBy: "ADD rootfs.tar.xz /"},
			{CreatedBy: "ENV PATH=/usr/local/bin:/usr/bin", EmptyLayer: true},
		},
	})
	baseCfgDigest := sha256Digest(baseCfgBytes)
	baseManifestBytes, _ := json.Marshal(ociManifest{
		SchemaVersion: 2,
		MediaType:     ociManifestMedia,
		Config:        ociDescriptor{MediaType: ociConfigMedia, Digest: baseCfgDigest, Size: int64(len(baseCfgBytes))},
		Layers:        []ociDescriptor{{MediaType: ociLayerGzipMedia, Digest: baseLayerDigest, Size: int64(len(baseLayer))}},
	})
	baseManifestDigest := sha256Digest(baseManifestBytes)
	indexBytes, _ := json.Marshal(ociIndex{
		SchemaVersion: 2,
		MediaType:     ociIndexMedia,
		Manifests: []ociDescriptor{{
			MediaType: ociManifestMedia,
			Digest:    baseManifestDigest,
			Size:      int64(len(baseManifestBytes)),
			Platform:  &ociPlatform{OS: "linux", Architecture: "amd64"},
		}},
	})

	var blobDownloads atomic.Int64
	var server *httptest.Server
	server = httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.URL.Path == "/token" {
			_, _ = w.Write([]byte(`{"token":"secret-token"}`))
			return
		}
		if r.Header.Get("Authorization") != "Bearer secret-token" {
			w.Header().Set("WWW-Authenticate", `Bearer realm="`+server.URL+`/token",service="reg",scope="repo:pull"`)
			w.WriteHeader(http.StatusUnauthorized)
			return
		}
		switch r.URL.Path {
		case "/v2/oven/bun/manifests/1-slim":
			_, _ = w.Write(indexBytes)
		case "/v2/oven/bun/manifests/" + baseManifestDigest:
			_, _ = w.Write(baseManifestBytes)
		case "/v2/oven/bun/blobs/" + baseCfgDigest:
			blobDownloads.Add(1)
			_, _ = w.Write(baseCfgBytes)
		case "/v2/oven/bun/blobs/" + baseLayerDigest:
			blobDownloads.Add(1)
			_, _ = w.Write(baseLayer)
		default:
			http.NotFound(w, r)
		}
	}))
	defer server.Close()

	dir := t.TempDir()
	cacheDir := filepath.Join(dir, "cache")
	binPath := filepath.Join(dir, "app")
	if err := os.WriteFile(binPath, []byte("go-binary"), 0o755); err != nil {
		t.Fatal(err)
	}
	registryHost := strings.TrimPrefix(server.URL, "http://")
	outTar := filepath.Join(dir, "app.tar")
	opts := OCIOptions{
		OutputPath: outTar,
		BinaryPath: binPath,
		ImageRef:   "demo/web:latest",
		TargetOS:   "linux",
		TargetArch: "amd64",
		BaseImage:  registryHost + "/oven/bun:1-slim",
		NeedsBun:   true,
		HTTPClient: server.Client(),
		CacheDir:   cacheDir,
	}
	if err := BuildOCI(context.Background(), opts); err != nil {
		t.Fatal(err)
	}
	if got := blobDownloads.Load(); got != 2 {
		t.Fatalf("first build downloaded %d blobs, want 2", got)
	}
	// Second build must hit the local OCI blob cache (0 additional blob downloads).
	if err := BuildOCI(context.Background(), opts); err != nil {
		t.Fatal(err)
	}
	if got := blobDownloads.Load(); got != 2 {
		t.Fatalf("second build downloaded extra blobs: total %d, want 2", got)
	}

	entries := readTarEntries(t, outTar)
	var idx ociIndex
	_ = json.Unmarshal(entries["index.json"], &idx)
	var man ociManifest
	_ = json.Unmarshal(entries["blobs/sha256/"+strings.TrimPrefix(idx.Manifests[0].Digest, "sha256:")], &man)
	if len(man.Layers) != 2 {
		t.Fatalf("layers = %d, want 2 (base + app)", len(man.Layers))
	}
	var cfg ociImageConfig
	_ = json.Unmarshal(entries["blobs/sha256/"+strings.TrimPrefix(man.Config.Digest, "sha256:")], &cfg)
	joinedEnv := strings.Join(cfg.Config.Env, "\n")
	for _, want := range []string{"PATH=/usr/local/bin:/usr/bin", "BIFROST_ADDR=:8080", "XDG_CACHE_HOME=/tmp"} {
		if !strings.Contains(joinedEnv, want) {
			t.Fatalf("merged env missing %q:\n%s", want, joinedEnv)
		}
	}
}

func TestBuildOCICopyEnvAndPrivateBaseAuth(t *testing.T) {
	baseLayer, baseDiffID, err := buildAppLayer([]byte("base-ffmpeg-bun"), "", nil)
	if err != nil {
		t.Fatal(err)
	}
	baseLayerDigest := sha256Digest(baseLayer)
	baseCfgBytes, _ := json.Marshal(ociImageConfig{
		Architecture: "amd64",
		OS:           "linux",
		Config:       ociRuntimeCfg{Env: []string{"PATH=/usr/local/bin:/usr/bin"}},
		RootFS:       ociRootFS{Type: "layers", DiffIDs: []string{baseDiffID}},
		History: []ociHistoryRow{
			{CreatedBy: "ADD rootfs.tar.xz /"},
			{CreatedBy: "ENV PATH=/usr/local/bin:/usr/bin", EmptyLayer: true},
		},
	})
	baseCfgDigest := sha256Digest(baseCfgBytes)
	baseManifestBytes, _ := json.Marshal(ociManifest{
		SchemaVersion: 2,
		MediaType:     ociManifestMedia,
		Config:        ociDescriptor{MediaType: ociConfigMedia, Digest: baseCfgDigest, Size: int64(len(baseCfgBytes))},
		Layers:        []ociDescriptor{{MediaType: ociLayerGzipMedia, Digest: baseLayerDigest, Size: int64(len(baseLayer))}},
	})

	var gotBasicUser, gotBasicPass string
	var server *httptest.Server
	server = httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.URL.Path == "/token" {
			gotBasicUser, gotBasicPass, _ = r.BasicAuth()
			if gotBasicUser != "octocat" || gotBasicPass != "ghp_secret" {
				w.WriteHeader(http.StatusUnauthorized)
				return
			}
			_, _ = w.Write([]byte(`{"token":"private-tok"}`))
			return
		}
		if r.Header.Get("Authorization") != "Bearer private-tok" {
			w.Header().Set("WWW-Authenticate", `Bearer realm="`+server.URL+`/token",service="ghcr.io",scope="repository:org/picsel-base:pull"`)
			w.WriteHeader(http.StatusUnauthorized)
			return
		}
		switch r.URL.Path {
		case "/v2/org/picsel-base/manifests/latest":
			_, _ = w.Write(baseManifestBytes)
		case "/v2/org/picsel-base/blobs/" + baseCfgDigest:
			_, _ = w.Write(baseCfgBytes)
		case "/v2/org/picsel-base/blobs/" + baseLayerDigest:
			_, _ = w.Write(baseLayer)
		default:
			http.NotFound(w, r)
		}
	}))
	defer server.Close()

	workDir := t.TempDir()
	if err := os.MkdirAll(filepath.Join(workDir, "blog", "posts"), 0o755); err != nil {
		t.Fatal(err)
	}
	if err := os.MkdirAll(filepath.Join(workDir, "public"), 0o755); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(workDir, "blog", "posts", "hello.md"), []byte("# Hi\n"), 0o644); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(workDir, "public", "wm.png"), []byte("PNGDATA"), 0o644); err != nil {
		t.Fatal(err)
	}
	binPath := filepath.Join(workDir, "picsel")
	if err := os.WriteFile(binPath, []byte("picsel-elf"), 0o755); err != nil {
		t.Fatal(err)
	}

	outTar := filepath.Join(workDir, "picsel.oci.tar")
	registryHost := strings.TrimPrefix(server.URL, "http://")
	if err := BuildOCI(context.Background(), OCIOptions{
		OutputPath: outTar,
		BinaryPath: binPath,
		WorkDir:    workDir,
		ImageRef:   "ghcr.io/3-lines-studio/picsel:test",
		TargetOS:   "linux",
		TargetArch: "amd64",
		BaseImage:  registryHost + "/org/picsel-base:latest",
		Copy: []OCICopy{
			{Src: "blog"},
			{Src: "public/wm.png", Dst: "/app/public/wm.png"},
		},
		Env: []string{
			"PORT=9090",
			"BUN_JSC_numberOfGCMarkers=1",
		},
		RegistryUsername: "octocat",
		RegistryPassword: "ghp_secret",
		HTTPClient:       server.Client(),
		CacheDir:         filepath.Join(workDir, "cache"),
	}); err != nil {
		t.Fatalf("BuildOCI: %v", err)
	}

	if gotBasicUser != "octocat" || gotBasicPass != "ghp_secret" {
		t.Fatalf("token endpoint basic auth = %q:%q", gotBasicUser, gotBasicPass)
	}
	entries := readTarEntries(t, outTar)
	var idx ociIndex
	_ = json.Unmarshal(entries["index.json"], &idx)
	var man ociManifest
	_ = json.Unmarshal(entries["blobs/sha256/"+strings.TrimPrefix(idx.Manifests[0].Digest, "sha256:")], &man)
	var cfg ociImageConfig
	_ = json.Unmarshal(entries["blobs/sha256/"+strings.TrimPrefix(man.Config.Digest, "sha256:")], &cfg)

	joinedEnv := strings.Join(cfg.Config.Env, "\n")
	for _, want := range []string{"PORT=9090", "BUN_JSC_numberOfGCMarkers=1"} {
		if !strings.Contains(joinedEnv, want) {
			t.Fatalf("image env missing %q:\n%s", want, joinedEnv)
		}
	}
	if _, ok := cfg.Config.ExposedPorts["9090/tcp"]; !ok {
		t.Fatalf("expected 9090/tcp exposed, got %+v", cfg.Config.ExposedPorts)
	}
	nonEmptyHistory := 0
	for _, h := range cfg.History {
		if !h.EmptyLayer {
			nonEmptyHistory++
		}
	}
	if nonEmptyHistory != len(cfg.RootFS.DiffIDs) {
		t.Fatalf("non-empty history entries = %d, diff_ids = %d (history=%+v)", nonEmptyHistory, len(cfg.RootFS.DiffIDs), cfg.History)
	}

	appLayerData := entries["blobs/sha256/"+strings.TrimPrefix(man.Layers[1].Digest, "sha256:")]
	layerFiles := readGzipTarEntries(t, appLayerData)
	if string(layerFiles["app/app"]) != "picsel-elf" {
		t.Fatalf("app/app = %q", layerFiles["app/app"])
	}
	if string(layerFiles["app/blog/posts/hello.md"]) != "# Hi\n" {
		t.Fatalf("app/blog/posts/hello.md = %q", layerFiles["app/blog/posts/hello.md"])
	}
	if string(layerFiles["app/public/wm.png"]) != "PNGDATA" {
		t.Fatalf("app/public/wm.png = %q", layerFiles["app/public/wm.png"])
	}
}

func readTarEntries(t *testing.T, tarPath string) map[string][]byte {
	t.Helper()
	f, err := os.Open(tarPath)
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = f.Close() }()
	tr := tar.NewReader(f)
	out := make(map[string][]byte)
	for {
		hdr, err := tr.Next()
		if err == io.EOF {
			break
		}
		if err != nil {
			t.Fatal(err)
		}
		data, err := io.ReadAll(tr)
		if err != nil {
			t.Fatal(err)
		}
		out[hdr.Name] = data
	}
	return out
}

func readGzipTarEntries(t *testing.T, gzData []byte) map[string][]byte {
	t.Helper()
	gr, err := gzip.NewReader(bytes.NewReader(gzData))
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = gr.Close() }()
	tr := tar.NewReader(gr)
	out := make(map[string][]byte)
	for {
		hdr, err := tr.Next()
		if err == io.EOF {
			break
		}
		if err != nil {
			t.Fatal(err)
		}
		data, err := io.ReadAll(tr)
		if err != nil {
			t.Fatal(err)
		}
		out[hdr.Name] = data
	}
	return out
}
