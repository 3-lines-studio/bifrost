//go:build !windows

package builder

import (
	"bytes"
	"context"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"go/format"
	"io"
	"io/fs"
	"net/http"
	"net/url"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"slices"
	"strconv"
	"strings"
	"sync"
	"syscall"
	"time"

	"github.com/3-lines-studio/bifrost/internal/dochtml"
	"github.com/3-lines-studio/bifrost/internal/protocol"
	"github.com/3-lines-studio/bifrost/internal/renderproc"
	"github.com/3-lines-studio/bifrost/internal/view"
)

type Options struct {
	Package             string
	Dir                 string
	Output              string
	Development         bool
	ExternalDevelopment bool
	StaticWorkers       int
	SourceMaps          bool
	HostBun             bool
	AOT                 bool
	ViteConfig          string
	AssetBase           string
	TargetOS            string
	TargetArch          string
	ExportDir           string
	RouteParams         map[string][]string
	OnDescribe          func(protocol.DescribeResult)
	OnOutput            func(string)
	Version             string
}

// ParseTarget parses a cross-build target like "linux/amd64" or "linux/arm64".
// An empty string returns empty OS and Arch (build for the current host).
func ParseTarget(target string) (goos, goarch string, err error) {
	target = strings.TrimSpace(target)
	if target == "" {
		return "", "", nil
	}
	osName, archName, ok := strings.Cut(target, "/")
	if !ok || osName == "" || archName == "" || strings.Contains(archName, "/") {
		return "", "", fmt.Errorf("bifrost: invalid --target %q (expected os/arch, e.g. linux/amd64 or linux/arm64)", target)
	}
	if osName == "windows" {
		return "", "", errors.New("bifrost: windows is not supported")
	}
	switch osName {
	case "linux", "darwin":
	default:
		return "", "", fmt.Errorf("bifrost: unsupported target OS %q (supported: linux, darwin)", osName)
	}
	switch archName {
	case "amd64", "arm64":
	default:
		return "", "", fmt.Errorf("bifrost: unsupported target architecture %q (supported: amd64, arm64)", archName)
	}
	return osName, archName, nil
}

func bunCompileTarget(goos, goarch string) string {
	if goos == "" || goarch == "" {
		return ""
	}
	if goos == runtime.GOOS && goarch == runtime.GOARCH {
		return ""
	}
	bunArch := goarch
	if goarch == "amd64" {
		bunArch = "x64"
	}
	return "bun-" + goos + "-" + bunArch
}

func withEnv(base []string, overrides ...string) []string {
	keys := make(map[string]struct{}, len(overrides))
	for _, entry := range overrides {
		if k, _, ok := strings.Cut(entry, "="); ok {
			keys[k] = struct{}{}
		}
	}
	out := make([]string, 0, len(base)+len(overrides))
	for _, entry := range base {
		if k, _, ok := strings.Cut(entry, "="); ok {
			if _, drop := keys[k]; drop {
				continue
			}
		}
		out = append(out, entry)
	}
	return append(out, overrides...)
}

type packageInfo struct {
	Dir        string
	Name       string
	ImportPath string
	Module     *struct{ Dir string }
}

type viewPlan struct {
	Navigation bool
	ID         string
	Source     string
	Mode       string
	Framework  view.Framework
	ClientFile string
	ServerFile string
}

func Describe(ctx context.Context, options Options) (protocol.DescribeResult, error) {
	if crateDir, ok := IsCargoProject(options.Dir, options.Package); ok {
		output := options.Output
		if output == "" {
			output = filepath.Join(crateDir, ".bifrost")
		} else if !filepath.IsAbs(output) {
			output = filepath.Join(crateDir, output)
		}
		if err := ensureCargoEmbedPlaceholder(output); err != nil {
			return protocol.DescribeResult{}, err
		}
		binary, err := CargoBuildBinary(ctx, crateDir, false)
		if err != nil {
			return protocol.DescribeResult{}, err
		}
		var result protocol.DescribeResult
		err = runBinaryPhase(ctx, binary, crateDir, "describe", &result)
		return result, err
	}
	if _, _, err := prepareApp(ctx, options); err != nil {
		return protocol.DescribeResult{}, err
	}
	return runDescribe(ctx, options.Dir, options.Package)
}

func prepareApp(ctx context.Context, options Options) (packageInfo, string, error) {
	if options.Package == "" {
		options.Package = "."
	}
	if options.Dir == "" {
		options.Dir = "."
	}
	info, err := inspectPackage(ctx, options.Dir, options.Package)
	if err != nil {
		return packageInfo{}, "", err
	}
	if info.Name != "main" {
		return packageInfo{}, "", fmt.Errorf("bifrost: package %s is %q, want main", info.ImportPath, info.Name)
	}
	output := options.Output
	if output == "" {
		output = filepath.Join(info.Dir, ".bifrost")
	} else if !filepath.IsAbs(output) {
		output = filepath.Join(info.Dir, output)
	}
	if err := ensureGeneratedEmbed(info.Dir, info.Name, output, false); err != nil {
		return packageInfo{}, "", err
	}
	return info, output, nil
}

