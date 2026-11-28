package builder

import (
	"archive/tar"
	"bytes"
	"compress/gzip"
	"context"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net/http"
	"os"
	"path/filepath"
	"runtime"
	"strings"
	"time"
)

const (
	defaultBunBaseImage = "oven/bun:1-slim"
	ociManifestMedia    = "application/vnd.oci.image.manifest.v1+json"
	ociIndexMedia       = "application/vnd.oci.image.index.v1+json"
	ociConfigMedia      = "application/vnd.oci.image.config.v1+json"
	ociLayerGzipMedia   = "application/vnd.oci.image.layer.v1.tar+gzip"
	dockerManifestMedia = "application/vnd.docker.distribution.manifest.v2+json"
	dockerListMedia     = "application/vnd.docker.distribution.manifest.list.v2+json"
)

// OCIOptions configures building a standalone OCI + Docker-loadable image
// archive directly from Go without requiring a local Docker daemon.
type OCIOptions struct {
	OutputPath string
	BinaryPath string
	ImageRef   string
	TargetOS   string
	TargetArch string
	BaseImage  string
	NeedsBun   bool
	HTTPClient *http.Client
	CacheDir   string
}

type ociDescriptor struct {
	MediaType   string            `json:"mediaType"`
	Digest      string            `json:"digest"`
	Size        int64             `json:"size"`
	Annotations map[string]string `json:"annotations,omitempty"`
	Platform    *ociPlatform      `json:"platform,omitempty"`
}

type ociPlatform struct {
	Architecture string `json:"architecture"`
	OS           string `json:"os"`
}

type ociIndex struct {
	SchemaVersion int             `json:"schemaVersion"`
	MediaType     string          `json:"mediaType,omitempty"`
	Manifests     []ociDescriptor `json:"manifests"`
}

type ociManifest struct {
	SchemaVersion int             `json:"schemaVersion"`
	MediaType     string          `json:"mediaType,omitempty"`
	Config        ociDescriptor   `json:"config"`
	Layers        []ociDescriptor `json:"layers"`
}

type ociImageConfig struct {
	Architecture string          `json:"architecture"`
	OS           string          `json:"os"`
	Config       ociRuntimeCfg   `json:"config"`
	RootFS       ociRootFS       `json:"rootfs"`
	History      []ociHistoryRow `json:"history,omitempty"`
}

type ociRuntimeCfg struct {
	Env          []string            `json:"Env,omitempty"`
	Entrypoint   []string            `json:"Entrypoint,omitempty"`
	Cmd          []string            `json:"Cmd,omitempty"`
	WorkingDir   string              `json:"WorkingDir,omitempty"`
	ExposedPorts map[string]struct{} `json:"ExposedPorts,omitempty"`
}

type ociRootFS struct {
	Type    string   `json:"type"`
	DiffIDs []string `json:"diff_ids"`
}

type ociHistoryRow struct {
	CreatedBy string `json:"created_by,omitempty"`
}

type ociLayerBlob struct {
	Digest    string
	MediaType string
	Data      []byte
}

