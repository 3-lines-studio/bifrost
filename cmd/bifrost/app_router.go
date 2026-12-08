package main

import (
	"bytes"
	"context"
	"crypto/sha256"
	"encoding/hex"
	"errors"
	"fmt"
	"go/format"
	"os"
	"os/exec"
	"path"
	"path/filepath"
	"regexp"
	"runtime"
	"slices"
	"strconv"
	"strings"

	"github.com/3-lines-studio/bifrost"
	"github.com/3-lines-studio/bifrost/internal/builder"
	"github.com/3-lines-studio/bifrost/internal/view"
)

type routeParam struct {
	Name     string
	Value    string
	Segments bool
}

type metadataSource struct {
	View     string
	Generate bool
}

type viewWrapper struct {
	Path     string
	Template bool
}

type appRoute struct {
	Directory    string
	Pattern      string
	Params       []routeParam
	View         string
	Framework    view.Framework
	ImportPath   string
	Alias        string
	PageGo       bool
	HasLoader    bool
	HasStatic    bool
	Mode         string
	HasCache     bool
	CacheIsConst bool
	HasHead      bool
	PropsTS      string
	ErrorViews   []string
	NotFoundView string
	LoadingView  string
	NotFoundPage bool
}

type goDir struct {
	Directory    string
	Pattern      string
	Params       []routeParam
	ImportPath   string
	Alias        string
	Middleware   bool
	Serve        bool
	Configure    bool
	ConfigureErr bool
	HTTPMethods  []string
}

var viewLayer = view.Default()

var viewLayers = []view.Framework{viewLayer}

var viewStyles = viewLayer.Names()

func useFramework(dir string) {
	viewLayers = view.DetectAll(dir)
	viewLayer = viewLayers[0]
	viewStyles = viewLayer.Names()
}

func activeViewLayers() []view.Framework {
	if len(viewLayers) == 0 || viewLayers[0].Name() != viewLayer.Name() {
		return []view.Framework{viewLayer}
	}
	return viewLayers
}

func routeFramework(route appRoute) view.Framework {
	if route.Framework != nil {
		return route.Framework
	}
	return viewLayer
}

func pageFramework(name string) (view.Framework, bool) {
	for _, fw := range activeViewLayers() {
		if name == fw.Names().Page {
			return fw, true
		}
	}
	return nil, false
}

func notFoundFramework(name string) (view.Framework, bool) {
	for _, fw := range activeViewLayers() {
		if name == fw.Names().NotFound {
			return fw, true
		}
	}
	return nil, false
}

func routeViewFramework(name string) (view.Framework, bool) {
	for _, fw := range activeViewLayers() {
		names := fw.Names()
		switch name {
		case names.Layout, names.Template, names.Error, names.NotFound, names.Loading:
			return fw, true
		}
	}
	return nil, false
}

func dirPageFile(dir string) (string, bool) {
	for _, fw := range activeViewLayers() {
		if fileExists(filepath.Join(dir, fw.Names().Page)) {
			return fw.Names().Page, true
		}
	}
	return "", false
}

func expectedPageNames() string {
	layers := activeViewLayers()
	names := make([]string, 0, len(layers))
	for _, fw := range layers {
		names = append(names, fw.Names().Page)
	}
	return strings.Join(names, " or ")
}

func appRouterRoots(dir, packagePath string) (string, string, bool, error) {
	projectRoot := packagePath
	if !filepath.IsAbs(projectRoot) {
		projectRoot = filepath.Join(dir, projectRoot)
	}
	projectRoot, err := filepath.Abs(projectRoot)
	if err != nil {
		return "", "", false, err
	}
	useFramework(projectRoot)
	rootPageName, rootPage := dirPageFile(projectRoot)
	appPageName, appPage := dirPageFile(filepath.Join(projectRoot, "app"))
	if rootPage && appPage {
		return "", "", false, fmt.Errorf("bifrost: both %s and app/%s define the route root", rootPageName, appPageName)
	}
	if rootPage {
		return projectRoot, projectRoot, true, nil
	}
	if appPage {
		return projectRoot, filepath.Join(projectRoot, "app"), true, nil
	}
	if hasPage(filepath.Join(projectRoot, "app")) || hasGoFile(filepath.Join(projectRoot, "app")) || hasMarker(filepath.Join(projectRoot, "app")) {
		return projectRoot, filepath.Join(projectRoot, "app"), true, nil
	}
	if hasPage(projectRoot) || hasMarker(projectRoot) {
		return projectRoot, projectRoot, true, nil
	}
	return projectRoot, "", false, nil
}

func appRouterHint(projectRoot string, err error) error {
	if hasPage(projectRoot) || hasMarker(projectRoot) || !hasGoFile(projectRoot) {
		return err
	}
	return fmt.Errorf("%w\nbifrost: %s has route.go but no %s and no app directory; an App Router app needs one of them", err, filepath.ToSlash(projectRoot), expectedPageNames())
}

func walkTree(root string, match func(path string, entry os.DirEntry) bool) bool {
	found := false
	_ = filepath.WalkDir(root, func(filePath string, entry os.DirEntry, walkErr error) error {
		if walkErr != nil {
			return nil
		}
		if entry.IsDir() && entry.Name() == ".bifrost" {
			return filepath.SkipDir
		}
		if filePath != root && match(filePath, entry) {
			found = true
			return filepath.SkipAll
		}
		return nil
	})
	return found
}

func hasPage(root string) bool {
	return walkTree(root, func(_ string, entry os.DirEntry) bool {
		if entry.IsDir() {
			return false
		}
		_, ok := pageFramework(entry.Name())
		return ok
	})
}

func hasGoFile(root string) bool {
	return walkTree(root, func(_ string, entry os.DirEntry) bool {
		return !entry.IsDir() && isRouterGoFile(entry.Name())
	})
}

func hasMarker(root string) bool {
	return walkTree(root, func(_ string, entry os.DirEntry) bool {
		return entry.IsDir() && isMarkerName(entry.Name())
	})
}

func isRouterGoFile(name string) bool {
	return name == "route.go" || name == "middleware.go" || name == "server.go"
}

func isMarkerName(name string) bool {
	if strings.HasPrefix(name, "_") {
		return true
	}
	if strings.HasSuffix(name, "~") {
		return true
	}
	return strings.TrimRight(name, "_") != name
}

type appRouter struct {
	ProjectRoot string
	WorkDir     string
	Package     string
	Output      string
	Executable  string
	RouteParams map[string][]string
	Rows        []routeRow
}

func (a *appRouter) routeRows() []routeRow {
	if a == nil {
		return nil
	}
	return a.Rows
}

func goRouteRows(goDirs []goDir) []routeRow {
	var rows []routeRow
	for _, directory := range goDirs {
		for _, method := range directory.HTTPMethods {
			rows = append(rows, routeRow{kind: "api", pattern: strings.ToUpper(method) + " " + directory.Pattern, source: path.Join(directory.Directory, "route.go")})
		}
		if directory.Middleware {
			rows = append(rows, routeRow{kind: "middleware", pattern: middlewareScope(directory.Pattern), source: path.Join(directory.Directory, "middleware.go")})
		}
	}
	return rows
}

func middlewareScope(pattern string) string {
	prefix := strings.TrimSuffix(pattern, "/{$}")
	if prefix == "" {
		return "/*"
	}
	return prefix + "/*"
}