func Build(ctx context.Context, options Options) error {
	var output string
	var describe protocol.DescribeResult
	var generated protocol.GenerateResult

	if crateDir, ok := IsCargoProject(options.Dir, options.Package); ok {
		output = options.Output
		if output == "" {
			output = filepath.Join(crateDir, ".bifrost")
		} else if !filepath.IsAbs(output) {
			output = filepath.Join(crateDir, output)
		}
		if err := ensureCargoEmbedPlaceholder(output); err != nil {
			return err
		}
		binary, err := CargoBuildBinary(ctx, crateDir, false)
		if err != nil {
			return err
		}
		if err := runBinaryPhase(ctx, binary, crateDir, "describe", &describe); err != nil {
			return err
		}
		if options.OnDescribe != nil {
			options.OnDescribe(describe)
		}
		generated = protocol.GenerateResult{SpecHash: describe.SpecHash, Limits: describe.Limits}
		if options.ExternalDevelopment {
			if !options.Development {
				return errors.New("external development requires development mode")
			}
			for _, route := range describe.Spec.Routes {
				if route.Kind != "client" {
					return fmt.Errorf("external Vite development requires Client routes; route %q is %s", route.Pattern, route.Kind)
				}
			}
		} else {
			if err := runBinaryPhase(ctx, binary, crateDir, "generate", &generated); err != nil {
				return err
			}
			if generated.SpecHash != describe.SpecHash {
				return fmt.Errorf("bifrost: app declarations changed between describe and generate phases: %s != %s", describe.SpecHash, generated.SpecHash)
			}
			if generated.Limits != describe.Limits {
				return errors.New("bifrost: app limits changed between describe and generate phases")
			}
		}
	} else {
		info, out, err := prepareApp(ctx, options)
		if err != nil {
			return err
		}
		output = out
		defer func() { _ = ensureGeneratedEmbed(info.Dir, info.Name, output, true) }()

		describe, err = runDescribe(ctx, options.Dir, options.Package)
		if err != nil {
			return err
		}
		if options.OnDescribe != nil {
			options.OnDescribe(describe)
		}
		generated = protocol.GenerateResult{SpecHash: describe.SpecHash, Limits: describe.Limits}
		if options.ExternalDevelopment {
			if !options.Development {
				return errors.New("external development requires development mode")
			}
			for _, route := range describe.Spec.Routes {
				if route.Kind != "client" {
					return fmt.Errorf("external Vite development requires Client routes; route %q is %s", route.Pattern, route.Kind)
				}
			}
		} else {
			generated, err = runGenerate(ctx, options.Dir, options.Package)
			if err != nil {
				return err
			}
			if generated.SpecHash != describe.SpecHash {
				return fmt.Errorf("bifrost: app declarations changed between describe and generate phases: %s != %s", describe.SpecHash, generated.SpecHash)
			}
			if generated.Limits != describe.Limits {
				return errors.New("bifrost: app limits changed between describe and generate phases")
			}
		}
	}

	temporary, err := os.MkdirTemp(filepath.Dir(output), ".bifrost-build-")
	if err != nil {
		return err
	}
	defer func() { _ = os.RemoveAll(temporary) }()
	if err := os.WriteFile(filepath.Join(temporary, "embed.placeholder"), []byte("generated by bifrost\n"), 0o644); err != nil {
		return err
	}
	for _, directory := range []string{"entries", "dist", "ssr", "pages", "runtime", "public"} {
		if err := os.MkdirAll(filepath.Join(temporary, directory), 0o755); err != nil {
			return err
		}
	}

	buildID := ""
	if options.Development && !options.ExternalDevelopment {
		buildID = digest(strconv.FormatInt(time.Now().UnixNano(), 10))
	}
	fw, err := view.For(describe.Spec.Framework)
	if err != nil {
		return err
	}
	plans, routeViews, client, err := planViews(describe, temporary, options.RouteParams, fw)
	if err != nil {
		return err
	}
	if err := writeEntries(describe.SourceRoot, temporary, plans, client, buildID, fw); err != nil {
		return err
	}
	if options.Development && !options.ExternalDevelopment {
		if err := os.WriteFile(filepath.Join(temporary, "entries", "vite-dev.ts"), []byte(renderproc.DevRuntimeSource), 0o600); err != nil {
			return err
		}
	}
	assetBase, err := dochtml.NormalizeAssetBase(options.AssetBase)
	if err != nil {
		return err
	}
	if options.Development {
		assetBase = ""
	}
	if !options.ExternalDevelopment {
		if err := buildFrontend(ctx, describe, temporary, plans, options.SourceMaps, options.ViteConfig, assetBase, options.Development); err != nil {
			return err
		}
	}

	needsRender := false
	needsProductionRuntime := false
	for _, route := range describe.Spec.Routes {
		needsRender = needsRender || route.Kind == "static"
		needsProductionRuntime = needsProductionRuntime || route.Kind == "server"
	}
	buildRender := needsRender && !options.Development
	embedRuntime := needsProductionRuntime && !options.Development
	embedScript := embedRuntime && options.HostBun && !options.AOT
	var runtimeRef *protocol.FileRef
	runtimeKind := ""

	var views []protocol.BuiltView
	var clientFiles []protocol.FileRef
	if options.ExternalDevelopment {
		views, clientFiles, err = collectExternalDevelopmentViews(temporary, plans, fw)
	} else {
		views, clientFiles, err = collectBuiltViews(temporary, plans, options.Development, fw)
	}
	if err != nil {
		return err
	}
	staticWorkers := options.StaticWorkers
	if staticWorkers <= 0 {
		staticWorkers = 4
	}
	routes, err := buildRoutes(ctx, temporary, describe.Spec, generated.Pages, routeViews, views, buildRender, options.Development, staticWorkers, describe.Limits, fw, assetBase)
	if err != nil {
		return err
	}
	if !options.Development {
		if err := pruneBuildOnlyServerArtifacts(temporary, routes, views); err != nil {
			return err
		}
	}
	if embedRuntime && !embedScript {
		if options.AOT {
			entries := collectServerEntryPaths(views)
			ref, err := buildAOTRuntime(ctx, describe.SourceRoot, temporary, options.TargetOS, options.TargetArch, entries)
			if err != nil {
				return err
			}
			runtimeRef = &ref
			runtimeKind = "aot"
			if err := pruneAOTEmbeddedServerArtifacts(temporary, views); err != nil {
				return err
			}
		} else {
			ref, err := buildRuntime(ctx, describe.SourceRoot, temporary, options.TargetOS, options.TargetArch)
			if err != nil {
				return err
			}
			runtimeRef = &ref
		}
	}
	if embedScript {
		ref, err := writeRuntimeScript(temporary)
		if err != nil {
			return err
		}
		runtimeRef = &ref
		runtimeKind = "bun"
	}
	if !embedRuntime {
		if err := os.RemoveAll(filepath.Join(temporary, "runtime")); err != nil {
			return err
		}
	}
	var encoded []protocol.EncodedFile
	if !options.Development && !options.ExternalDevelopment {
		refs := slices.Clone(clientFiles)
		for _, route := range routes {
			for _, document := range route.Documents {
				refs = append(refs, document.File)
			}
		}
		encoded, err = compressArtifacts(ctx, temporary, refs)
		if err != nil {
			return err
		}
	}
	public, err := copyPublic(describe.SourceRoot, temporary)
	if err != nil {
		return err
	}
	if err := validatePublicOwnership(describe.Spec, public); err != nil {
		return err
	}
	bunVersion, _ := commandOutput(ctx, describe.SourceRoot, bunExecutable(), "--version")
	viteVersion := view.PackageVersion(describe.SourceRoot, "vite")
	viewToolchain, err := fw.Toolchain(describe.SourceRoot)
	if err != nil {
		return err
	}
	var extraToolchains map[string]string
	used := usedFrameworks(plans, fw)
	if len(used) > 1 {
		extraToolchains = make(map[string]string, len(used))
		for _, item := range used {
			tc, err := item.Toolchain(describe.SourceRoot)
			if err != nil {
				return err
			}
			extraToolchains[tc.Name] = tc.Version
		}
	}
	bifrostVersion := options.Version
	if bifrostVersion == "" {
		bifrostVersion = "devel"
	}
	manifest := protocol.Manifest{
		Schema:   protocol.Schema,
		SpecHash: describe.SpecHash,
		BuildID:  buildID,
		Toolchain: protocol.Toolchain{
			Bifrost:     bifrostVersion,
			Bun:         strings.TrimSpace(bunVersion),
			Vite:        viteVersion,
			View:        viewToolchain.Name,
			ViewVersion: viewToolchain.Version,
			Views:       extraToolchains,
		},
		Runtime:     runtimeRef,
		RuntimeKind: runtimeKind,
		AssetBase:   assetBase,
		Views:       views,
		Routes:      routes,
		ClientFiles: clientFiles,
		Public:      public,
		Encoded:     encoded,
	}
	if manifest.Toolchain.Bun == "" {
		return errors.New("bifrost: cannot determine Bun version")
	}
	if !supportedBunVersion(manifest.Toolchain.Bun) {
		return fmt.Errorf("bifrost: unsupported Bun version %q; V1 requires Bun 1.3 or newer", manifest.Toolchain.Bun)
	}
	if manifest.Toolchain.Vite == "" || !supportedViteVersion(manifest.Toolchain.Vite) {
		return fmt.Errorf("bifrost: unsupported Vite version %q; Bifrost requires Vite 8", manifest.Toolchain.Vite)
	}
	if manifest.BuildID == "" {
		canonical, err := json.Marshal(manifest)
		if err != nil {
			return err
		}
		manifest.BuildID = digestBytes(canonical)
	}
	manifestData, err := json.MarshalIndent(manifest, "", "  ")
	if err != nil {
		return err
	}
	manifestData = append(manifestData, '\n')
	if err := os.WriteFile(filepath.Join(temporary, "manifest.json"), manifestData, 0o644); err != nil {
		return err
	}
	if options.ExternalDevelopment {
		current, readErr := os.ReadFile(filepath.Join(output, "manifest.json"))
		refs := slices.Clone(clientFiles)
		for _, asset := range public {
			refs = append(refs, asset.File)
		}
		if readErr == nil && bytes.Equal(current, manifestData) && fileRefsMatch(output, refs) {
			if options.OnOutput != nil {
				options.OnOutput(output)
			}
			return nil
		}
	}
	if !options.Development {
		_ = os.RemoveAll(filepath.Join(temporary, "entries"))
	}

	backup := output + ".old"
	_ = os.RemoveAll(backup)
	if _, err := os.Stat(output); err == nil {
		if err := os.Rename(output, backup); err != nil {
			return err
		}
	}
	if err := os.Rename(temporary, output); err != nil {
		_ = os.Rename(backup, output)
		return err
	}
	_ = os.RemoveAll(backup)
	if options.OnOutput != nil {
		options.OnOutput(output)
	}
	if options.ExportDir != "" {
		if err := ExportStatic(output, options.ExportDir); err != nil {
			return err
		}
	}
	return nil
}