// BuildOCI packages BinaryPath into a standards-compliant OCI image archive
// (also containing a Docker manifest.json for docker load / podman load / crane
// / skopeo compatibility) without requiring Docker locally.
func BuildOCI(ctx context.Context, opts OCIOptions) error {
	if opts.OutputPath == "" {
		return errors.New("bifrost: OCI output path is required")
	}
	if opts.BinaryPath == "" {
		return errors.New("bifrost: OCI binary path is required")
	}
	targetOS := opts.TargetOS
	if targetOS == "" {
		targetOS = "linux"
	}
	if targetOS != "linux" {
		return fmt.Errorf("bifrost: --oci requires a Linux target (got %s; pass --target linux/amd64 or --target linux/arm64)", targetOS)
	}
	targetArch := opts.TargetArch
	if targetArch == "" {
		targetArch = runtime.GOARCH
	}
	if targetArch != "amd64" && targetArch != "arm64" {
		return fmt.Errorf("bifrost: unsupported OCI architecture %q (supported: amd64, arm64)", targetArch)
	}
	imageRef := opts.ImageRef
	if imageRef == "" {
		imageRef = "bifrost-app:latest"
	}

	binaryData, err := os.ReadFile(opts.BinaryPath)
	if err != nil {
		return fmt.Errorf("bifrost: read binary for OCI image: %w", err)
	}

	baseImage := strings.TrimSpace(opts.BaseImage)
	if baseImage == "" && opts.NeedsBun {
		baseImage = defaultBunBaseImage
	}

	var baseLayers []ociLayerBlob
	imgCfg := ociImageConfig{
		Architecture: targetArch,
		OS:           targetOS,
		RootFS:       ociRootFS{Type: "layers"},
	}
	if baseImage != "" && baseImage != "scratch" {
		pulledCfg, pulledLayers, err := pullBaseImage(ctx, baseImage, targetOS, targetArch, opts.HTTPClient, opts.CacheDir)
		if err != nil {
			return fmt.Errorf("bifrost: pull OCI base image %q: %w", baseImage, err)
		}
		imgCfg = pulledCfg
		baseLayers = pulledLayers
	}

	appLayerData, diffID, err := buildAppLayer(binaryData)
	if err != nil {
		return fmt.Errorf("bifrost: build OCI app layer: %w", err)
	}
	appLayerDigest := sha256Digest(appLayerData)

	imgCfg.Architecture = targetArch
	imgCfg.OS = targetOS
	imgCfg.Config.Entrypoint = []string{"/app/app"}
	imgCfg.Config.Cmd = nil
	imgCfg.Config.WorkingDir = "/app"
	if imgCfg.Config.ExposedPorts == nil {
		imgCfg.Config.ExposedPorts = make(map[string]struct{})
	}
	imgCfg.Config.ExposedPorts["8080/tcp"] = struct{}{}
	imgCfg.Config.Env = withEnv(imgCfg.Config.Env, "BIFROST_ADDR=:8080", "XDG_CACHE_HOME=/tmp")
	imgCfg.RootFS.Type = "layers"
	imgCfg.RootFS.DiffIDs = append(imgCfg.RootFS.DiffIDs, diffID)
	imgCfg.History = append(imgCfg.History, ociHistoryRow{CreatedBy: "bifrost build --oci"})

	configBytes, err := json.Marshal(imgCfg)
	if err != nil {
		return err
	}
	configDigest := sha256Digest(configBytes)

	allLayers := make([]ociLayerBlob, 0, len(baseLayers)+1)
	allLayers = append(allLayers, baseLayers...)
	allLayers = append(allLayers, ociLayerBlob{
		Digest:    appLayerDigest,
		MediaType: ociLayerGzipMedia,
		Data:      appLayerData,
	})

	layerDescriptors := make([]ociDescriptor, len(allLayers))
	dockerLayerPaths := make([]string, len(allLayers))
	for i, layer := range allLayers {
		mt := layer.MediaType
		if mt == "" {
			mt = ociLayerGzipMedia
		}
		layerDescriptors[i] = ociDescriptor{
			MediaType: mt,
			Digest:    layer.Digest,
			Size:      int64(len(layer.Data)),
		}
		dockerLayerPaths[i] = "blobs/sha256/" + strings.TrimPrefix(layer.Digest, "sha256:")
	}

	manifest := ociManifest{
		SchemaVersion: 2,
		MediaType:     ociManifestMedia,
		Config: ociDescriptor{
			MediaType: ociConfigMedia,
			Digest:    configDigest,
			Size:      int64(len(configBytes)),
		},
		Layers: layerDescriptors,
	}
	manifestBytes, err := json.Marshal(manifest)
	if err != nil {
		return err
	}
	manifestDigest := sha256Digest(manifestBytes)

	index := ociIndex{
		SchemaVersion: 2,
		MediaType:     ociIndexMedia,
		Manifests: []ociDescriptor{{
			MediaType: ociManifestMedia,
			Digest:    manifestDigest,
			Size:      int64(len(manifestBytes)),
			Annotations: map[string]string{
				"org.opencontainers.image.ref.name": imageRef,
			},
			Platform: &ociPlatform{OS: targetOS, Architecture: targetArch},
		}},
	}
	indexBytes, err := json.Marshal(index)
	if err != nil {
		return err
	}

	dockerManifest, err := json.Marshal([]map[string]any{{
		"Config":   "blobs/sha256/" + strings.TrimPrefix(configDigest, "sha256:"),
		"RepoTags": []string{imageRef},
		"Layers":   dockerLayerPaths,
	}})
	if err != nil {
		return err
	}

	absOutput, err := filepath.Abs(opts.OutputPath)
	if err != nil {
		return err
	}
	if err := os.MkdirAll(filepath.Dir(absOutput), 0o755); err != nil {
		return err
	}
	tempFile, err := os.CreateTemp(filepath.Dir(absOutput), ".bifrost-oci-*.tar")
	if err != nil {
		return err
	}
	tempPath := tempFile.Name()
	cleanup := true
	defer func() {
		if cleanup {
			_ = tempFile.Close()
			_ = os.Remove(tempPath)
		}
	}()

	tw := tar.NewWriter(tempFile)
	writeBlob := func(name string, data []byte) error {
		hdr := &tar.Header{
			Name:    name,
			Mode:    0o644,
			Size:    int64(len(data)),
			ModTime: time.Unix(0, 0),
		}
		if err := tw.WriteHeader(hdr); err != nil {
			return err
		}
		_, err := tw.Write(data)
		return err
	}

	if err := writeBlob("oci-layout", []byte(`{"imageLayoutVersion":"1.0.0"}`)); err != nil {
		return err
	}
	if err := writeBlob("index.json", indexBytes); err != nil {
		return err
	}
	if err := writeBlob("manifest.json", dockerManifest); err != nil {
		return err
	}
	if err := writeBlob("blobs/sha256/"+strings.TrimPrefix(manifestDigest, "sha256:"), manifestBytes); err != nil {
		return err
	}
	if err := writeBlob("blobs/sha256/"+strings.TrimPrefix(configDigest, "sha256:"), configBytes); err != nil {
		return err
	}
	seenBlobs := map[string]bool{manifestDigest: true, configDigest: true}
	for _, layer := range allLayers {
		if seenBlobs[layer.Digest] {
			continue
		}
		seenBlobs[layer.Digest] = true
		if err := writeBlob("blobs/sha256/"+strings.TrimPrefix(layer.Digest, "sha256:"), layer.Data); err != nil {
			return err
		}
	}
	if err := tw.Close(); err != nil {
		return err
	}
	if err := tempFile.Close(); err != nil {
		return err
	}
	if err := os.Rename(tempPath, absOutput); err != nil {
		return err
	}
	cleanup = false
	return nil
}