func prepareAppRouter(ctx context.Context, projectRoot, routeRoot string, renderConcurrency, renderQueue int) (appRouter, error) {
	if renderConcurrency < 0 {
		return appRouter{}, errors.New("bifrost: render concurrency must not be negative")
	}
	routes, err := discoverRoutes(routeRoot)
	if err != nil {
		return appRouter{}, err
	}
	goDirs, err := discoverGoDirs(routeRoot)
	if err != nil {
		return appRouter{}, err
	}
	if len(routes) == 0 && len(goDirs) == 0 {
		return appRouter{}, fmt.Errorf("bifrost: no %s or route.go found under %s", expectedPageNames(), routeRoot)
	}
	routes, err = appendNotFoundRoutes(routeRoot, routes)
	if err != nil {
		return appRouter{}, err
	}
	module, err := resolveModule(ctx, routeRoot, routes, len(goDirs) > 0)
	if err != nil {
		return appRouter{}, err
	}
	modulePath, moduleDir := module.Path, module.Dir
	generated := filepath.Join(projectRoot, ".bifrost", "app")
	if err := os.MkdirAll(generated, 0o755); err != nil {
		return appRouter{}, err
	}
	inspected, err := inspectAppPackages(ctx, moduleDir, appPackagePaths(modulePath, routes, goDirs))
	if err != nil {
		return appRouter{}, err
	}
	for index := range routes {
		if !routes[index].PageGo {
			continue
		}
		if routes[index].ImportPath == "" {
			routes[index].ImportPath = modulePath
		} else {
			routes[index].ImportPath = modulePath + "/" + filepath.ToSlash(routes[index].ImportPath)
		}
		pkg := inspected[routes[index].ImportPath]
		routes[index].HasLoader = pkg.hasFunc("Load")
		routes[index].HasStatic = pkg.hasFunc("Static")
		if pkg.hasFunc("Cache") {
			routes[index].HasCache = true
		} else if _, ok := pkg.constString("Cache"); ok {
			routes[index].HasCache = true
			routes[index].CacheIsConst = true
		}
		if mode, ok := pkg.constString("Mode"); ok {
			switch mode {
			case "", "server", "static", "client":
				routes[index].Mode = mode
			default:
				return appRouter{}, fmt.Errorf("bifrost: %s/page.go has unsupported Mode %q (use \"server\", \"static\", or \"client\")", routes[index].Directory, mode)
			}
		}
		if routes[index].HasLoader && routes[index].HasStatic {
			return appRouter{}, fmt.Errorf("bifrost: %s/page.go exports both Load and Static; keep one", routes[index].Directory)
		}
		if routes[index].HasLoader && (routes[index].Mode == "static" || routes[index].Mode == "client") {
			return appRouter{}, fmt.Errorf("bifrost: %s/page.go exports Load with Mode %q", routes[index].Directory, routes[index].Mode)
		}
		if routes[index].HasStatic && routes[index].Mode == "client" {
			return appRouter{}, fmt.Errorf("bifrost: %s/page.go exports Static with Mode \"client\"", routes[index].Directory)
		}
		if routes[index].Mode == "static" && !routes[index].HasStatic && len(routes[index].Params) > 0 {
			return appRouter{}, fmt.Errorf("bifrost: dynamic static route %s requires a Static generator in page.go", routes[index].Directory)
		}
		if pkg != nil {
			routes[index].PropsTS = pkg.LoadPropsTS
		}
	}
	for index := range goDirs {
		if goDirs[index].Directory == "." {
			goDirs[index].ImportPath = modulePath
		} else {
			goDirs[index].ImportPath = modulePath + "/" + filepath.ToSlash(goDirs[index].Directory)
		}
		pkg := inspected[goDirs[index].ImportPath]
		goDirs[index].Middleware = pkg.hasFunc("Middleware")
		goDirs[index].Serve = pkg.hasFunc("Serve")
		goDirs[index].Configure = pkg.hasFunc("Configure")
		if pkg != nil {
			goDirs[index].ConfigureErr = pkg.ConfigureReturnsError
		}
		if (goDirs[index].Serve || goDirs[index].Configure) && goDirs[index].Directory != "." {
			return appRouter{}, fmt.Errorf("bifrost: server.go is only valid at the app root")
		}
		for _, method := range []string{"Get", "Post", "Put", "Patch", "Delete", "Head", "Options"} {
			if pkg.hasFunc(method) {
				goDirs[index].HTTPMethods = append(goDirs[index].HTTPMethods, method)
			}
		}
	}
	aliases := make(map[string]string)
	for index := range routes {
		if routes[index].PageGo {
			routes[index].Alias = importAlias(aliases, routes[index].ImportPath)
		}
	}
	for index := range goDirs {
		goDirs[index].Alias = importAlias(aliases, goDirs[index].ImportPath)
	}
	pagePatterns := make(map[string]appRoute, len(routes))
	for _, route := range routes {
		pagePatterns[route.Pattern] = route
	}
	for _, directory := range goDirs {
		route, exists := pagePatterns[directory.Pattern]
		if !exists {
			continue
		}
		for _, method := range directory.HTTPMethods {
			if method == "Get" || method == "Head" {
				return appRouter{}, fmt.Errorf("bifrost: %s in %s/route.go conflicts with %s", method, directory.Directory, routeFramework(route).Names().Page)
			}
		}
	}
	if err := writeViews(projectRoot, routeRoot, routes); err != nil {
		return appRouter{}, err
	}
	if err := writeAppRouterTypes(projectRoot, routes); err != nil {
		return appRouter{}, err
	}
	// A package that answers os.Args turns the app binary into a multi-command
	// one: a cron job or a migration runs `./app <command>` instead of shipping a
	// second binary.
	commandsImport := ""
	if moduleDir != "" && inspectDirForSymbol(filepath.Join(moduleDir, "commands"), "Run") {
		commandsImport = module.Root + "/commands"
	}
	if err := writeAppRouterMain(projectRoot, generated, routes, goDirs, renderConcurrency, renderQueue, commandsImport); err != nil {
		return appRouter{}, err
	}
	if err := prepareAppRouterModule(ctx, generated, moduleDir); err != nil {
		return appRouter{}, err
	}
	if err := os.MkdirAll(filepath.Join(generated, "build"), 0o755); err != nil {
		return appRouter{}, err
	}
	if err := os.WriteFile(filepath.Join(generated, "build", "embed.placeholder"), nil, 0o644); err != nil {
		return appRouter{}, err
	}
	return appRouter{ProjectRoot: projectRoot, WorkDir: generated, Package: ".", Output: filepath.Join(generated, "build"), Executable: filepath.Join(projectRoot, ".bifrost", "bifrost-app"), RouteParams: routeParams(routes), Rows: goRouteRows(goDirs)}, nil
}

func routeParams(routes []appRoute) map[string][]string {
	params := make(map[string][]string, len(routes))
	for _, route := range routes {
		if len(route.Params) == 0 {
			continue
		}
		names := make([]string, 0, len(route.Params))
		for _, param := range route.Params {
			names = append(names, param.Name)
		}
		params[route.Pattern] = names
	}
	return params
}