func inspectPackage(ctx context.Context, dir, packagePath string) (packageInfo, error) {
	// -e still reports package identity when a generated go:embed directory was
	// removed by a clean command. ensureGeneratedEmbed repairs it before go run.
	command := exec.CommandContext(ctx, "go", "list", "-e", "-json", packagePath)
	command.Dir = dir
	output, err := command.Output()
	if err != nil {
		return packageInfo{}, commandError(command, err)
	}
	var info packageInfo
	if err := json.Unmarshal(output, &info); err != nil {
		return packageInfo{}, err
	}
	if info.Dir == "" || info.Name == "" {
		return packageInfo{}, fmt.Errorf("bifrost: go list did not resolve package %q", packagePath)
	}
	return info, nil
}

func ensureGeneratedEmbed(packageDir, packageName, output string, full bool) error {
	relativeOutput, err := filepath.Rel(packageDir, output)
	if err != nil || relativeOutput == "." || relativeOutput == ".." || strings.HasPrefix(relativeOutput, ".."+string(filepath.Separator)) {
		return errors.New("bifrost: output must be a child of the main package directory")
	}
	embedPath := filepath.ToSlash(relativeOutput)
	if strings.ContainsAny(embedPath, " \t\n") {
		return fmt.Errorf("bifrost: output path %q cannot be used as a go:embed pattern", embedPath)
	}
	if err := os.MkdirAll(output, 0o755); err != nil {
		return err
	}
	placeholder := filepath.Join(output, "embed.placeholder")
	if err := os.WriteFile(placeholder, []byte("generated by bifrost\n"), 0o644); err != nil {
		return err
	}
	pattern := "all:" + embedPath
	if !full {
		pattern = embedPath + "/embed.placeholder"
	}
	content := "// Code generated by bifrost. DO NOT EDIT.\n\npackage " + packageName + "\n\nimport (\n\t\"embed\"\n\t\"io/fs\"\n)\n\n//go:embed " + pattern + "\nvar bifrostEmbedded embed.FS\n\nvar bifrostAssets fs.FS = func() fs.FS {\n\tassets, err := fs.Sub(bifrostEmbedded, " + strconv.Quote(embedPath) + ")\n\tif err != nil { panic(err) }\n\treturn assets\n}()\n"
	formatted, err := format.Source([]byte(content))
	if err != nil {
		return fmt.Errorf("bifrost: format generated embed file: %w", err)
	}
	generatedPath := filepath.Join(packageDir, "zz_bifrost_gen.go")
	if current, err := os.ReadFile(generatedPath); err == nil && bytes.Equal(current, formatted) {
		return nil
	}
	return os.WriteFile(generatedPath, formatted, 0o644)
}

func runDescribe(ctx context.Context, dir, packagePath string) (protocol.DescribeResult, error) {
	var result protocol.DescribeResult
	err := runPhase(ctx, dir, packagePath, "describe", &result)
	return result, err
}

func runGenerate(ctx context.Context, dir, packagePath string) (protocol.GenerateResult, error) {
	var result protocol.GenerateResult
	err := runPhase(ctx, dir, packagePath, "generate", &result)
	return result, err
}

const phaseExitGrace = 5 * time.Second

func runPhase(ctx context.Context, dir, packagePath, phase string, result any) error {
	reader, writer, err := os.Pipe()
	if err != nil {
		return err
	}
	defer func() { _ = reader.Close() }()
	command := exec.CommandContext(ctx, "go", "run", packagePath)
	command.Dir = dir
	command.ExtraFiles = []*os.File{writer}
	// describe and generate execute on the build host even during cross-builds.
	command.Env = withEnv(os.Environ(),
		"GOOS="+runtime.GOOS,
		"GOARCH="+runtime.GOARCH,
		"BIFROST_PHASE="+phase,
		"BIFROST_FD=3",
	)
	command.Stdout = os.Stdout
	command.Stderr = os.Stderr
	command.SysProcAttr = &syscall.SysProcAttr{Setpgid: true}
	if err := command.Start(); err != nil {
		_ = writer.Close()
		return err
	}
	_ = writer.Close()
	decodeErr := json.NewDecoder(reader).Decode(result)
	waitErr := waitForPhase(command, phaseExitGrace)
	if decodeErr != nil {
		if waitErr != nil {
			return fmt.Errorf("bifrost: %s phase: %w", phase, waitErr)
		}
		return fmt.Errorf("bifrost: decode %s phase: %w", phase, decodeErr)
	}
	return nil
}