func buildAppLayer(binaryData []byte) (compressed []byte, diffID string, err error) {
	var rawBuf bytes.Buffer
	tw := tar.NewWriter(&rawBuf)
	for _, dir := range []struct {
		name string
		mode int64
	}{
		{"app/", 0o755},
		{"tmp/", 0o1777},
	} {
		if err := tw.WriteHeader(&tar.Header{
			Name:     dir.name,
			Typeflag: tar.TypeDir,
			Mode:     dir.mode,
			ModTime:  time.Unix(0, 0),
		}); err != nil {
			return nil, "", err
		}
	}
	if err := tw.WriteHeader(&tar.Header{
		Name:    "app/app",
		Mode:    0o755,
		Size:    int64(len(binaryData)),
		ModTime: time.Unix(0, 0),
	}); err != nil {
		return nil, "", err
	}
	if _, err := tw.Write(binaryData); err != nil {
		return nil, "", err
	}
	if err := tw.Close(); err != nil {
		return nil, "", err
	}
	uncompressed := rawBuf.Bytes()
	diffID = sha256Digest(uncompressed)

	var gzBuf bytes.Buffer
	gw, err := gzip.NewWriterLevel(&gzBuf, gzip.DefaultCompression)
	if err != nil {
		return nil, "", err
	}
	if _, err := gw.Write(uncompressed); err != nil {
		return nil, "", err
	}
	if err := gw.Close(); err != nil {
		return nil, "", err
	}
	return gzBuf.Bytes(), diffID, nil
}

func sha256Digest(data []byte) string {
	sum := sha256.Sum256(data)
	return "sha256:" + hex.EncodeToString(sum[:])
}