func discoverRoutes(root string) ([]appRoute, error) {
	var routes []appRoute
	patterns := make(map[string]string)
	err := filepath.WalkDir(root, func(filePath string, entry os.DirEntry, walkErr error) error {
		if walkErr != nil {
			return walkErr
		}
		if skip, err := skipDirectory(filePath, entry); err != nil {
			return err
		} else if skip {
			return filepath.SkipDir
		}
		if entry.IsDir() {
			return nil
		}
		fw, isPage := pageFramework(entry.Name())
		if !isPage {
			viewFW, ok := routeViewFramework(entry.Name())
			if !ok || !hasHeadExport(filePath) {
				return nil
			}
			relative, err := filepath.Rel(root, filePath)
			if err != nil {
				return err
			}
			return fmt.Errorf("bifrost: %s exports Head; keep it in %s", filepath.ToSlash(relative), viewFW.Names().Page)
		}
		directory := filepath.Dir(filePath)
		relative, err := filepath.Rel(root, directory)
		if err != nil {
			return err
		}
		pattern, params, err := routePattern(relative)
		if err != nil {
			return fmt.Errorf("bifrost: route %s: %w", filepath.ToSlash(relative), err)
		}
		viewPath := filepath.ToSlash(strings.TrimPrefix(filePath, root+string(filepath.Separator)))
		if previous := patterns[pattern]; previous != "" {
			return fmt.Errorf("bifrost: duplicate route %q from %s and %s", pattern, previous, viewPath)
		}
		patterns[pattern] = viewPath
		route := appRoute{Directory: filepath.ToSlash(relative), Pattern: pattern, Params: params, View: viewPath, Framework: fw, HasHead: hasHeadExport(filePath)}
		if _, err := os.Stat(filepath.Join(directory, "page.go")); err == nil {
			route.PageGo = true
			route.ImportPath = filepath.ToSlash(relative)
			if relative == "." {
				route.ImportPath = ""
			}
		}
		routes = append(routes, route)
		return nil
	})
	if err != nil {
		return nil, err
	}
	slices.SortFunc(routes, func(a, b appRoute) int { return strings.Compare(a.Pattern, b.Pattern) })
	return routes, nil
}

func appendNotFoundRoutes(root string, routes []appRoute) ([]appRoute, error) {
	pageFWByDir := make(map[string]string, len(routes))
	for _, route := range routes {
		if !route.NotFoundPage {
			pageFWByDir[route.Directory] = routeFramework(route).Name()
		}
	}
	type candidate struct {
		view string
		fw   view.Framework
	}
	byDir := make(map[string][]candidate)
	err := filepath.WalkDir(root, func(filePath string, entry os.DirEntry, walkErr error) error {
		if walkErr != nil {
			return walkErr
		}
		if skip, err := skipDirectory(filePath, entry); err != nil {
			return err
		} else if skip {
			return filepath.SkipDir
		}
		if entry.IsDir() {
			return nil
		}
		fw, ok := notFoundFramework(entry.Name())
		if !ok {
			return nil
		}
		relative, err := filepath.Rel(root, filepath.Dir(filePath))
		if err != nil {
			return err
		}
		dir := filepath.ToSlash(relative)
		byDir[dir] = append(byDir[dir], candidate{
			view: filepath.ToSlash(strings.TrimPrefix(filePath, root+string(filepath.Separator))),
			fw:   fw,
		})
		return nil
	})
	if err != nil {
		return nil, err
	}
	dirs := make([]string, 0, len(byDir))
	for dir := range byDir {
		dirs = append(dirs, dir)
	}
	slices.Sort(dirs)
	layers := activeViewLayers()
	for _, dir := range dirs {
		candidates := byDir[dir]
		chosen := candidates[0]
		if preferred := pageFWByDir[dir]; preferred != "" {
			for _, item := range candidates {
				if item.fw.Name() == preferred {
					chosen = item
					break
				}
			}
		} else {
		pickLayer:
			for _, fw := range layers {
				for _, item := range candidates {
					if item.fw.Name() == fw.Name() {
						chosen = item
						break pickLayer
					}
				}
			}
		}
		base, _, err := routePattern(dir)
		if err != nil {
			return nil, err
		}
		pattern := strings.TrimSuffix(base, "/{$}") + "/{path...}"
		routes = append(routes, appRoute{Directory: dir, Pattern: pattern, View: chosen.view, Framework: chosen.fw, NotFoundPage: true})
	}
	slices.SortFunc(routes, func(a, b appRoute) int { return strings.Compare(a.Pattern, b.Pattern) })
	return routes, nil
}

func discoverGoDirs(root string) ([]goDir, error) {
	byDirectory := make(map[string]goDir)
	err := filepath.WalkDir(root, func(filePath string, entry os.DirEntry, walkErr error) error {
		if walkErr != nil {
			return walkErr
		}
		if skip, err := skipDirectory(filePath, entry); err != nil {
			return err
		} else if skip {
			return filepath.SkipDir
		}
		if entry.IsDir() || !isRouterGoFile(entry.Name()) {
			return nil
		}
		relative, err := filepath.Rel(root, filepath.Dir(filePath))
		if err != nil {
			return err
		}
		pattern, params, err := routePattern(relative)
		if err != nil {
			return fmt.Errorf("bifrost: route %s: %w", filepath.ToSlash(relative), err)
		}
		directory := filepath.ToSlash(relative)
		item := byDirectory[directory]
		item.Directory = directory
		item.Pattern = pattern
		item.Params = params
		byDirectory[directory] = item
		return nil
	})
	if err != nil {
		return nil, err
	}
	items := make([]goDir, 0, len(byDirectory))
	for _, item := range byDirectory {
		items = append(items, item)
	}
	slices.SortFunc(items, func(a, b goDir) int { return strings.Compare(a.Directory, b.Directory) })
	return items, nil
}

func writeViews(projectRoot, routeRoot string, routes []appRoute) error {
	views := filepath.Join(projectRoot, ".bifrost", "views")
	if err := os.RemoveAll(views); err != nil {
		return err
	}
	if err := os.MkdirAll(views, 0o755); err != nil {
		return err
	}
	metadataFrameworks := make(map[string]view.Framework)
	for index := range routes {
		fw := routeFramework(routes[index])
		names := fw.Names()
		wrappers := inheritedWrappers(routeRoot, routes[index].Directory, fw)
		layouts := make([]string, 0, len(wrappers))
		for _, wrapper := range wrappers {
			if !wrapper.Template {
				layouts = append(layouts, wrapper.Path)
			}
		}
		errors := inheritedFiles(routeRoot, routes[index].Directory, names.Error)
		notFound := inheritedFiles(routeRoot, routes[index].Directory, names.NotFound)
		loadings := inheritedFiles(routeRoot, routes[index].Directory, names.Loading)
		if routes[index].NotFoundPage {
			errors = nil
			notFound = nil
			loadings = nil
		}
		routes[index].ErrorViews = errors
		if len(notFound) > 0 {
			routes[index].NotFoundView = notFound[len(notFound)-1]
		}
		if len(loadings) > 0 {
			routes[index].LoadingView = loadings[len(loadings)-1]
		}
		pageView := filepath.Join(routeRoot, filepath.FromSlash(routes[index].View))
		metadata, err := metadataSources(append(slices.Clone(layouts), pageView))
		if err != nil {
			return err
		}
		if routes[index].HasHead && len(metadata) > 0 {
			return fmt.Errorf("bifrost: %s exports both Head and metadata; keep one", filepath.ToSlash(routes[index].View))
		}
		pageExport := "Page"
		if routes[index].NotFoundPage {
			pageExport = "NotFound"
		}
		pageImport, err := sourceImport(pageView, pageExport, "RoutePage", fw)
		if err != nil {
			return err
		}
		spec := view.Spec{
			Page:              pageImport,
			NotFoundPage:      routes[index].NotFoundPage,
			MetadataUsesProps: metadataUsesProps(metadata),
		}
		for metadataIndex, source := range metadata {
			name, local := "metadata", fmt.Sprintf("Metadata%d", metadataIndex)
			if source.Generate {
				name, local = "generateMetadata", fmt.Sprintf("GenerateMetadata%d", metadataIndex)
			}
			spec.Metadata = append(spec.Metadata, view.Metadata{Import: view.Import{Path: source.View, Name: name, As: local}, Generate: source.Generate})
		}
		if len(metadata) > 0 {
			metadataFrameworks[fw.Name()] = fw
		}
		for wrapperIndex, wrapper := range wrappers {
			name := "Layout"
			if wrapper.Template {
				name = "Template"
			}
			imported, err := sourceImport(wrapper.Path, name, fmt.Sprintf("%s%d", name, wrapperIndex), fw)
			if err != nil {
				return err
			}
			key := strings.TrimPrefix(filepath.ToSlash(wrapper.Path), filepath.ToSlash(routeRoot)+"/")
			spec.Wrappers = append(spec.Wrappers, view.Wrapper{Import: imported, Key: key, Template: wrapper.Template})
		}
		for errorIndex, errorView := range routes[index].ErrorViews {
			imported, err := sourceImport(errorView, "Error", fmt.Sprintf("ErrorPage%d", errorIndex), fw)
			if err != nil {
				return err
			}
			spec.Errors = append(spec.Errors, imported)
		}
		if routes[index].NotFoundView != "" {
			imported, err := sourceImport(routes[index].NotFoundView, "NotFound", "NotFound", fw)
			if err != nil {
				return err
			}
			spec.NotFound = &imported
		}
		if routes[index].LoadingView != "" {
			imported, err := sourceImport(routes[index].LoadingView, "Loading", "RouteLoading", fw)
			if err != nil {
				return err
			}
			spec.Loading = &imported
		}
		output, err := fw.ViewModule(spec)
		if err != nil {
			return err
		}
		ext := output.Ext
		if ext == "" {
			ext = fw.Extension()
		}
		name := fmt.Sprintf("page-%d%s", index, ext)
		if err := os.WriteFile(filepath.Join(views, name), []byte(output.Main), 0o644); err != nil {
			return err
		}
		routes[index].View = ".bifrost/views/" + name
		if output.Pending != "" {
			pendingName := fmt.Sprintf("page-%d-pending%s", index, ext)
			if err := os.WriteFile(filepath.Join(views, pendingName), []byte(output.Pending), 0o644); err != nil {
				return err
			}
			navName := fmt.Sprintf("page-%d-nav.ts", index)
			nav := "export { default } from " + strconv.Quote("./"+name) + ";\nexport { default as renderPending } from " + strconv.Quote("./"+pendingName) + ";\n"
			if err := os.WriteFile(filepath.Join(views, navName), []byte(nav), 0o644); err != nil {
				return err
			}
			routes[index].View = ".bifrost/views/" + navName
		}
	}
	for _, fw := range metadataFrameworks {
		if err := os.WriteFile(filepath.Join(views, fw.Names().Metadata), []byte(fw.MetadataModule()), 0o644); err != nil {
			return err
		}
	}
	return nil
}