func waitForPhase(command *exec.Cmd, grace time.Duration) error {
	done := make(chan error, 1)
	go func() { done <- command.Wait() }()
	timer := time.NewTimer(grace)
	defer timer.Stop()
	select {
	case err := <-done:
		return err
	case <-timer.C:
	}
	if command.Process != nil {
		_ = syscall.Kill(-command.Process.Pid, syscall.SIGTERM)
	}
	return <-done
}

func planViews(describe protocol.DescribeResult, output string, routeParams map[string][]string, fw view.Framework) ([]viewPlan, map[string]string, []clientRoute, error) {
	byKey := make(map[string]viewPlan)
	routeViews := make(map[string]string, len(describe.Spec.Routes))
	navigationViews := make(map[string]string, len(describe.Spec.Routes))
	for _, route := range describe.Spec.Routes {
		routeFW := fw
		if route.Framework != "" {
			var err error
			routeFW, err = view.For(route.Framework)
			if err != nil {
				return nil, nil, nil, err
			}
		}
		mode := "hydrate"
		if route.Kind == "client" {
			mode = "mount"
		}
		key := route.View + "\x00" + mode
		if route.Navigation {
			key += "\x00navigation"
		}
		if routeFW.Name() != fw.Name() {
			key += "\x00" + routeFW.Name()
		}
		id := digest(key)
		clientName, serverName := routeFW.EntryFiles(id)
		plan := viewPlan{Navigation: route.Navigation, ID: id, Source: route.View, Mode: mode, Framework: routeFW, ClientFile: filepath.Join(output, "entries", clientName)}
		if mode == "hydrate" {
			plan.ServerFile = filepath.Join(output, "entries", serverName)
		}
		byKey[id] = plan
		routeViews[route.Pattern] = id
		if route.Navigation {
			navigationViews[route.Pattern] = id
		}
	}
	plans := make([]viewPlan, 0, len(byKey))
	for _, plan := range byKey {
		plans = append(plans, plan)
	}
	slices.SortFunc(plans, func(a, b viewPlan) int { return strings.Compare(a.ID, b.ID) })
	return plans, routeViews, clientRoutes(navigationViews, routeParams), nil
}

func writeEntries(sourceRoot, output string, plans []viewPlan, routes []clientRoute, buildID string, fw view.Framework) error {
	if err := writeNavigation(sourceRoot, output, plans, routes, fw); err != nil {
		return err
	}
	multi := len(usedFrameworks(plans, fw)) > 1
	for _, plan := range plans {
		planFW := planFramework(plan, fw)
		source, err := resolveSourceFile(sourceRoot, plan.Source)
		if err != nil {
			return err
		}
		quoted := strconv.Quote(filepath.ToSlash(source))
		var client string
		if plan.Mode == "mount" {
			client = planFW.MountEntry(quoted)
		} else {
			client = planFW.HydrateEntry(quoted)
		}
		if plan.Navigation {
			client = "import * as page from " + quoted + ";\nimport { start } from './" + navigationFile(planFW, multi) + "';\nstart(page);\n"
		}
		if buildID != "" {
			client += "const bifrostBuild=" + strconv.Quote(buildID) + ";async function bifrostPoll(){try{const r=await fetch('/_bifrost/build-id?wait='+bifrostBuild,{cache:'no-store'});if(r.ok){if((await r.text())!==bifrostBuild){location.reload();return;}setTimeout(bifrostPoll,0);}else{setTimeout(bifrostPoll,500);}}catch{setTimeout(bifrostPoll,500);}}bifrostPoll();\n"
		}
		if err := os.WriteFile(plan.ClientFile, []byte(client), 0o644); err != nil {
			return err
		}
		if plan.ServerFile != "" {
			server := planFW.ServerEntry(quoted)
			if err := os.WriteFile(plan.ServerFile, []byte(server), 0o644); err != nil {
				return err
			}
		}
	}
	return nil
}

func resolveSourceFile(sourceRoot, sourcePath string) (string, error) {
	resolvedRoot, err := filepath.EvalSymlinks(sourceRoot)
	if err != nil {
		return "", fmt.Errorf("bifrost: resolve source root: %w", err)
	}
	resolvedSource, err := filepath.EvalSymlinks(filepath.Join(sourceRoot, filepath.FromSlash(sourcePath)))
	if err != nil {
		return "", fmt.Errorf("bifrost: resolve view %q: %w", sourcePath, err)
	}
	relative, err := filepath.Rel(resolvedRoot, resolvedSource)
	if err != nil || relative == ".." || strings.HasPrefix(relative, ".."+string(filepath.Separator)) {
		return "", fmt.Errorf("bifrost: view %q escapes source root through a symlink", sourcePath)
	}
	return resolvedSource, nil
}

type viteTargetRequest struct {
	Entries  map[string]string `json:"entries"`
	OutDir   string            `json:"outDir"`
	Manifest string            `json:"manifest"`
}

type viteBuildRequest struct {
	Root       string               `json:"root"`
	SourceMaps bool                 `json:"sourceMaps"`
	ConfigFile string               `json:"configFile,omitempty"`
	AssetBase  string               `json:"assetBase,omitempty"`
	Routes     []protocol.RouteSpec `json:"routes"`
	Client     viteTargetRequest    `json:"client"`
	Server     *viteTargetRequest   `json:"server,omitempty"`
}

func buildFrontend(ctx context.Context, describe protocol.DescribeResult, output string, plans []viewPlan, sourceMaps bool, viteConfig, assetBase string, development bool) error {
	if len(plans) == 0 {
		return nil
	}
	clientEntries := make(map[string]string, len(plans))
	serverEntries := make(map[string]string)
	for _, plan := range plans {
		clientEntries[plan.ID+"-client"] = filepath.ToSlash(plan.ClientFile)
		if !development && plan.ServerFile != "" {
			serverEntries[plan.ID+"-server"] = filepath.ToSlash(plan.ServerFile)
		}
	}
	request := viteBuildRequest{
		Root:       describe.SourceRoot,
		SourceMaps: sourceMaps,
		ConfigFile: viteConfig,
		AssetBase:  assetBase,
		Routes:     describe.Spec.Routes,
		Client: viteTargetRequest{
			Entries:  clientEntries,
			OutDir:   filepath.Join(output, "dist"),
			Manifest: "client-manifest.json",
		},
	}
	if !development && len(serverEntries) > 0 {
		request.Server = &viteTargetRequest{
			Entries:  serverEntries,
			OutDir:   filepath.Join(output, "ssr"),
			Manifest: "server-manifest.json",
		}
	}
	data, err := json.Marshal(request)
	if err != nil {
		return err
	}
	runner := filepath.Join(output, "entries", "vite-runner.ts")
	if err := os.WriteFile(runner, []byte(viteRunnerSource), 0o600); err != nil {
		return err
	}
	command := exec.CommandContext(ctx, "bun", "run", runner)
	command.Dir = describe.SourceRoot
	command.Stdin = bytes.NewReader(data)
	command.Stdout = os.Stdout
	command.Stderr = os.Stderr
	command.Env = append(os.Environ(), "BIFROST=1", "BIFROST_BUILD=1")
	if err := command.Run(); err != nil {
		return commandError(command, err)
	}
	return nil
}

