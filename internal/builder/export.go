package builder

import (
	"encoding/json"
	"fmt"
	"os"
	"path"
	"path/filepath"
	"strings"

	"github.com/3-lines-studio/bifrost/internal/dochtml"
	"github.com/3-lines-studio/bifrost/internal/protocol"
	"github.com/3-lines-studio/bifrost/internal/view"
)

// ExportStatic writes a self-contained static directory (HTML pages, client
// assets under _bifrost/dist/, public files, and a _headers cache policy) for
// apps whose routes are all Static or Client.
func ExportStatic(buildDir, exportDir string) error {
	manifestBytes, err := os.ReadFile(filepath.Join(buildDir, "manifest.json"))
	if err != nil {
		return fmt.Errorf("bifrost: read manifest for export: %w", err)
	}
	var manifest protocol.Manifest
	if err := json.Unmarshal(manifestBytes, &manifest); err != nil {
		return fmt.Errorf("bifrost: decode manifest for export: %w", err)
	}
	for _, route := range manifest.Routes {
		if route.Kind == "server" {
			return fmt.Errorf("bifrost: --export requires Static or Client routes; route %q is server", route.Pattern)
		}
	}
	fw, err := view.For(manifest.Toolchain.View)
	if err != nil {
		return err
	}
	views := make(map[string]protocol.BuiltView, len(manifest.Views))
	for _, v := range manifest.Views {
		views[v.ID] = v
	}

	absExport, err := filepath.Abs(exportDir)
	if err != nil {
		return err
	}
	if err := os.MkdirAll(filepath.Dir(absExport), 0o755); err != nil {
		return err
	}
	staging, err := os.MkdirTemp(filepath.Dir(absExport), ".bifrost-export-")
	if err != nil {
		return err
	}
	defer func() { _ = os.RemoveAll(staging) }()

	// 1. Copy client assets to _bifrost/<path> (i.e. _bifrost/dist/...).
	for _, file := range manifest.ClientFiles {
		src := filepath.Join(buildDir, filepath.FromSlash(file.Path))
		dst := filepath.Join(staging, "_bifrost", filepath.FromSlash(file.Path))
		if err := os.MkdirAll(filepath.Dir(dst), 0o755); err != nil {
			return err
		}
		if err := copyFile(src, dst); err != nil {
			return err
		}
	}

	// 2. Copy public files at the root of the export directory.
	for _, asset := range manifest.Public {
		rel := strings.TrimPrefix(asset.URL, "/")
		if rel == "" {
			continue
		}
		src := filepath.Join(buildDir, filepath.FromSlash(asset.File.Path))
		dst := filepath.Join(staging, filepath.FromSlash(rel))
		if err := os.MkdirAll(filepath.Dir(dst), 0o755); err != nil {
			return err
		}
		if err := copyFile(src, dst); err != nil {
			return err
		}
	}

	// 3. Emit Static documents and Client shells.
	for _, route := range manifest.Routes {
		switch route.Kind {
		case "static":
			for _, doc := range route.Documents {
				src := filepath.Join(buildDir, filepath.FromSlash(doc.File.Path))
				dst := filepath.Join(staging, filepath.FromSlash(exportHTMLPath(doc.Path)))
				if err := os.MkdirAll(filepath.Dir(dst), 0o755); err != nil {
					return err
				}
				if err := copyFile(src, dst); err != nil {
					return err
				}
			}
		case "client":
			v, ok := views[route.ViewID]
			if !ok {
				return fmt.Errorf("bifrost: export route %q references missing view %q", route.Pattern, route.ViewID)
			}
			viewFW := fw
			if v.Framework != "" {
				viewFW, err = view.For(v.Framework)
				if err != nil {
					return err
				}
			}
			shell, err := dochtml.NewShellWithBase(v.Client, viewFW, manifest.AssetBase)
			if err != nil {
				return err
			}
			doc, err := shell.ClientDocument(json.RawMessage(`{}`))
			if err != nil {
				return err
			}
			clientPath := clientExportPath(route.Pattern)
			dst := filepath.Join(staging, filepath.FromSlash(exportHTMLPath(clientPath)))
			if err := os.MkdirAll(filepath.Dir(dst), 0o755); err != nil {
				return err
			}
			if err := os.WriteFile(dst, doc, 0o644); err != nil {
				return err
			}
		}
	}

	// 4. Write Cloudflare Pages / Netlify compatible _headers for immutable assets.
	headers := "/_bifrost/dist/*\n  Cache-Control: public, max-age=31536000, immutable\n"
	if err := os.WriteFile(filepath.Join(staging, "_headers"), []byte(headers), 0o644); err != nil {
		return err
	}

	backup := absExport + ".old"
	_ = os.RemoveAll(backup)
	if _, err := os.Stat(absExport); err == nil {
		if err := os.Rename(absExport, backup); err != nil {
			return err
		}
	}
	if err := os.Rename(staging, absExport); err != nil {
		_ = os.Rename(backup, absExport)
		return err
	}
	_ = os.RemoveAll(backup)
	return nil
}

func exportHTMLPath(urlPath string) string {
	clean := path.Clean("/" + urlPath)
	if clean == "/" {
		return "index.html"
	}
	trimmed := strings.TrimPrefix(clean, "/")
	if strings.HasSuffix(trimmed, ".html") {
		return trimmed
	}
	return trimmed + "/index.html"
}

func clientExportPath(pattern string) string {
	if pattern == "/{$}" {
		return "/"
	}
	return strings.TrimSuffix(pattern, "/{$}")
}