func sourceImport(filePath, name, local string, fw view.Framework) (view.Import, error) {
	data, err := os.ReadFile(filePath)
	if err != nil {
		return view.Import{}, err
	}
	defaultExport := defaultExportPattern.Match(data) || (fw.DefaultExports() && strings.HasSuffix(filePath, fw.Extension()))
	return view.Import{Path: filePath, Name: name, As: local, Default: defaultExport}, nil
}

func metadataUsesProps(sources []metadataSource) bool {
	return slices.ContainsFunc(sources, func(source metadataSource) bool { return source.Generate })
}

var headExportPattern = regexp.MustCompile(`(?m)^\s*export\s+(?:function|const|let|var)\s+Head\b`)

var pseudoVersionPattern = regexp.MustCompile(`[.-]\d{14}-[0-9a-f]{12}(\+dirty)?$`)

func developmentVersion(version string) bool {
	return !strings.HasPrefix(version, "v") || pseudoVersionPattern.MatchString(version)
}

var defaultExportPattern = regexp.MustCompile(`(?m)^\s*export\s+default\b`)

var metadataExportPattern = regexp.MustCompile(`(?m)^\s*export\s+(?:const|let|var)\s+metadata\b`)

var generateMetadataExportPattern = regexp.MustCompile(`(?m)^\s*export\s+(?:async\s+)?(?:function|const|let|var)\s+generateMetadata\b`)

func hasHeadExport(filePath string) bool {
	data, err := os.ReadFile(filePath)
	return err == nil && headExportPattern.MatchString(stripRustComments(string(data)))
}

func isRouteView(name string) bool {
	_, ok := routeViewFramework(name)
	return ok
}

func hasMetadataExport(filePath string) bool {
	data, err := os.ReadFile(filePath)
	return err == nil && metadataExportPattern.MatchString(stripRustComments(string(data)))
}

func hasGenerateMetadataExport(filePath string) bool {
	data, err := os.ReadFile(filePath)
	return err == nil && generateMetadataExportPattern.MatchString(stripRustComments(string(data)))
}

func metadataSources(views []string) ([]metadataSource, error) {
	sources := make([]metadataSource, 0, len(views))
	for _, view := range views {
		static, generated := hasMetadataExport(view), hasGenerateMetadataExport(view)
		if static && generated {
			return nil, fmt.Errorf("bifrost: %s exports both metadata and generateMetadata; keep one", filepath.ToSlash(view))
		}
		if static || generated {
			sources = append(sources, metadataSource{View: view, Generate: generated})
		}
	}
	return sources, nil
}

func inheritedWrappers(root, directory string, fw view.Framework) []viewWrapper {
	names := fw.Names()
	var wrappers []viewWrapper
	appendDirectory := func(current string) {
		for _, name := range []string{names.Layout, names.Template} {
			path := filepath.Join(root, current, name)
			if fileExists(path) {
				wrappers = append(wrappers, viewWrapper{Path: path, Template: name == names.Template})
			}
		}
	}
	appendDirectory(".")
	if directory != "." {
		current := "."
		for _, part := range strings.Split(directory, "/") {
			current = filepath.Join(current, part)
			appendDirectory(current)
		}
	}
	return wrappers
}

func inheritedFiles(root, directory, name string) []string {
	var files []string
	current := "."
	if fileExists(filepath.Join(root, name)) {
		files = append(files, filepath.Join(root, name))
	}
	if directory == "." {
		return files
	}
	for _, part := range strings.Split(directory, "/") {
		current = filepath.Join(current, part)
		filePath := filepath.Join(root, current, name)
		if fileExists(filePath) {
			files = append(files, filePath)
		}
	}
	return files
}

func fileExists(filePath string) bool {
	_, err := os.Stat(filePath)
	return err == nil
}

func skipDirectory(filePath string, entry os.DirEntry) (bool, error) {
	if !entry.IsDir() {
		return false, nil
	}
	if entry.Name() == ".bifrost" {
		return true, nil
	}
	if strings.HasPrefix(entry.Name(), "_") {
		return true, privateDirectory(filePath)
	}
	return false, nil
}

func privateDirectory(directory string) error {
	var offender string
	err := filepath.WalkDir(directory, func(filePath string, entry os.DirEntry, walkErr error) error {
		if walkErr != nil || offender != "" {
			return walkErr
		}
		if !entry.IsDir() {
			if _, isPage := pageFramework(entry.Name()); isPage || entry.Name() == "route.go" {
				offender = filePath
			}
		}
		return nil
	})
	if err != nil {
		return err
	}
	if offender == "" {
		return nil
	}
	return fmt.Errorf("bifrost: %s: folders with a leading _ are never routed; rename %s to route it", filepath.ToSlash(offender), filepath.ToSlash(filepath.Dir(offender)))
}

func routePattern(relative string) (string, []routeParam, error) {
	if relative == "." {
		return "/{$}", nil, nil
	}
	parts := strings.Split(filepath.ToSlash(relative), "/")
	segments := make([]string, 0, len(parts))
	var params []routeParam
	for index, part := range parts {
		segment, param, err := routeSegment(part, index == len(parts)-1)
		if err != nil {
			return "", nil, err
		}
		if param == nil {
			if segment != "" {
				segments = append(segments, segment)
			}
			continue
		}
		if err := appendRouteParam(&params, *param); err != nil {
			return "", nil, err
		}
		segments = append(segments, segment)
	}
	if len(segments) == 0 {
		return "/{$}", params, nil
	}
	return "/" + strings.Join(segments, "/"), params, nil
}