func writeRuntimeScript(output string) (protocol.FileRef, error) {
	runtimeDir := filepath.Join(output, "runtime")
	if err := os.RemoveAll(runtimeDir); err != nil {
		return protocol.FileRef{}, err
	}
	if err := os.MkdirAll(runtimeDir, 0o755); err != nil {
		return protocol.FileRef{}, err
	}
	destination := filepath.Join(runtimeDir, "bifrost-runtime.ts")
	if err := os.WriteFile(destination, []byte(renderproc.RuntimeSource), 0o644); err != nil {
		return protocol.FileRef{}, err
	}
	return fileRef(output, destination)
}

func bunExecutable() string {
	if value := strings.TrimSpace(os.Getenv("BIFROST_BUN")); value != "" {
		return value
	}
	return "bun"
}

func buildRuntime(ctx context.Context, sourceRoot, output, targetOS, targetArch string) (protocol.FileRef, error) {
	source := filepath.Join(output, "entries", "runtime.ts")
	if err := os.WriteFile(source, []byte(renderproc.RuntimeSource), 0o644); err != nil {
		return protocol.FileRef{}, err
	}
	destination := filepath.Join(output, "runtime", "bifrost-renderer")
	args := []string{"build", source, "--compile", "--minify"}
	if target := bunCompileTarget(targetOS, targetArch); target != "" {
		args = append(args, "--target="+target)
	}
	args = append(args, "--outfile", destination)
	command := exec.CommandContext(ctx, bunExecutable(), args...)
	command.Dir = sourceRoot
	command.Stdout = os.Stdout
	command.Stderr = os.Stderr
	if err := command.Run(); err != nil {
		return protocol.FileRef{}, commandError(command, err)
	}
	return fileRef(output, destination)
}

func collectServerEntryPaths(views []protocol.BuiltView) []string {
	seen := make(map[string]struct{}, len(views))
	entries := make([]string, 0, len(views))
	for _, item := range views {
		if item.Server == nil || item.Server.Entry.Path == "" {
			continue
		}
		entryPath := filepath.ToSlash(item.Server.Entry.Path)
		if _, exists := seen[entryPath]; exists {
			continue
		}
		seen[entryPath] = struct{}{}
		entries = append(entries, entryPath)
	}
	slices.Sort(entries)
	return entries
}

func generateAOTRuntimeSource(baseRuntime string, serverEntries []string) (string, error) {
	const (
		urlImport = "import { pathToFileURL } from \"node:url\";\nimport path from \"node:path\";\n"
		dynImport = `    const absolute = path.resolve(input.entry);
    let module = modules.get(absolute);
    if (!module) {
      module = await import(pathToFileURL(absolute).href);
      modules.set(absolute, module);
    }`
		modCache = "const modules = new Map<string, any>();\n"
	)
	if !strings.Contains(baseRuntime, urlImport) || !strings.Contains(baseRuntime, dynImport) || !strings.Contains(baseRuntime, modCache) {
		return "", errors.New("bifrost: internal runtime.ts template is incompatible with AOT static import generation")
	}

	var imports strings.Builder
	var mapEntries strings.Builder
	basenameCounts := make(map[string]int, len(serverEntries))
	for _, entry := range serverEntries {
		slash := filepath.ToSlash(entry)
		base := slash
		if idx := strings.LastIndex(slash, "/"); idx >= 0 {
			base = slash[idx+1:]
		}
		basenameCounts[base]++
	}
	for i, entry := range serverEntries {
		slash := filepath.ToSlash(entry)
		relImport := "../" + strings.TrimPrefix(slash, "./")
		fmt.Fprintf(&imports, "import * as m_%d from %s;\n", i, strconv.Quote(relImport))
		fmt.Fprintf(&mapEntries, "  [%s, m_%d],\n", strconv.Quote(slash), i)
		base := slash
		if idx := strings.LastIndex(slash, "/"); idx >= 0 {
			base = slash[idx+1:]
		}
		if base != slash && basenameCounts[base] == 1 {
			fmt.Fprintf(&mapEntries, "  [%s, m_%d],\n", strconv.Quote(base), i)
		}
	}

	staticLookup := `    const normalized = input.entry.replaceAll("\\", "/");
    const marker = "/ssr/";
    const markerIdx = normalized.lastIndexOf(marker);
    const key = markerIdx >= 0 ? normalized.slice(markerIdx + 1) : normalized;
    const slashIdx = normalized.lastIndexOf("/");
    const base = slashIdx >= 0 ? normalized.slice(slashIdx + 1) : normalized;
    const module = staticModules.get(key) ?? staticModules.get(base);
    if (!module) {
      throw new Error(` + "`module ${input.entry} not found in AOT bundle`" + `);
    }`

	body := strings.Replace(baseRuntime, urlImport, "", 1)
	body = strings.Replace(body, dynImport, staticLookup, 1)
	body = strings.Replace(body, modCache, "", 1)

	var out strings.Builder
	out.WriteString(imports.String())
	out.WriteString("\nconst staticModules = new Map<string, { render?: (...args: any[]) => any }>([\n")
	out.WriteString(mapEntries.String())
	out.WriteString("]);\n\n")
	out.WriteString(body)
	return out.String(), nil
}

func buildAOTRuntime(ctx context.Context, sourceRoot, output, targetOS, targetArch string, serverEntries []string) (protocol.FileRef, error) {
	generated, err := generateAOTRuntimeSource(renderproc.RuntimeSource, serverEntries)
	if err != nil {
		return protocol.FileRef{}, err
	}
	source := filepath.Join(output, "entries", "runtime.ts")
	if err := os.WriteFile(source, []byte(generated), 0o644); err != nil {
		return protocol.FileRef{}, err
	}
	destination := filepath.Join(output, "runtime", "bifrost-renderer")
	args := []string{"build", source, "--compile", "--minify", "--aot", "--trim"}
	if target := bunCompileTarget(targetOS, targetArch); target != "" {
		args = append(args, "--target="+target)
	}
	args = append(args, "--outfile", destination)
	command := exec.CommandContext(ctx, bunExecutable(), args...)
	command.Dir = sourceRoot
	command.Stdout = os.Stdout
	command.Stderr = os.Stderr
	if err := command.Run(); err != nil {
		return protocol.FileRef{}, fmt.Errorf("%w (--aot requires Bun 1.5+, currently available via bun upgrade --canary)", commandError(command, err))
	}
	return fileRef(output, destination)
}

func pruneAOTEmbeddedServerArtifacts(output string, views []protocol.BuiltView) error {
	for i := range views {
		if views[i].Server != nil {
			views[i].Server.Imports = nil
		}
	}
	return os.RemoveAll(filepath.Join(output, "ssr"))
}

