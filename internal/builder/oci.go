package builder

import (
	"archive/tar"
	"bytes"
	"compress/gzip"
	"context"
	"crypto/sha256"
	"encoding/base64"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"io/fs"
	"net/http"
	"os"
	"path"
	"path/filepath"
	"runtime"
	"sort"
	"strconv"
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

// OCICopy describes a host file or directory to copy into the OCI app layer.
// When Dst is empty, it defaults to /app/<clean relative Src>.
type OCICopy struct {
	Src string
	Dst string
}

// ParseOCICopy parses a "src" or "src:dst" specification for --oci-copy.
func ParseOCICopy(spec string) (OCICopy, error) {
	spec = strings.TrimSpace(spec)
	if spec == "" {
		return OCICopy{}, errors.New("bifrost: --oci-copy value must not be empty")
	}
	src, dst, hasDst := strings.Cut(spec, ":")
	src = strings.TrimSpace(src)
	dst = strings.TrimSpace(dst)
	if src == "" {
		return OCICopy{}, fmt.Errorf("bifrost: invalid --oci-copy %q: missing source path", spec)
	}
	if hasDst && dst == "" {
		return OCICopy{}, fmt.Errorf("bifrost: invalid --oci-copy %q: empty destination path", spec)
	}
	return OCICopy{Src: src, Dst: dst}, nil
}

// OCIOptions configures building a standalone OCI + Docker-loadable image
// archive directly from Go without requiring a local Docker daemon.
type OCIOptions struct {
	OutputPath       string
	BinaryPath       string
	WorkDir          string
	ImageRef         string
	TargetOS         string
	TargetArch       string
	BaseImage        string
	NeedsBun         bool
	Copy             []OCICopy
	Env              []string
	RegistryUsername string
	RegistryPassword string
	HTTPClient       *http.Client
	CacheDir         string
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
	Created    string `json:"created,omitempty"`
	CreatedBy  string `json:"created_by,omitempty"`
	Comment    string `json:"comment,omitempty"`
	EmptyLayer bool   `json:"empty_layer,omitempty"`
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
		pulledCfg, pulledLayers, err := pullBaseImage(ctx, baseImage, targetOS, targetArch, opts.RegistryUsername, opts.RegistryPassword, opts.HTTPClient, opts.CacheDir)
		if err != nil {
			return fmt.Errorf("bifrost: pull OCI base image %q: %w", baseImage, err)
		}
		imgCfg = pulledCfg
		baseLayers = pulledLayers
	}

	for _, entry := range opts.Env {
		k, _, ok := strings.Cut(entry, "=")
		if !ok || strings.TrimSpace(k) == "" {
			return fmt.Errorf("bifrost: invalid OCI env %q (expected KEY=VALUE)", entry)
		}
	}

	appLayerData, diffID, err := buildAppLayer(binaryData, opts.WorkDir, opts.Copy)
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
	if len(opts.Env) > 0 {
		imgCfg.Config.Env = withEnv(imgCfg.Config.Env, opts.Env...)
		for _, entry := range opts.Env {
			if k, v, ok := strings.Cut(entry, "="); ok && k == "PORT" {
				if p, err := strconv.Atoi(strings.TrimSpace(v)); err == nil && p > 0 && p <= 65535 {
					imgCfg.Config.ExposedPorts[strconv.Itoa(p)+"/tcp"] = struct{}{}
				}
			}
		}
	}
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
				"io.containerd.image.name":          canonicalImageName(imageRef),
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

func buildAppLayer(binaryData []byte, workDir string, copies []OCICopy) (compressed []byte, diffID string, err error) {
	var rawBuf bytes.Buffer
	tw := tar.NewWriter(&rawBuf)
	writtenDirs := map[string]bool{}
	ensureDir := func(dirPath string, mode int64) error {
		dirPath = strings.Trim(path.Clean(dirPath), "/")
		if dirPath == "" || dirPath == "." {
			return nil
		}
		parts := strings.Split(dirPath, "/")
		cur := ""
		for i, part := range parts {
			if cur == "" {
				cur = part
			} else {
				cur += "/" + part
			}
			key := cur + "/"
			if writtenDirs[key] {
				continue
			}
			writtenDirs[key] = true
			dirMode := int64(0o755)
			if i == len(parts)-1 && mode != 0 {
				dirMode = mode
			}
			if err := tw.WriteHeader(&tar.Header{
				Name:     key,
				Typeflag: tar.TypeDir,
				Mode:     dirMode,
				ModTime:  time.Unix(0, 0),
			}); err != nil {
				return err
			}
		}
		return nil
	}

	if err := ensureDir("app", 0o755); err != nil {
		return nil, "", err
	}
	if err := ensureDir("tmp", 0o1777); err != nil {
		return nil, "", err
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

	if len(copies) > 0 {
		baseDir := workDir
		if baseDir == "" {
			baseDir = "."
		}
		type tarFileEntry struct {
			dst  string
			src  string
			mode int64
		}
		var fileEntries []tarFileEntry
		seenFiles := map[string]bool{"app/app": true}
		for _, item := range copies {
			hostSrc := item.Src
			if !filepath.IsAbs(hostSrc) {
				hostSrc = filepath.Join(baseDir, hostSrc)
			}
			info, err := os.Stat(hostSrc)
			if err != nil {
				return nil, "", fmt.Errorf("stat %s: %w", item.Src, err)
			}
			dstRoot, err := resolveContainerCopyDest(item.Src, item.Dst)
			if err != nil {
				return nil, "", err
			}
			if !info.IsDir() {
				if seenFiles[dstRoot] {
					continue
				}
				seenFiles[dstRoot] = true
				mode := int64(0o644)
				if info.Mode()&0o111 != 0 {
					mode = 0o755
				}
				fileEntries = append(fileEntries, tarFileEntry{dst: dstRoot, src: hostSrc, mode: mode})
				continue
			}
			if err := filepath.WalkDir(hostSrc, func(p string, d fs.DirEntry, walkErr error) error {
				if walkErr != nil {
					return walkErr
				}
				rel, err := filepath.Rel(hostSrc, p)
				if err != nil {
					return err
				}
				if rel == "." {
					return nil
				}
				containerPath := path.Join(dstRoot, filepath.ToSlash(rel))
				if d.IsDir() {
					return ensureDir(containerPath, 0o755)
				}
				if !d.Type().IsRegular() {
					return nil
				}
				if seenFiles[containerPath] {
					return nil
				}
				seenFiles[containerPath] = true
				fi, err := d.Info()
				if err != nil {
					return err
				}
				mode := int64(0o644)
				if fi.Mode()&0o111 != 0 {
					mode = 0o755
				}
				fileEntries = append(fileEntries, tarFileEntry{dst: containerPath, src: p, mode: mode})
				return nil
			}); err != nil {
				return nil, "", fmt.Errorf("walk %s: %w", item.Src, err)
			}
		}
		sort.Slice(fileEntries, func(i, j int) bool { return fileEntries[i].dst < fileEntries[j].dst })
		for _, fe := range fileEntries {
			if dir := path.Dir(fe.dst); dir != "." && dir != "" {
				if err := ensureDir(dir, 0o755); err != nil {
					return nil, "", err
				}
			}
			data, err := os.ReadFile(fe.src)
			if err != nil {
				return nil, "", fmt.Errorf("read %s: %w", fe.src, err)
			}
			if err := tw.WriteHeader(&tar.Header{
				Name:    fe.dst,
				Mode:    fe.mode,
				Size:    int64(len(data)),
				ModTime: time.Unix(0, 0),
			}); err != nil {
				return nil, "", err
			}
			if _, err := tw.Write(data); err != nil {
				return nil, "", err
			}
		}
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

func resolveContainerCopyDest(src, dst string) (string, error) {
	if dst == "" {
		cleanSrc := path.Clean(filepath.ToSlash(src))
		if strings.HasPrefix(cleanSrc, "/") || cleanSrc == "." || cleanSrc == ".." || strings.HasPrefix(cleanSrc, "../") {
			return "", fmt.Errorf("bifrost: --oci-copy %q requires an explicit container destination (src:dst)", src)
		}
		return path.Join("app", cleanSrc), nil
	}
	if strings.Contains(dst, "..") {
		return "", fmt.Errorf("bifrost: --oci-copy destination %q must not contain '..'", dst)
	}
	cleanDst := strings.TrimPrefix(path.Clean("/"+filepath.ToSlash(dst)), "/")
	if cleanDst == "" || cleanDst == "." {
		return "", fmt.Errorf("bifrost: invalid --oci-copy destination %q", dst)
	}
	return cleanDst, nil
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

// canonicalImageName expands Docker Hub short names (e.g. "app:v1" ->
// "docker.io/library/app:v1", "org/app:v1" -> "docker.io/org/app:v1") so
// containerd/Docker `docker load` registers tags that `docker run app:v1` can
// resolve directly.
func canonicalImageName(ref string) string {
	registry, repo, tag := parseImageRef(ref)
	if registry == "registry-1.docker.io" {
		registry = "docker.io"
	}
	if strings.HasPrefix(tag, "sha256:") {
		return registry + "/" + repo + "@" + tag
	}
	return registry + "/" + repo + ":" + tag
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

func pullBaseImage(ctx context.Context, ref, targetOS, targetArch, username, password string, client *http.Client, cacheDir string) (ociImageConfig, []ociLayerBlob, error) {
	if client == nil {
		client = &http.Client{Timeout: 2 * time.Minute}
	}
	registry, repo, tag := parseImageRef(ref)
	if username == "" && password == "" {
		username, password = resolveRegistryAuth(registry)
	}
	scheme := "https"
	if strings.HasPrefix(registry, "127.0.0.1") || strings.HasPrefix(registry, "localhost") {
		scheme = "http"
	}
	baseURL := fmt.Sprintf("%s://%s/v2/%s", scheme, registry, repo)

	token := ""
	useBasic := false
	doReq := func(url, accept string) (*http.Response, error) {
		send := func(tok string, basic bool) (*http.Response, error) {
			req, err := http.NewRequestWithContext(ctx, http.MethodGet, url, nil)
			if err != nil {
				return nil, err
			}
			if accept != "" {
				req.Header.Set("Accept", accept)
			}
			if tok != "" {
				req.Header.Set("Authorization", "Bearer "+tok)
			} else if basic && (username != "" || password != "") {
				req.SetBasicAuth(username, password)
			}
			return client.Do(req)
		}
		resp, err := send(token, useBasic)
		if err != nil {
			return nil, err
		}
		if resp.StatusCode == http.StatusUnauthorized {
			challenge := resp.Header.Get("WWW-Authenticate")
			_ = resp.Body.Close()
			if strings.HasPrefix(strings.TrimSpace(challenge), "Basic") && !useBasic && (username != "" || password != "") {
				useBasic = true
				return send("", true)
			}
			tok, err := fetchBearerToken(ctx, client, challenge, username, password)
			if err != nil {
				return nil, err
			}
			token = tok
			return send(token, false)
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

func fetchBearerToken(ctx context.Context, client *http.Client, challenge, username, password string) (string, error) {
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
	if username != "" || password != "" {
		req.SetBasicAuth(username, password)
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

func resolveRegistryAuth(registry string) (string, string) {
	if raw := strings.TrimSpace(os.Getenv("DOCKER_AUTH_CONFIG")); raw != "" {
		if u, p, ok := lookupDockerAuth([]byte(raw), registry); ok {
			return u, p
		}
	}
	if home, err := os.UserHomeDir(); err == nil && home != "" {
		if data, err := os.ReadFile(filepath.Join(home, ".docker", "config.json")); err == nil {
			if u, p, ok := lookupDockerAuth(data, registry); ok {
				return u, p
			}
		}
	}
	if strings.EqualFold(registry, "ghcr.io") {
		if tok := strings.TrimSpace(os.Getenv("GHCR_TOKEN")); tok != "" {
			user := strings.TrimSpace(os.Getenv("GITHUB_ACTOR"))
			if user == "" {
				user = "token"
			}
			return user, tok
		}
		if tok := strings.TrimSpace(os.Getenv("GITHUB_TOKEN")); tok != "" {
			user := strings.TrimSpace(os.Getenv("GITHUB_ACTOR"))
			if user == "" {
				user = "token"
			}
			return user, tok
		}
	}
	return "", ""
}

func lookupDockerAuth(data []byte, registry string) (string, string, bool) {
	var cfg struct {
		Auths map[string]struct {
			Auth     string `json:"auth"`
			Username string `json:"username"`
			Password string `json:"password"`
		} `json:"auths"`
	}
	if err := json.Unmarshal(data, &cfg); err != nil {
		return "", "", false
	}
	candidates := []string{
		registry,
		"https://" + registry,
		"https://" + registry + "/v1/",
		"http://" + registry,
	}
	if registry == "registry-1.docker.io" {
		candidates = append(candidates, "https://index.docker.io/v1/", "index.docker.io", "docker.io")
	}
	for _, key := range candidates {
		entry, ok := cfg.Auths[key]
		if !ok {
			continue
		}
		if entry.Username != "" || entry.Password != "" {
			return entry.Username, entry.Password, true
		}
		if entry.Auth != "" {
			decoded, err := base64.StdEncoding.DecodeString(entry.Auth)
			if err != nil {
				continue
			}
			if u, p, ok := strings.Cut(string(decoded), ":"); ok {
				return u, p, true
			}
		}
	}
	return "", "", false
}