func routeSegment(part string, last bool) (string, *routeParam, error) {
	if err := checkSegmentName(part); err != nil {
		return "", nil, err
	}
	if strings.HasSuffix(part, "~") {
		name := strings.TrimSuffix(part, "~")
		if name == "" || strings.HasSuffix(name, "_") {
			return "", nil, fmt.Errorf("invalid route group %s", part)
		}
		return "", nil, nil
	}
	trailing := len(part) - len(strings.TrimRight(part, "_"))
	if trailing == 0 {
		return part, nil, nil
	}
	if trailing > 2 {
		return "", nil, fmt.Errorf("%s: use one _ for a parameter and __ for the remaining path", part)
	}
	name := strings.TrimRight(part, "_")
	if name == "" {
		return "", nil, fmt.Errorf("invalid parameter %s", part)
	}
	if trailing == 2 && !last {
		return "", nil, fmt.Errorf("the %s parameter must be the last segment", part)
	}
	value := pathValueName(name)
	suffix := ""
	if trailing == 2 {
		suffix = "..."
	}
	return "{" + value + suffix + "}", &routeParam{Name: name, Value: value, Segments: trailing == 2}, nil
}

func appendRouteParam(params *[]routeParam, param routeParam) error {
	for _, existing := range *params {
		if existing.Name == param.Name {
			return fmt.Errorf("duplicate parameter %s", param.Name)
		}
		if existing.Value == param.Value {
			return fmt.Errorf("parameters %s and %s share the name %s in Go", param.Name, existing.Name, param.Value)
		}
	}
	*params = append(*params, param)
	return nil
}

func checkSegmentName(part string) error {
	if part == "" || part == "." || part == ".." {
		return fmt.Errorf("invalid segment %q", part)
	}
	for _, r := range part {
		if goIdentifierRune(r) || r == '-' || r == '.' || r == '+' || r == '~' {
			continue
		}
		switch r {
		case '[', ']':
			return fmt.Errorf("%s: brackets are not valid; name the folder %s", part, parameterFolder(part))
		case '(', ')':
			return fmt.Errorf("%s: parentheses are not valid; name the folder %s~", part, strings.Trim(part, "()"))
		case '@':
			return fmt.Errorf("%s: parallel route folders are not supported", part)
		}
		return fmt.Errorf("invalid character %q in segment %s", r, part)
	}
	return nil
}

func parameterFolder(part string) string {
	name := strings.TrimRight(strings.TrimLeft(part, "["), "]")
	if rest, ok := strings.CutPrefix(name, "..."); ok {
		return rest + "__"
	}
	return name + "_"
}

func pathValueName(name string) string {
	if goIdentifier(name) {
		return name
	}
	var value strings.Builder
	for _, r := range name {
		if goIdentifierRune(r) {
			value.WriteRune(r)
			continue
		}
		value.WriteRune('_')
	}
	if !goIdentifier(value.String()) {
		return "_" + value.String()
	}
	return value.String()
}

func goIdentifier(value string) bool {
	for index, r := range value {
		if !goIdentifierRune(r) {
			return false
		}
		if index == 0 && r >= '0' && r <= '9' {
			return false
		}
	}
	return value != ""
}

func goIdentifierRune(r rune) bool {
	switch {
	case r >= 'a' && r <= 'z', r >= 'A' && r <= 'Z', r >= '0' && r <= '9':
		return true
	}
	return r == '_'
}

// moduleInfo is where the app lives: the module that holds it, the import path
// of the module, and the import path of the route root inside it.
type moduleInfo struct {
	Dir string
	// Root is the import path of the module, e.g. example.com/site.
	Root string
	// Path is the import path of the route root, e.g. example.com/site/app.
	Path string
}

func resolveModule(ctx context.Context, root string, routes []appRoute, hasGo bool) (moduleInfo, error) {
	for _, route := range routes {
		hasGo = hasGo || route.PageGo
	}
	if !hasGo {
		return moduleInfo{}, nil
	}
	command := exec.CommandContext(ctx, "go", "env", "GOMOD")
	command.Dir = root
	output, err := command.Output()
	if err != nil {
		return moduleInfo{}, err
	}
	modFile := strings.TrimSpace(string(output))
	if modFile == "" || modFile == os.DevNull {
		return moduleInfo{}, errors.New("bifrost: Go App Router files require an applicable go.mod")
	}
	moduleDir := filepath.Dir(modFile)
	data, err := os.ReadFile(modFile)
	if err != nil {
		return moduleInfo{}, err
	}
	fields := strings.Fields(string(data))
	if len(fields) < 2 || fields[0] != "module" {
		return moduleInfo{}, fmt.Errorf("bifrost: cannot read module path from %s", modFile)
	}
	relativeRoot, err := filepath.Rel(moduleDir, root)
	if err != nil || relativeRoot == ".." || strings.HasPrefix(relativeRoot, ".."+string(filepath.Separator)) {
		return moduleInfo{}, fmt.Errorf("bifrost: app root is outside module %s", moduleDir)
	}
	module := moduleInfo{Dir: moduleDir, Root: fields[1], Path: fields[1]}
	if relativeRoot != "." {
		module.Path += "/" + filepath.ToSlash(relativeRoot)
	}
	return module, nil
}

func importAlias(aliases map[string]string, importPath string) string {
	if alias := aliases[importPath]; alias != "" {
		return alias
	}
	alias := fmt.Sprintf("route%d", len(aliases))
	aliases[importPath] = alias
	return alias
}

func appPackagePaths(modulePath string, routes []appRoute, goDirs []goDir) []string {
	paths := make([]string, 0, len(routes)+len(goDirs))
	join := func(relative string) string {
		if relative == "" || relative == "." {
			return modulePath
		}
		return modulePath + "/" + filepath.ToSlash(relative)
	}
	for _, route := range routes {
		if route.PageGo {
			paths = append(paths, join(route.ImportPath))
		}
	}
	for _, directory := range goDirs {
		paths = append(paths, join(directory.Directory))
	}
	return paths
}

func checkAppPackages(ctx context.Context, dir string, importPaths []string) error {
	_, err := inspectAppPackages(ctx, dir, importPaths)
	return err
}

func standardImports() string {
	imports := "\t\"bytes\"\n\t\"context\"\n\t\"encoding/json\"\n\t\"errors\"\n\t\"log\"\n\t\"net/http\"\n\t\"os\"\n\t\"os/signal\"\n\t\"reflect\"\n\t\"strings\"\n"
	return imports + "\t\"syscall\"\n\t\"time\"\n"
}

func paramsLiteral(params []routeParam) string {
	values := make([]string, 0, len(params))
	for _, param := range params {
		value := "r.PathValue(" + strconv.Quote(param.Value) + ")"
		if param.Segments {
			value = "requestSegments(" + value + ")"
		}
		values = append(values, strconv.Quote(param.Name)+": "+value)
	}
	return "map[string]any{" + strings.Join(values, ", ") + "}"
}