type viteManifestEntry struct {
	File           string   `json:"file"`
	Name           string   `json:"name"`
	Src            string   `json:"src"`
	IsEntry        bool     `json:"isEntry"`
	Imports        []string `json:"imports"`
	DynamicImports []string `json:"dynamicImports"`
	CSS            []string `json:"css"`
	Assets         []string `json:"assets"`
}

type viteManifest map[string]viteManifestEntry

func collectExternalDevelopmentViews(output string, plans []viewPlan, defaultFW view.Framework) ([]protocol.BuiltView, []protocol.FileRef, error) {
	views := make([]protocol.BuiltView, len(plans))
	files := make([]protocol.FileRef, len(plans))
	for index, plan := range plans {
		if plan.Mode != "mount" || plan.ServerFile != "" {
			return nil, nil, errors.New("external Vite development requires mount views")
		}
		ref, err := fileRef(output, plan.ClientFile)
		if err != nil {
			return nil, nil, err
		}
		viewFW := ""
		if planFW := planFramework(plan, defaultFW); planFW.Name() != defaultFW.Name() {
			viewFW = planFW.Name()
		}
		views[index] = protocol.BuiltView{ID: plan.ID, Source: plan.Source, Mode: plan.Mode, Framework: viewFW, Client: protocol.AssetSet{Entry: ref}}
		files[index] = ref
	}
	return views, files, nil
}

func collectBuiltViews(output string, plans []viewPlan, development bool, defaultFW view.Framework) ([]protocol.BuiltView, []protocol.FileRef, error) {
	clientManifestPath := filepath.Join(output, "dist", "client-manifest.json")
	clientManifest, err := readViteManifest(clientManifestPath)
	if err != nil && !errors.Is(err, fs.ErrNotExist) {
		return nil, nil, err
	}
	_ = os.Remove(clientManifestPath)
	var serverManifest viteManifest
	serverManifestPath := filepath.Join(output, "ssr", "server-manifest.json")
	if !development {
		if _, err := os.Stat(serverManifestPath); err == nil {
			serverManifest, err = readViteManifest(serverManifestPath)
			if err != nil {
				return nil, nil, err
			}
			if err := os.Remove(serverManifestPath); err != nil {
				return nil, nil, err
			}
		}
	}
	clientFiles, err := collectRefs(output, filepath.Join(output, "dist"))
	if err != nil {
		return nil, nil, err
	}
	views := make([]protocol.BuiltView, 0, len(plans))
	for _, plan := range plans {
		clientKey, clientRecord, err := viteEntry(clientManifest, plan.ID+"-client")
		if err != nil {
			return nil, nil, err
		}
		clientEntry, err := fileRef(output, filepath.Join(output, "dist", filepath.FromSlash(clientRecord.File)))
		if err != nil {
			return nil, nil, err
		}
		importPaths, stylePaths := viteClientDependencies(clientManifest, clientKey)
		imports, err := refsForRelativePaths(output, filepath.Join(output, "dist"), importPaths)
		if err != nil {
			return nil, nil, err
		}
		styles, err := refsForRelativePaths(output, filepath.Join(output, "dist"), stylePaths)
		if err != nil {
			return nil, nil, err
		}
		viewFW := ""
		if planFW := planFramework(plan, defaultFW); planFW.Name() != defaultFW.Name() {
			viewFW = planFW.Name()
		}
		view := protocol.BuiltView{
			ID:        plan.ID,
			Source:    plan.Source,
			Mode:      plan.Mode,
			Framework: viewFW,
			Client:    protocol.AssetSet{Entry: clientEntry, Imports: imports, Styles: styles},
		}
		if !development && plan.ServerFile != "" {
			_, serverRecord, err := viteEntry(serverManifest, plan.ID+"-server")
			if err != nil {
				return nil, nil, err
			}
			entry, err := fileRef(output, filepath.Join(output, "ssr", filepath.FromSlash(serverRecord.File)))
			if err != nil {
				return nil, nil, err
			}
			serverPaths := viteServerDependencies(serverManifest, plan.ID+"-server")
			serverImports, err := refsForRelativePaths(output, filepath.Join(output, "ssr"), serverPaths)
			if err != nil {
				return nil, nil, err
			}
			view.Server = &protocol.ServerAssets{Entry: entry, Imports: serverImports}
		}
		views = append(views, view)
	}
	return views, clientFiles, nil
}

func readViteManifest(filePath string) (viteManifest, error) {
	data, err := os.ReadFile(filePath)
	if err != nil {
		return nil, fmt.Errorf("bifrost: read Vite manifest: %w", err)
	}
	var manifest viteManifest
	if err := json.Unmarshal(data, &manifest); err != nil {
		return nil, fmt.Errorf("bifrost: decode Vite manifest: %w", err)
	}
	return manifest, nil
}

func viteEntry(manifest viteManifest, name string) (string, viteManifestEntry, error) {
	for key, entry := range manifest {
		if entry.IsEntry && entry.Name == name {
			return key, entry, nil
		}
	}
	return "", viteManifestEntry{}, fmt.Errorf("bifrost: Vite manifest has no entry %q", name)
}

func viteClientDependencies(manifest viteManifest, entryKey string) ([]string, []string) {
	seenModules := make(map[string]struct{})
	seenImports := make(map[string]struct{})
	seenStyles := make(map[string]struct{})
	var imports []string
	var styles []string
	var walk func(string)
	walk = func(key string) {
		if _, exists := seenModules[key]; exists {
			return
		}
		seenModules[key] = struct{}{}
		entry, exists := manifest[key]
		if !exists {
			return
		}
		for _, css := range entry.CSS {
			if _, exists := seenStyles[css]; !exists {
				seenStyles[css] = struct{}{}
				styles = append(styles, css)
			}
		}
		for _, imported := range entry.Imports {
			if record, exists := manifest[imported]; exists {
				if _, exists := seenImports[record.File]; !exists {
					seenImports[record.File] = struct{}{}
					imports = append(imports, record.File)
				}
			}
			walk(imported)
		}
	}
	walk(entryKey)
	return imports, styles
}

func viteServerDependencies(manifest viteManifest, entryName string) []string {
	entryKey, _, err := viteEntry(manifest, entryName)
	if err != nil {
		return nil
	}
	seen := make(map[string]struct{})
	files := make(map[string]struct{})
	var walk func(string)
	walk = func(key string) {
		if _, exists := seen[key]; exists {
			return
		}
		seen[key] = struct{}{}
		entry, exists := manifest[key]
		if !exists {
			return
		}
		for _, imported := range append(slices.Clone(entry.Imports), entry.DynamicImports...) {
			if record, exists := manifest[imported]; exists {
				files[record.File] = struct{}{}
			}
			walk(imported)
		}
	}
	walk(entryKey)
	return sortedKeys(files)
}