func parseImageRef(ref string) (registry, repo, tag string) {
	ref = strings.TrimSpace(ref)
	tag = "latest"
	if at := strings.IndexByte(ref, '@'); at >= 0 {
		tag = ref[at+1:]
		ref = ref[:at]
	} else if colon := strings.LastIndexByte(ref, ':'); colon >= 0 && !strings.Contains(ref[colon:], "/") {
		tag = ref[colon+1:]
		ref = ref[:colon]
	}
	parts := strings.SplitN(ref, "/", 2)
	if len(parts) == 2 && (strings.ContainsAny(parts[0], ".:") || parts[0] == "localhost") {
		registry = parts[0]
		repo = parts[1]
	} else {
		registry = "registry-1.docker.io"
		if len(parts) == 1 {
			repo = "library/" + parts[0]
		} else {
			repo = ref
		}
	}
	if registry == "docker.io" {
		registry = "registry-1.docker.io"
	}
	return registry, repo, tag
}

func ociCacheRoot(override string) string {
	if override != "" {
		return override
	}
	if base, err := os.UserCacheDir(); err == nil {
		return filepath.Join(base, "bifrost", "oci-cache")
	}
	return filepath.Join(os.TempDir(), "bifrost-oci-cache")
}

func pullBaseImage(ctx context.Context, ref, targetOS, targetArch string, client *http.Client, cacheDir string) (ociImageConfig, []ociLayerBlob, error) {
	if client == nil {
		client = &http.Client{Timeout: 2 * time.Minute}
	}
	registry, repo, tag := parseImageRef(ref)
	scheme := "https"
	if strings.HasPrefix(registry, "127.0.0.1") || strings.HasPrefix(registry, "localhost") {
		scheme = "http"
	}
	baseURL := fmt.Sprintf("%s://%s/v2/%s", scheme, registry, repo)

	token := ""
	doReq := func(url, accept string) (*http.Response, error) {
		send := func(tok string) (*http.Response, error) {
			req, err := http.NewRequestWithContext(ctx, http.MethodGet, url, nil)
			if err != nil {
				return nil, err
			}
			if accept != "" {
				req.Header.Set("Accept", accept)
			}
			if tok != "" {
				req.Header.Set("Authorization", "Bearer "+tok)
			}
			return client.Do(req)
		}
		resp, err := send(token)
		if err != nil {
			return nil, err
		}
		if resp.StatusCode == http.StatusUnauthorized {
			challenge := resp.Header.Get("WWW-Authenticate")
			_ = resp.Body.Close()
			tok, err := fetchBearerToken(ctx, client, challenge)
			if err != nil {
				return nil, err
			}
			token = tok
			return send(token)
		}
		return resp, nil
	}

	acceptManifest := strings.Join([]string{ociIndexMedia, dockerListMedia, ociManifestMedia, dockerManifestMedia}, ", ")
	manifestURL := baseURL + "/manifests/" + tag
	resp, err := doReq(manifestURL, acceptManifest)
	if err != nil {
		return ociImageConfig{}, nil, err
	}
	body, readErr := io.ReadAll(resp.Body)
	_ = resp.Body.Close()
	if readErr != nil {
		return ociImageConfig{}, nil, readErr
	}
	if resp.StatusCode != http.StatusOK {
		return ociImageConfig{}, nil, fmt.Errorf("fetch manifest %s: HTTP %d", ref, resp.StatusCode)
	}

	var idx ociIndex
	if json.Unmarshal(body, &idx) == nil && len(idx.Manifests) > 0 {
		selected := ""
		for _, item := range idx.Manifests {
			if item.Platform != nil && item.Platform.OS == targetOS && item.Platform.Architecture == targetArch {
				selected = item.Digest
				break
			}
		}
		if selected == "" {
			return ociImageConfig{}, nil, fmt.Errorf("image %s has no manifest for %s/%s", ref, targetOS, targetArch)
		}
		resp, err = doReq(baseURL+"/manifests/"+selected, ociManifestMedia+", "+dockerManifestMedia)
		if err != nil {
			return ociImageConfig{}, nil, err
		}
		body, readErr = io.ReadAll(resp.Body)
		_ = resp.Body.Close()
		if readErr != nil {
			return ociImageConfig{}, nil, readErr
		}
		if resp.StatusCode != http.StatusOK {
			return ociImageConfig{}, nil, fmt.Errorf("fetch platform manifest %s: HTTP %d", selected, resp.StatusCode)
		}
	}

	var manifest ociManifest
	if err := json.Unmarshal(body, &manifest); err != nil {
		return ociImageConfig{}, nil, fmt.Errorf("decode manifest: %w", err)
	}

	cache := ociCacheRoot(cacheDir)
	fetchBlob := func(digest string) ([]byte, error) {
		hexPart := strings.TrimPrefix(digest, "sha256:")
		cachedPath := filepath.Join(cache, "blobs", "sha256", hexPart)
		if cached, err := os.ReadFile(cachedPath); err == nil && sha256Digest(cached) == digest {
			return cached, nil
		}
		resp, err := doReq(baseURL+"/blobs/"+digest, "")
		if err != nil {
			return nil, err
		}
		data, readErr := io.ReadAll(resp.Body)
		_ = resp.Body.Close()
		if readErr != nil {
			return nil, readErr
		}
		if resp.StatusCode != http.StatusOK {
			return nil, fmt.Errorf("fetch blob %s: HTTP %d", digest, resp.StatusCode)
		}
		if sha256Digest(data) != digest {
			return nil, fmt.Errorf("blob %s failed sha256 verification", digest)
		}
		if err := os.MkdirAll(filepath.Dir(cachedPath), 0o755); err == nil {
			tmp := cachedPath + ".tmp"
			if os.WriteFile(tmp, data, 0o644) == nil {
				_ = os.Rename(tmp, cachedPath)
			}
		}
		return data, nil
	}

	cfgBytes, err := fetchBlob(manifest.Config.Digest)
	if err != nil {
		return ociImageConfig{}, nil, err
	}
	var cfg ociImageConfig
	if err := json.Unmarshal(cfgBytes, &cfg); err != nil {
		return ociImageConfig{}, nil, fmt.Errorf("decode base image config: %w", err)
	}

	layers := make([]ociLayerBlob, len(manifest.Layers))
	for i, layer := range manifest.Layers {
		data, err := fetchBlob(layer.Digest)
		if err != nil {
			return ociImageConfig{}, nil, err
		}
		layers[i] = ociLayerBlob{Digest: layer.Digest, MediaType: layer.MediaType, Data: data}
	}
	return cfg, layers, nil
}