func writeRequestProps(loaders *strings.Builder, segments, staticPages bool) {
	loaders.WriteString("func requestPage(r *http.Request, params map[string]any, props any, fallbacks int) (any, error) {\n\tdata, ok := props.(bifrost.PageData)\n\tif !ok {\n\t\tif ptr, isPtr := props.(*bifrost.PageData); isPtr && ptr != nil {\n\t\t\tdata = *ptr\n\t\t} else {\n\t\t\tdata = bifrost.PageData{Props: props}\n\t\t}\n\t}\n\tbase, err := requestPropsJSON(data.Props)\n\tif err != nil {\n\t\treturn nil, err\n\t}\n\tparamsJSON := []byte(\"{}\")\n\tif len(params) > 0 {\n\t\tparamsJSON, err = json.Marshal(params)\n\t\tif err != nil {\n\t\t\treturn nil, err\n\t\t}\n\t}\n\tsearchJSON := []byte(\"{}\")\n\tif r.URL.RawQuery != \"\" {\n\t\tsearchJSON, err = json.Marshal(requestSearchParams(r))\n\t\tif err != nil {\n\t\t\treturn nil, err\n\t\t}\n\t}\n\tpathJSON, err := json.Marshal(r.URL.EscapedPath())\n\tif err != nil {\n\t\treturn nil, err\n\t}\n\tout := make([]byte, 0, len(base)+len(paramsJSON)+len(searchJSON)+len(pathJSON)+42)\n\tif len(base) == 2 {\n\t\tout = append(out, '{')\n\t} else {\n\t\tout = append(out, base[:len(base)-1]...)\n\t\tout = append(out, ',')\n\t}\n\tout = append(out, `\"params\":`...)\n\tout = append(out, paramsJSON...)\n\tout = append(out, `,\"searchParams\":`...)\n\tout = append(out, searchJSON...)\n\tout = append(out, `,\"pathname\":`...)\n\tout = append(out, pathJSON...)\n\tout = append(out, '}')\n\tdata.Props = bifrost.RawProps(out)\n\tdata.ErrorFallbacks = fallbacks\n\treturn data, nil\n}\n\n")
	loaders.WriteString("func requestPropsJSON(props any) ([]byte, error) {\n\tif props == nil {\n\t\treturn []byte(\"{}\"), nil\n\t}\n\tif raw, ok := props.(bifrost.RawProps); ok {\n\t\tif len(raw) == 0 {\n\t\t\treturn []byte(\"{}\"), nil\n\t\t}\n\t\tvar compact bytes.Buffer\n\t\tcompact.Grow(len(raw))\n\t\tif err := json.Compact(&compact, raw); err != nil {\n\t\t\treturn nil, errors.New(\"bifrost: a page loader must return a map with string keys, a struct, or bifrost.PageData with one\")\n\t\t}\n\t\tb := compact.Bytes()\n\t\tif len(b) < 2 || b[0] != '{' || b[len(b)-1] != '}' {\n\t\t\treturn nil, errors.New(\"bifrost: a page loader must return a map with string keys, a struct, or bifrost.PageData with one\")\n\t\t}\n\t\treturn b, nil\n\t}\n\tencoded, err := json.Marshal(props)\n\tif err != nil {\n\t\treturn nil, err\n\t}\n\tif bytes.Equal(encoded, []byte(\"null\")) {\n\t\tvalue := reflect.ValueOf(props)\n\t\tfor value.Kind() == reflect.Pointer {\n\t\t\tif value.IsNil() {\n\t\t\t\treturn []byte(\"{}\"), nil\n\t\t\t}\n\t\t\tvalue = value.Elem()\n\t\t}\n\t\tif value.Kind() == reflect.Map && value.Type().Key().Kind() == reflect.String {\n\t\t\treturn []byte(\"{}\"), nil\n\t\t}\n\t\treturn nil, errors.New(\"bifrost: a page loader must return a map with string keys, a struct, or bifrost.PageData with one\")\n\t}\n\tif len(encoded) < 2 || encoded[0] != '{' || encoded[len(encoded)-1] != '}' {\n\t\treturn nil, errors.New(\"bifrost: a page loader must return a map with string keys, a struct, or bifrost.PageData with one\")\n\t}\n\treturn encoded, nil\n}\n\n")
	loaders.WriteString("func requestSearchParams(r *http.Request) map[string]any {\n\tquery := r.URL.Query()\n\tvalues := make(map[string]any, len(query))\n\tfor key, items := range query {\n\t\tif len(items) == 1 {\n\t\t\tvalues[key] = items[0]\n\t\t\tcontinue\n\t\t}\n\t\tvalues[key] = items\n\t}\n\treturn values\n}\n\n")
	if staticPages {
		loaders.WriteString("func enrichStaticPages(pages []bifrost.StaticPage) ([]bifrost.StaticPage, error) {\n\tout := make([]bifrost.StaticPage, len(pages))\n\tfor i, page := range pages {\n\t\traw, err := requestPropsJSON(page.Props)\n\t\tif err != nil {\n\t\t\treturn nil, err\n\t\t}\n\t\tvar values map[string]any\n\t\tif err := json.Unmarshal(raw, &values); err != nil {\n\t\t\treturn nil, err\n\t\t}\n\t\tif values == nil {\n\t\t\tvalues = map[string]any{}\n\t\t}\n\t\tif _, ok := values[\"params\"]; !ok {\n\t\t\tvalues[\"params\"] = map[string]any{}\n\t\t}\n\t\tif _, ok := values[\"searchParams\"]; !ok {\n\t\t\tvalues[\"searchParams\"] = map[string]any{}\n\t\t}\n\t\tvalues[\"pathname\"] = page.Path\n\t\tpage.Props = values\n\t\tout[i] = page\n\t}\n\treturn out, nil\n}\n\n")
	}
	if !segments {
		return
	}
	loaders.WriteString("func requestSegments(value string) []string {\n\tif value == \"\" {\n\t\treturn []string{}\n\t}\n\treturn strings.Split(value, \"/\")\n}\n\n")
}

func exactStaticPath(pattern string) string {
	if pattern == "/{$}" {
		return "/"
	}
	return strings.TrimSuffix(pattern, "/{$}")
}

func writePathValues(builder *strings.Builder, name, handler string, params []routeParam) string {
	var renamed strings.Builder
	for _, param := range params {
		if param.Name == param.Value {
			continue
		}
		fmt.Fprintf(&renamed, "\t\tr.SetPathValue(%s, r.PathValue(%s))\n", strconv.Quote(param.Name), strconv.Quote(param.Value))
	}
	if renamed.Len() == 0 {
		return handler
	}
	fmt.Fprintf(builder, "func %s(next http.Handler) http.Handler {\n\treturn http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {\n%s\t\tnext.ServeHTTP(w, r)\n\t})\n}\n\n", name, renamed.String())
	return name + "(" + handler + ")"
}

func directoryContains(parent, child string) bool {
	return parent == "." || parent == child || strings.HasPrefix(child, parent+"/")
}

func primaryRouteFramework(routes []appRoute) view.Framework {
	if len(routes) == 0 {
		return viewLayer
	}
	first := routeFramework(routes[0])
	allSame := true
	hasDefault := false
	for _, route := range routes {
		fw := routeFramework(route)
		if fw.Name() != first.Name() {
			allSame = false
		}
		if fw.Name() == viewLayer.Name() {
			hasDefault = true
		}
	}
	if allSame {
		return first
	}
	if hasDefault {
		return viewLayer
	}
	return first
}