func refsForRelativePaths(root, directory string, paths []string) ([]protocol.FileRef, error) {
	refs := make([]protocol.FileRef, 0, len(paths))
	for _, relative := range paths {
		ref, err := fileRef(root, filepath.Join(directory, filepath.FromSlash(relative)))
		if err != nil {
			return nil, err
		}
		refs = append(refs, ref)
	}
	return refs, nil
}

func sortedKeys(values map[string]struct{}) []string {
	keys := make([]string, 0, len(values))
	for key := range values {
		keys = append(keys, key)
	}
	slices.Sort(keys)
	return keys
}

func pruneBuildOnlyServerArtifacts(output string, routes []protocol.BuiltRoute, views []protocol.BuiltView) error {
	needed := make(map[string]struct{})
	for _, route := range routes {
		if route.Kind == "server" {
			needed[route.ViewID] = struct{}{}
		}
	}
	keptFiles := make(map[string]struct{})
	for i := range views {
		if views[i].Server == nil {
			continue
		}
		if _, keep := needed[views[i].ID]; !keep {
			views[i].Server = nil
			continue
		}
		keptFiles[views[i].Server.Entry.Path] = struct{}{}
		for _, file := range views[i].Server.Imports {
			keptFiles[file.Path] = struct{}{}
		}
	}
	if len(needed) == 0 {
		return os.RemoveAll(filepath.Join(output, "ssr"))
	}
	return filepath.WalkDir(filepath.Join(output, "ssr"), func(filePath string, entry fs.DirEntry, walkErr error) error {
		if walkErr != nil || entry.IsDir() {
			return walkErr
		}
		relative, err := filepath.Rel(output, filePath)
		if err != nil {
			return err
		}
		if _, keep := keptFiles[filepath.ToSlash(relative)]; !keep {
			return os.Remove(filePath)
		}
		return nil
	})
}

func collectRefs(root, directory string) ([]protocol.FileRef, error) {
	if _, err := os.Stat(directory); errors.Is(err, os.ErrNotExist) {
		return nil, nil
	}
	var refs []protocol.FileRef
	err := filepath.WalkDir(directory, func(filePath string, entry fs.DirEntry, walkErr error) error {
		if walkErr != nil || entry.IsDir() {
			return walkErr
		}
		ref, err := fileRef(root, filePath)
		if err != nil {
			return err
		}
		refs = append(refs, ref)
		return nil
	})
	slices.SortFunc(refs, func(a, b protocol.FileRef) int { return strings.Compare(a.Path, b.Path) })
	return refs, err
}

func buildRoutes(ctx context.Context, output string, spec protocol.Spec, generated []protocol.GeneratedPage, routeViews map[string]string, views []protocol.BuiltView, needsRender, development bool, staticWorkers int, limits protocol.RuntimeLimits, fw view.Framework, assetBase string) ([]protocol.BuiltRoute, error) {
	pagesByPattern := make(map[string][]protocol.GeneratedPage)
	for _, page := range generated {
		pagesByPattern[page.Pattern] = append(pagesByPattern[page.Pattern], page)
	}
	viewMap := make(map[string]protocol.BuiltView, len(views))
	for _, builtView := range views {
		viewMap[builtView.ID] = builtView
	}
	var process *renderproc.Process
	var err error
	if needsRender {
		runtimeScript := filepath.Join(output, "entries", "runtime.ts")
		if err := os.WriteFile(runtimeScript, []byte(renderproc.RuntimeSource), 0o644); err != nil {
			return nil, err
		}
		bunPath, bunErr := exec.LookPath("bun")
		if bunErr != nil {
			return nil, errors.New("bifrost: bun is required to prerender static routes")
		}
		process, err = renderproc.StartCommand(bunPath, []string{runtimeScript}, output)
		if err != nil {
			return nil, err
		}
		defer func() { _ = process.Close(context.Background()) }()
	}

	routes := make([]protocol.BuiltRoute, 0, len(spec.Routes))
	for _, route := range spec.Routes {
		built := protocol.BuiltRoute{Pattern: route.Pattern, Kind: route.Kind, ViewID: routeViews[route.Pattern]}
		if route.Kind == "static" {
			builtView := viewMap[built.ViewID]
			viewFW := fw
			if builtView.Framework != "" {
				var fwErr error
				viewFW, fwErr = view.For(builtView.Framework)
				if fwErr != nil {
					return nil, fwErr
				}
			}
			var documents []protocol.Document
			var err error
			if development {
				documents, err = writeDevelopmentStaticDocuments(output, builtView, pagesByPattern[route.Pattern], viewFW)
			} else {
				documents, err = renderStaticPages(ctx, process, output, builtView, pagesByPattern[route.Pattern], staticWorkers, limits, viewFW, assetBase)
			}
			if err != nil {
				return nil, err
			}
			built.Documents = documents
		}
		routes = append(routes, built)
	}
	return routes, nil
}

func writeDevelopmentStaticDocuments(output string, builtView protocol.BuiltView, pages []protocol.GeneratedPage, fw view.Framework) ([]protocol.Document, error) {
	documents := make([]protocol.Document, len(pages))
	for index, page := range pages {
		document, err := renderDocument(builtView.Client, page.Props, page.Document, nil, "", fw, "")
		if err != nil {
			return nil, err
		}
		filePath := filepath.Join(output, "pages", digest(page.Path)+".html")
		if err := os.WriteFile(filePath, []byte(document), 0o644); err != nil {
			return nil, err
		}
		ref, err := fileRef(output, filePath)
		if err != nil {
			return nil, err
		}
		documents[index] = protocol.Document{Path: page.Path, File: ref, Props: page.Props, Document: page.Document}
	}
	return documents, nil
}

func renderStaticPages(ctx context.Context, process *renderproc.Process, output string, builtView protocol.BuiltView, pages []protocol.GeneratedPage, workers int, limits protocol.RuntimeLimits, fw view.Framework, assetBase string) ([]protocol.Document, error) {
	if len(pages) == 0 {
		return nil, nil
	}
	ctx, cancel := context.WithCancel(ctx)
	defer cancel()
	documents := make([]protocol.Document, len(pages))
	jobs := make(chan int)
	var group sync.WaitGroup
	var firstErr error
	var errorMu sync.Mutex
	worker := func() {
		defer group.Done()
		for index := range jobs {
			page := pages[index]
			collector := &renderCollector{maxHead: limits.MaxHeadBytes, maxFrame: limits.MaxFrameBytes}
			entry := filepath.Join(output, filepath.FromSlash(builtView.Server.Entry.Path))
			if err := process.Render(ctx, entry, page.Props, collector); err != nil {
				errorMu.Lock()
				if firstErr == nil {
					firstErr = fmt.Errorf("bifrost: prerender %q: %w", page.Path, err)
					cancel()
				}
				errorMu.Unlock()
				continue
			}
			document, err := renderDocument(builtView.Client, page.Props, page.Document, collector.head, collector.body.String(), fw, assetBase)
			if err != nil {
				errorMu.Lock()
				if firstErr == nil {
					firstErr = err
					cancel()
				}
				errorMu.Unlock()
				continue
			}
			filePath := filepath.Join(output, "pages", digest(page.Path)+".html")
			if err := os.WriteFile(filePath, []byte(document), 0o644); err != nil {
				errorMu.Lock()
				if firstErr == nil {
					firstErr = err
					cancel()
				}
				errorMu.Unlock()
				continue
			}
			ref, err := fileRef(output, filePath)
			if err != nil {
				errorMu.Lock()
				if firstErr == nil {
					firstErr = err
					cancel()
				}
				errorMu.Unlock()
				continue
			}
			documents[index] = protocol.Document{Path: page.Path, File: ref, Props: page.Props, Document: page.Document}
		}
	}
	if workers > len(pages) {
		workers = len(pages)
	}
	for range workers {
		group.Add(1)
		go worker()
	}
sending:
	for index := range pages {
		select {
		case jobs <- index:
		case <-ctx.Done():
			break sending
		}
	}
	close(jobs)
	group.Wait()
	if firstErr != nil {
		return nil, firstErr
	}
	return documents, nil
}

