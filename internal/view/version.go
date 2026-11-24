package view

import (
	"encoding/json"
	"os"
	"path/filepath"
	"strings"
)

func supportedMajor(version, major string) bool {
	version = strings.TrimSpace(version)
	for len(version) > 0 && (version[0] < '0' || version[0] > '9') {
		version = version[1:]
	}
	return version == major || strings.HasPrefix(version, major+".")
}

func PackageVersion(root, name string) string {
	current, err := filepath.Abs(root)
	if err != nil {
		return ""
	}
	for {
		if version := installedVersion(filepath.Join(current, "node_modules", filepath.FromSlash(name), "package.json")); version != "" {
			return version
		}
		if version := declaredVersion(filepath.Join(current, "package.json"), name); version != "" {
			return version
		}
		parent := filepath.Dir(current)
		if parent == current {
			return ""
		}
		current = parent
	}
}

func Declares(dir, name string) bool {
	return declaredVersion(filepath.Join(dir, "package.json"), name) != ""
}

func installedVersion(filePath string) string {
	data, err := os.ReadFile(filePath)
	if err != nil {
		return ""
	}
	var installed struct {
		Version string `json:"version"`
	}
	if json.Unmarshal(data, &installed) != nil {
		return ""
	}
	return installed.Version
}

func declaredVersion(filePath, name string) string {
	data, err := os.ReadFile(filePath)
	if err != nil {
		return ""
	}
	var pkg struct {
		Dependencies    map[string]string `json:"dependencies"`
		DevDependencies map[string]string `json:"devDependencies"`
	}
	if json.Unmarshal(data, &pkg) != nil {
		return ""
	}
	if version := pkg.Dependencies[name]; version != "" {
		return version
	}
	return pkg.DevDependencies[name]
}
