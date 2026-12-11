package main

import (
	"context"
	"flag"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"strings"

	"github.com/3-lines-studio/bifrost"
	"github.com/3-lines-studio/bifrost/internal/builder"
	"github.com/3-lines-studio/bifrost/internal/protocol"
)

func main() {
	if len(os.Args) < 2 {
		usage()
		os.Exit(2)
	}
	var err error
	switch os.Args[1] {
	case "build":
		err = runBuild(os.Args[2:])
	case "dev":
		err = runDev(os.Args[2:])
	case "init":
		err = runInit(os.Args[2:])
	case "routes":
		err = runRoutes(os.Args[2:])
	case "version":
		fmt.Println(bifrost.Version)
	case "help", "-h", "--help":
		usage()
		return
	default:
		err = fmt.Errorf("unknown command %q", os.Args[1])
	}
	if err != nil {
		reportError(err)
		os.Exit(1)
	}
}

func reportError(err error) {
	message := err.Error()
	if strings.HasPrefix(message, "bifrost:") {
		fmt.Fprintln(os.Stderr, message)
		return
	}
	fmt.Fprintln(os.Stderr, "bifrost:", message)
}

func usage() {
	fmt.Fprintln(os.Stderr, "usage: bifrost <build|dev|init|routes|version> [options]")
}

func runBuild(args []string) error {
	flags := flag.NewFlagSet("build", flag.ContinueOnError)
	output := flags.String("output", "", "build output directory")
	dir := flags.String("C", ".", "working directory")
	staticWorkers := flags.Int("static-workers", 4, "concurrent static render workers")
	renderConcurrency := flags.Int("render-concurrency", 0, "production renderer processes (default two)")
	renderQueue := flags.Int("render-queue", 0, "requests waiting on renderer capacity (default 64)")
	sourceMaps := flags.Bool("sourcemaps", false, "include inline production source maps")
	hostBun := flags.Bool("host-bun", true, "run the renderer with Bun from the host (default); the app shortens by about 105 MB")
	embedBun := flags.Bool("embed-bun", false, "compile Bun into the app binary instead of using the host Bun")
	aot := flags.Bool("aot", false, "compile Bun and SSR views to native machine code ahead of time (requires Bun 1.5+; implies --embed-bun)")
	viteConfig := flags.String("vite-config", "", "path to the Vite configuration file")
	target := flags.String("target", "", "cross-build target (e.g. linux/amd64, linux/arm64)")
	assetBase := flags.String("asset-base", "", "external CDN base URL for /_bifrost/dist/ assets (e.g. https://cdn.example.com)")
	exportDir := flags.String("export", "", "export a Static/Client-only app to a static hosting directory")
	ociOutput := flags.String("oci", "", "write a standalone OCI/Docker image archive tarball (no Docker required)")
	ociRef := flags.String("oci-ref", "bifrost-app:latest", "image tag annotation for --oci")
	ociBase := flags.String("oci-base", "", "base image for --oci (defaults to oven/bun:1-slim for host-Bun SSR, scratch otherwise)")
	var ociCopies, ociEnvs stringSliceFlag
	flags.Var(&ociCopies, "oci-copy", "copy a file or directory into the OCI image (src or src:dst; repeatable)")
	flags.Var(&ociEnvs, "oci-env", "set an environment variable in the OCI image config (KEY=VALUE; repeatable)")
	if err := flags.Parse(args); err != nil {
		return err
	}
	parsedCopies := make([]builder.OCICopy, 0, len(ociCopies))
	for _, raw := range ociCopies {
		cp, err := builder.ParseOCICopy(raw)
		if err != nil {
			return err
		}
		parsedCopies = append(parsedCopies, cp)
	}
	packagePath := "."
	if flags.NArg() > 0 {
		packagePath = flags.Arg(0)
	}
	if flags.NArg() > 1 {
		return fmt.Errorf("build accepts one package path")
	}
	targetOS, targetArch, err := builder.ParseTarget(*target)
	if err != nil {
		return err
	}
	if *ociOutput != "" && targetOS == "" {
		targetOS = "linux"
		targetArch = runtime.GOARCH
	}
	var app *appRouter
	hasServerRoutes := false
	options := builder.Options{
		Package:       packagePath,
		Dir:           *dir,
		Output:        *output,
		StaticWorkers: *staticWorkers,
		SourceMaps:    *sourceMaps,
		HostBun:       *hostBun && !*embedBun && !*aot,
		AOT:           *aot,
		ViteConfig:    *viteConfig,
		AssetBase:     *assetBase,
		TargetOS:      targetOS,
		TargetArch:    targetArch,
		ExportDir:     *exportDir,
		OnDescribe: func(description protocol.DescribeResult) {
			printRouteTable(description, app.routeRows())
			for _, route := range description.Spec.Routes {
				if route.Kind == "server" {
					hasServerRoutes = true
				}
			}
		},
		Version: bifrost.Version,
	}
	var projectRoot, routeRoot string
	var isAppRouter bool
	var isRustApp bool
	if cargoDir, ok := builder.IsCargoProject(*dir, packagePath); ok {
		projectRoot = cargoDir
		if rRoot, ok := isRustAppRouter(cargoDir); ok {
			routeRoot = rRoot
			isRustApp = true
		}
	} else {
		projectRoot, routeRoot, isAppRouter, err = appRouterRoots(*dir, packagePath)
		if err != nil {
			return err
		}
	}
	useFramework(projectRoot)
	ctx := context.Background()
	binaryPath := ""
	if isRustApp {
		prepared, err := prepareRustAppRouter(projectRoot, routeRoot, *renderConcurrency, *renderQueue)
		if err != nil {
			return err
		}
		app = &prepared
		buildExe := *exportDir == "" || *ociOutput != ""
		if err := buildRustAppRouter(ctx, prepared, options, buildExe); err != nil {
			return err
		}
		if *ociOutput != "" {
			built, err := builder.CargoBuildBinaryForTarget(ctx, projectRoot, true, targetOS, targetArch)
			if err != nil {
				return err
			}
			binaryPath = built
		}
	} else if isAppRouter {
		prepared, err := prepareAppRouter(ctx, projectRoot, routeRoot, *renderConcurrency, *renderQueue)
		if err != nil {
			return err
		}
		app = &prepared
		buildExe := *exportDir == "" || *ociOutput != ""
		if err := buildAppRouter(ctx, prepared, options, buildExe); err != nil {
			return err
		}
		binaryPath = prepared.Executable
	} else {
		if err := builder.Build(ctx, options); err != nil {
			return appRouterHint(projectRoot, err)
		}
		if *ociOutput != "" {
			tempDir, err := os.MkdirTemp("", "bifrost-oci-bin-")
			if err != nil {
				return err
			}
			defer func() { _ = os.RemoveAll(tempDir) }()
			binaryPath = filepath.Join(tempDir, "app")
			if err := compileBinary(ctx, *dir, packagePath, binaryPath, targetOS, targetArch); err != nil {
				return err
			}
		}
	}
	if *ociOutput != "" {
		if err := builder.BuildOCI(ctx, builder.OCIOptions{
			OutputPath: *ociOutput,
			BinaryPath: binaryPath,
			WorkDir:    *dir,
			ImageRef:   *ociRef,
			TargetOS:   targetOS,
			TargetArch: targetArch,
			BaseImage:  *ociBase,
			NeedsBun:   hasServerRoutes && options.HostBun,
			Copy:       parsedCopies,
			Env:        ociEnvs,
		}); err != nil {
			return err
		}
	}
	_, _ = fmt.Fprintln(os.Stdout, "Bifrost build complete")
	return nil
}