type renderCollector struct {
	head     []byte
	body     bytes.Buffer
	maxHead  int
	maxFrame int
}

func (s *renderCollector) Head(head []byte) error {
	if s.head != nil {
		return errors.New("duplicate head")
	}
	if len(head) > s.maxHead {
		return fmt.Errorf("head exceeds %d bytes", s.maxHead)
	}
	s.head = append([]byte{}, head...)
	return nil
}
func (s *renderCollector) Body(body []byte) error {
	if len(body) > s.maxFrame {
		return fmt.Errorf("body frame exceeds %d bytes", s.maxFrame)
	}
	_, err := s.body.Write(body)
	return err
}

func renderDocument(assets protocol.AssetSet, props []byte, document protocol.DocumentAttributes, head []byte, body string, fw view.Framework, assetBase string) (string, error) {
	shell, err := dochtml.NewShellWithBase(assets, fw, assetBase)
	if err != nil {
		return "", err
	}
	var output bytes.Buffer
	if err := shell.Render(&output, head, []byte(body), props, document); err != nil {
		return "", err
	}
	return output.String(), nil
}

func validatePublicOwnership(spec protocol.Spec, assets []protocol.PublicAsset) error {
	mux := http.NewServeMux()
	for _, route := range spec.Routes {
		mux.Handle("GET "+route.Pattern, http.HandlerFunc(func(http.ResponseWriter, *http.Request) {}))
	}
	for _, asset := range assets {
		request := &http.Request{Method: http.MethodGet, URL: &url.URL{Path: asset.URL}}
		_, pattern := mux.Handler(request)
		if pattern != "" && !strings.Contains(pattern, "{path...}") {
			return fmt.Errorf("bifrost: public URL %q conflicts with page pattern %q", asset.URL, strings.TrimPrefix(pattern, "GET "))
		}
	}
	return nil
}

func copyPublic(sourceRoot, output string) ([]protocol.PublicAsset, error) {
	root := filepath.Join(sourceRoot, "public")
	if _, err := os.Stat(root); errors.Is(err, os.ErrNotExist) {
		return nil, nil
	}
	var assets []protocol.PublicAsset
	err := filepath.WalkDir(root, func(filePath string, entry fs.DirEntry, walkErr error) error {
		if walkErr != nil || entry.IsDir() {
			return walkErr
		}
		if entry.Type()&os.ModeSymlink != 0 {
			return fmt.Errorf("bifrost: public symlink %q is not allowed", filePath)
		}
		rel, err := filepath.Rel(root, filePath)
		if err != nil {
			return err
		}
		destination := filepath.Join(output, "public", rel)
		if err := os.MkdirAll(filepath.Dir(destination), 0o755); err != nil {
			return err
		}
		if err := copyFile(filePath, destination); err != nil {
			return err
		}
		publicURL := "/" + filepath.ToSlash(rel)
		if strings.ContainsAny(publicURL, " ?#%{}") {
			return fmt.Errorf("bifrost: public file %q requires URL escaping; rename it", rel)
		}
		ref, err := fileRef(output, destination)
		if err != nil {
			return err
		}
		assets = append(assets, protocol.PublicAsset{URL: publicURL, File: ref})
		return nil
	})
	slices.SortFunc(assets, func(a, b protocol.PublicAsset) int { return strings.Compare(a.URL, b.URL) })
	return assets, err
}

func fileRef(root, filePath string) (protocol.FileRef, error) {
	data, err := os.ReadFile(filePath)
	if err != nil {
		return protocol.FileRef{}, err
	}
	rel, err := filepath.Rel(root, filePath)
	if err != nil {
		return protocol.FileRef{}, err
	}
	return protocol.FileRef{Path: filepath.ToSlash(rel), Hash: digestBytes(data), Size: int64(len(data))}, nil
}

func fileRefsMatch(root string, refs []protocol.FileRef) bool {
	for _, expected := range refs {
		actual, err := fileRef(root, filepath.Join(root, filepath.FromSlash(expected.Path)))
		if err != nil || actual != expected {
			return false
		}
	}
	return true
}

func copyFile(sourcePath, destination string) error {
	source, err := os.Open(sourcePath)
	if err != nil {
		return err
	}
	defer func() { _ = source.Close() }()
	destinationFile, err := os.Create(destination)
	if err != nil {
		return err
	}
	_, copyErr := io.Copy(destinationFile, source)
	closeErr := destinationFile.Close()
	if copyErr != nil {
		return copyErr
	}
	return closeErr
}

func digest(value string) string { return digestBytes([]byte(value)) }
func digestBytes(value []byte) string {
	hash := sha256.Sum256(value)
	return hex.EncodeToString(hash[:])
}
func commandOutput(ctx context.Context, dir, name string, args ...string) (string, error) {
	command := exec.CommandContext(ctx, name, args...)
	command.Dir = dir
	output, err := command.Output()
	return string(output), err
}

func commandError(command *exec.Cmd, err error) error {
	var exit *exec.ExitError
	if errors.As(err, &exit) {
		return fmt.Errorf("bifrost: %s: %w\n%s", strings.Join(command.Args, " "), err, exit.Stderr)
	}
	return fmt.Errorf("bifrost: %s: %w", strings.Join(command.Args, " "), err)
}

func supportedViteVersion(version string) bool {
	parts := strings.Split(strings.TrimSpace(version), ".")
	major, err := strconv.Atoi(parts[0])
	return err == nil && major == 8
}

func supportedBunVersion(version string) bool {
	parts := strings.Split(strings.TrimSpace(version), ".")
	if len(parts) < 2 {
		return false
	}
	major, majorErr := strconv.Atoi(parts[0])
	minor, minorErr := strconv.Atoi(parts[1])
	return majorErr == nil && minorErr == nil && major == 1 && minor >= 3
}