func fetchBearerToken(ctx context.Context, client *http.Client, challenge string) (string, error) {
	rest, ok := strings.CutPrefix(strings.TrimSpace(challenge), "Bearer ")
	if !ok {
		return "", fmt.Errorf("unsupported registry auth %q", challenge)
	}
	params := make(map[string]string)
	for _, part := range strings.Split(rest, ",") {
		k, v, ok := strings.Cut(strings.TrimSpace(part), "=")
		if !ok {
			continue
		}
		params[strings.TrimSpace(k)] = strings.Trim(strings.TrimSpace(v), `"`)
	}
	realm := params["realm"]
	if realm == "" {
		return "", errors.New("registry auth challenge missing realm")
	}
	query := make([]string, 0, 2)
	if svc := params["service"]; svc != "" {
		query = append(query, "service="+svc)
	}
	if scope := params["scope"]; scope != "" {
		query = append(query, "scope="+scope)
	}
	tokenURL := realm
	if len(query) > 0 {
		tokenURL += "?" + strings.Join(query, "&")
	}
	req, err := http.NewRequestWithContext(ctx, http.MethodGet, tokenURL, nil)
	if err != nil {
		return "", err
	}
	resp, err := client.Do(req)
	if err != nil {
		return "", err
	}
	defer func() { _ = resp.Body.Close() }()
	if resp.StatusCode != http.StatusOK {
		return "", fmt.Errorf("registry token request failed: HTTP %d", resp.StatusCode)
	}
	var payload struct {
		Token       string `json:"token"`
		AccessToken string `json:"access_token"`
	}
	if err := json.NewDecoder(resp.Body).Decode(&payload); err != nil {
		return "", err
	}
	if payload.Token != "" {
		return payload.Token, nil
	}
	if payload.AccessToken != "" {
		return payload.AccessToken, nil
	}
	return "", errors.New("registry token response was empty")
}