func compileBinary(ctx context.Context, dir, pkg, outputPath, targetOS, targetArch string) error {
	if cargoDir, ok := builder.IsCargoProject(dir, pkg); ok {
		built, err := builder.CargoBuildBinaryForTarget(ctx, cargoDir, true, targetOS, targetArch)
		if err != nil {
			return err
		}
		data, err := os.ReadFile(built)
		if err != nil {
			return err
		}
		return os.WriteFile(outputPath, data, 0o755)
	}
	command := exec.CommandContext(ctx, "go", "build", "-trimpath", "-buildvcs=false", "-ldflags=-s -w", "-o", outputPath, pkg)
	command.Dir = dir
	command.Stdout = os.Stdout
	command.Stderr = os.Stderr
	if targetOS != "" && targetArch != "" {
		command.Env = overrideEnv(os.Environ(), "CGO_ENABLED=0", "GOOS="+targetOS, "GOARCH="+targetArch)
	}
	return command.Run()
}

func overrideEnv(base []string, overrides ...string) []string {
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

type routeRow struct {
	kind    string
	pattern string
	source  string
}

func printRouteTable(description protocol.DescribeResult, extra []routeRow) {
	rows := make([]routeRow, 0, len(description.Spec.Routes)+len(extra))
	for _, route := range description.Spec.Routes {
		source := route.View
		if route.Framework != "" {
			source += " (" + route.Framework + ")"
		}
		rows = append(rows, routeRow{kind: route.Kind, pattern: route.Pattern, source: source})
	}
	rows = append(rows, extra...)
	_, _ = fmt.Fprintln(os.Stdout, "Bifrost routes:")
	for _, row := range rows {
		_, _ = fmt.Fprintf(os.Stdout, "  %-12s %-30s %s\n", row.kind, row.pattern, row.source)
	}
}

type stringSliceFlag []string

func (s *stringSliceFlag) String() string { return strings.Join(*s, ",") }
func (s *stringSliceFlag) Set(value string) error {
	*s = append(*s, value)
	return nil
}