func writeAppRouterMain(root, generated string, routes []appRoute, goDirs []goDir, renderConcurrency, renderQueue int, commandsImport string) error {
	primaryFW := primaryRouteFramework(routes)
	renderConfig := "Assets: bifrostAssets, Framework: " + strconv.Quote(primaryFW.Name()) + ", "
	if renderConcurrency > 0 {
		renderConfig += "RenderConcurrency: " + strconv.Itoa(renderConcurrency) + ", "
	}
	if renderQueue > 0 {
		renderConfig += "RenderQueue: " + strconv.Itoa(renderQueue) + ", "
	}
	importsByPath := make(map[string]string)
	var declarations strings.Builder
	var loaders strings.Builder
	hasNotFoundPage := false
	hasSegments := false
	hasStaticPages := false
	for index, route := range routes {
		fwOpt := ""
		if fw := routeFramework(route); fw.Name() != primaryFW.Name() {
			fwOpt = ".WithFramework(" + strconv.Quote(fw.Name()) + ")"
		}
		if route.NotFoundPage {
			hasNotFoundPage = true
			fmt.Fprintf(&declarations, "\t\t\tbifrost.Server(%s, %s, loadNotFound).WithNavigation()%s,\n", strconv.Quote(route.Pattern), strconv.Quote(route.View), fwOpt)
			continue
		}
		if route.Mode == "client" {
			fmt.Fprintf(&declarations, "\t\t\tbifrost.Client(%s, %s)%s,\n", strconv.Quote(route.Pattern), strconv.Quote(route.View), fwOpt)
			continue
		}
		if route.HasStatic || route.Mode == "static" {
			hasStaticPages = true
			genName := fmt.Sprintf("generate%d", index)
			if route.HasStatic {
				importsByPath[route.ImportPath] = route.Alias
				fmt.Fprintf(&loaders, "func %s(ctx context.Context) ([]bifrost.StaticPage, error) {\n\tpages, err := %s.Static(ctx)\n\tif err != nil {\n\t\treturn nil, err\n\t}\n\treturn enrichStaticPages(pages)\n}\n\n", genName, route.Alias)
			} else {
				exactPath := exactStaticPath(route.Pattern)
				fmt.Fprintf(&loaders, "func %s(context.Context) ([]bifrost.StaticPage, error) {\n\treturn enrichStaticPages([]bifrost.StaticPage{{Path: %s}})\n}\n\n", genName, strconv.Quote(exactPath))
			}
			fmt.Fprintf(&declarations, "\t\t\tbifrost.Static(%s, %s, %s)%s,\n", strconv.Quote(route.Pattern), strconv.Quote(route.View), genName, fwOpt)
			continue
		}
		hasSegments = hasSegments || slices.ContainsFunc(route.Params, func(param routeParam) bool { return param.Segments })
		loader := fmt.Sprintf("load%d", index)
		params := paramsLiteral(route.Params)
		if route.HasLoader {
			importsByPath[route.ImportPath] = route.Alias
			fmt.Fprintf(&loaders, "func %s(r *http.Request) (any, error) {\n\tprops, err := %s.Load(r)\n\tif err == nil {\n\t\treturn requestPage(r, %s, props, %d)\n\t}\n\tif bifrost.IsRedirect(err) {\n\t\treturn nil, err\n\t}\n", loader, route.Alias, params, len(route.ErrorViews))
			if len(route.ErrorViews) == 0 && route.NotFoundView == "" {
				fmt.Fprintf(&loaders, "\treturn nil, err\n")
			} else {
				fmt.Fprintf(&loaders, "\tstatus, ok := bifrost.ErrorStatus(err)\n\tif !ok {\n\t\tstatus = http.StatusInternalServerError\n\t}\n")
				if route.NotFoundView != "" {
					fmt.Fprintf(&loaders, "\tif status == http.StatusNotFound {\n\t\treturn requestPage(r, %s, bifrost.PageData{Props: map[string]any{\"__bifrostNotFound\": true}, Status: status}, %d)\n\t}\n", params, len(route.ErrorViews))
				}
				if len(route.ErrorViews) > 0 {
					fmt.Fprintf(&loaders, "\tmessage := http.StatusText(status)\n\tif os.Getenv(\"BIFROST_DEV_DIR\") != \"\" {\n\t\tmessage = err.Error()\n\t}\n\treturn requestPage(r, %s, bifrost.PageData{Props: map[string]any{\"__bifrostError\": message, \"__bifrostErrorLevel\": %d}, Status: status}, %d)\n", params, len(route.ErrorViews)-1, len(route.ErrorViews))
				} else {
					fmt.Fprintf(&loaders, "\treturn nil, err\n")
				}
			}
			fmt.Fprintf(&loaders, "}\n\n")
		} else {
			fmt.Fprintf(&loaders, "func %s(r *http.Request) (any, error) {\n\treturn requestPage(r, %s, nil, %d)\n}\n\n", loader, params, len(route.ErrorViews))
		}
		cache := ""
		if route.HasCache {
			importsByPath[route.ImportPath] = route.Alias
			if route.CacheIsConst {
				cache = ".WithCache(" + route.Alias + ".Cache)"
			} else {
				cache = ".WithCache(" + route.Alias + ".Cache())"
			}
		}
		fmt.Fprintf(&declarations, "\t\t\tbifrost.Server(%s, %s, %s).WithNavigation()%s%s,\n", strconv.Quote(route.Pattern), strconv.Quote(route.View), loader, cache, fwOpt)
	}
	if hasNotFoundPage {
		fmt.Fprintf(&loaders, "func loadNotFound(r *http.Request) (any, error) {\n\treturn bifrost.PageData{Props: map[string]any{\"pathname\": r.URL.EscapedPath()}, Status: http.StatusNotFound}, nil\n}\n\n")
	}
	writeRequestProps(&loaders, hasSegments, hasStaticPages)
	for _, directory := range goDirs {
		if directory.Middleware || directory.Serve || directory.Configure || len(directory.HTTPMethods) > 0 {
			importsByPath[directory.ImportPath] = directory.Alias
		}
	}
	paths := make([]string, 0, len(importsByPath))
	for importPath := range importsByPath {
		paths = append(paths, importPath)
	}
	slices.Sort(paths)
	var imports strings.Builder
	for _, importPath := range paths {
		fmt.Fprintf(&imports, "\t%s %s\n", importsByPath[importPath], strconv.Quote(importPath))
	}
	var registrations strings.Builder
	var pathValues strings.Builder
	for index, route := range routes {
		handler := "http.Handler(pageMux)"
		for index := len(goDirs) - 1; index >= 0; index-- {
			if goDirs[index].Middleware && directoryContains(goDirs[index].Directory, route.Directory) {
				handler = goDirs[index].Alias + ".Middleware(" + handler + ")"
			}
		}
		handler = writePathValues(&pathValues, fmt.Sprintf("pathValues%d", index), handler, route.Params)
		fmt.Fprintf(&registrations, "\tmux.Handle(%s, %s)\n", strconv.Quote("GET "+route.Pattern), handler)
	}
	for directoryIndex, directory := range goDirs {
		for _, method := range directory.HTTPMethods {
			handler := "http.HandlerFunc(" + directory.Alias + "." + method + ")"
			for index := len(goDirs) - 1; index >= 0; index-- {
				if goDirs[index].Middleware && directoryContains(goDirs[index].Directory, directory.Directory) {
					handler = goDirs[index].Alias + ".Middleware(" + handler + ")"
				}
			}
			handler = writePathValues(&pathValues, fmt.Sprintf("pathValuesGo%d", directoryIndex), handler, directory.Params)
			fmt.Fprintf(&registrations, "\tmux.Handle(%s, %s)\n", strconv.Quote(strings.ToUpper(method)+" "+directory.Pattern), handler)
		}
	}
	serve := "return serve(ctx, redirectTrailingSlash(app.ResolveMarkdown(mux)))"
	configureCall := ""
	for _, directory := range goDirs {
		if directory.Serve {
			serve = "return " + directory.Alias + ".Serve(ctx, redirectTrailingSlash(app.ResolveMarkdown(mux)))"
		}
		if directory.Configure {
			if directory.ConfigureErr {
				configureCall = "\tif err := " + directory.Alias + ".Configure(&cfg); err != nil {\n\t\treturn err\n\t}\n"
			} else {
				configureCall = "\t" + directory.Alias + ".Configure(&cfg)\n"
			}
		}
	}
	commands := ""
	if commandsImport != "" {
		imports.WriteString("\tappcommands " + strconv.Quote(commandsImport) + "\n")
		// A one-off command runs before the app exists: no renderer, no Bun, no
		// port. That is what makes `./app migrate` or a cron job cheap.
		commands = "\tif len(os.Args) > 1 {\n\t\tctx, stop := signal.NotifyContext(context.Background(), os.Interrupt, syscall.SIGTERM)\n\t\tdefer stop()\n\t\thandled, err := appcommands.Run(ctx, os.Args[1:])\n\t\tif err != nil {\n\t\t\treturn err\n\t\t}\n\t\tif handled {\n\t\t\treturn nil\n\t\t}\n\t}\n"
	}
	newAppBlock := "\tapp, err := bifrost.New(bifrost.Config{SourceRoot: " + strconv.Quote(root) + ", " + renderConfig + "Routes: []bifrost.Route{\n" + declarations.String() + "\t}})\n"
	if configureCall != "" {
		newAppBlock = "\tcfg := bifrost.Config{SourceRoot: " + strconv.Quote(root) + ", " + renderConfig + "Routes: []bifrost.Route{\n" + declarations.String() + "\t}}\n" + configureCall + "\tapp, err := bifrost.New(cfg)\n"
	}
	source := "package main\n\nimport (\n" + standardImports() + "\n\t\"github.com/3-lines-studio/bifrost\"\n" + imports.String() + ")\n\n" + loaders.String() + pathValues.String() + "func main() {\n\tif err := run(); err != nil {\n\t\tlog.Fatal(err)\n\t}\n}\n\nfunc run() error {\n" + commands + newAppBlock + "\tif err != nil {\n\t\treturn err\n\t}\n\tif bifrost.Building() {\n\t\treturn nil\n\t}\n\tctx, stop := signal.NotifyContext(context.Background(), os.Interrupt, syscall.SIGTERM)\n\tdefer stop()\n\tdefer func() {\n\t\tcloseCtx, cancel := context.WithTimeout(context.Background(), 10*time.Second)\n\t\tdefer cancel()\n\t\t_ = app.Close(closeCtx)\n\t}()\n\tpageMux := http.NewServeMux()\n\tif err := app.Register(pageMux); err != nil {\n\t\treturn err\n\t}\n\tmux := http.NewServeMux()\n" + registrations.String() + "\tmux.Handle(\"/\", pageMux)\n\t" + serve + "\n}\n\nfunc redirectTrailingSlash(next http.Handler) http.Handler {\n\treturn http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {\n\t\tpath := r.URL.Path\n\t\tif len(path) < 2 || !strings.HasSuffix(path, \"/\") {\n\t\t\tnext.ServeHTTP(w, r)\n\t\t\treturn\n\t\t}\n\t\ttarget := *r.URL\n\t\ttarget.Path = strings.TrimSuffix(path, \"/\")\n\t\thttp.Redirect(w, r, target.String(), http.StatusPermanentRedirect)\n\t})\n}\n\nfunc serve(ctx context.Context, handler http.Handler) error {\n\treturn bifrost.Serve(ctx, handler)\n}"
	formatted, err := format.Source([]byte(source))
	if err != nil {
		return err
	}
	path := filepath.Join(generated, "main.go")
	current, _ := os.ReadFile(path)
	if bytes.Equal(current, formatted) {
		return nil
	}
	return os.WriteFile(path, formatted, 0o644)
}

func appRouterModuleBytes(userModuleDir string) ([]byte, error) {
	version := bifrost.Version
	bifrostModuleDir := ""
	if developmentVersion(version) {
		_, source, _, ok := runtime.Caller(0)
		if !ok {
			return nil, errors.New("bifrost: cannot locate the development module")
		}
		bifrostModuleDir = filepath.Clean(filepath.Join(filepath.Dir(source), "..", ".."))
		version = "v0.0.0"
	}

	var module strings.Builder
	module.WriteString("module bifrost.local/app\n\ngo 1.27.0\n\nrequire github.com/3-lines-studio/bifrost ")
	module.WriteString(version)
	module.WriteString("\n")

	if userModuleDir != "" {
		data, err := os.ReadFile(filepath.Join(userModuleDir, "go.mod"))
		if err != nil {
			return nil, err
		}
		fields := strings.Fields(string(data))
		if len(fields) < 2 || fields[0] != "module" {
			return nil, fmt.Errorf("bifrost: cannot read module path from %s", filepath.Join(userModuleDir, "go.mod"))
		}
		userModulePath := fields[1]
		if userModulePath == "github.com/3-lines-studio/bifrost" {
			bifrostModuleDir = userModuleDir
		} else {
			module.WriteString("require ")
			module.WriteString(userModulePath)
			module.WriteString(" v0.0.0\n\nreplace ")
			module.WriteString(userModulePath)
			module.WriteString(" => ")
			module.WriteString(strconv.Quote(filepath.ToSlash(userModuleDir)))
			module.WriteString("\n")
		}
	}
	if bifrostModuleDir != "" {
		module.WriteString("\nreplace github.com/3-lines-studio/bifrost => ")
		module.WriteString(strconv.Quote(filepath.ToSlash(bifrostModuleDir)))
		module.WriteString("\n")
	}
	return []byte(module.String()), nil
}

func writeAppRouterModule(generated, userModuleDir string) error {
	next, err := appRouterModuleBytes(userModuleDir)
	if err != nil {
		return err
	}
	return os.WriteFile(filepath.Join(generated, "go.mod"), next, 0o644)
}

func prepareAppRouterModule(ctx context.Context, generated, userModuleDir string) error {
	baseMod, err := appRouterModuleBytes(userModuleDir)
	if err != nil {
		return err
	}
	h := sha256.New()
	h.Write(baseMod)
	if data, err := os.ReadFile(filepath.Join(generated, "main.go")); err == nil {
		h.Write(data)
	}
	if userModuleDir != "" {
		for _, name := range []string{"go.mod", "go.sum"} {
			if data, err := os.ReadFile(filepath.Join(userModuleDir, name)); err == nil {
				h.Write(data)
			}
		}
	}
	stamp := hex.EncodeToString(h.Sum(nil))
	stampPath := filepath.Join(generated, ".modstamp")
	if _, modErr := os.Stat(filepath.Join(generated, "go.mod")); modErr == nil {
		if _, sumErr := os.Stat(filepath.Join(generated, "go.sum")); sumErr == nil {
			if prev, err := os.ReadFile(stampPath); err == nil && string(prev) == stamp {
				return nil
			}
		}
	}
	if err := os.WriteFile(filepath.Join(generated, "go.mod"), baseMod, 0o644); err != nil {
		return err
	}
	command := exec.CommandContext(ctx, "go", "mod", "tidy")
	command.Dir = generated
	command.Stdout = os.Stdout
	command.Stderr = os.Stderr
	if err := command.Run(); err != nil {
		return fmt.Errorf("bifrost: prepare generated module: %w", err)
	}
	_ = os.WriteFile(stampPath, []byte(stamp), 0o644)
	return nil
}

func buildAppRouter(ctx context.Context, app appRouter, options builder.Options, buildExecutable bool) error {
	options.Package = app.Package
	options.Dir = app.WorkDir
	options.Output = app.Output
	options.RouteParams = app.RouteParams
	if err := builder.Build(ctx, options); err != nil {
		return err
	}
	if !buildExecutable {
		return nil
	}
	return compileBinary(ctx, app.WorkDir, app.Package, app.Executable, options.TargetOS, options.TargetArch)
}
