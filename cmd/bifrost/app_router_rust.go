package main

import (
	"bytes"
	"context"
	"errors"
	"fmt"
	"os"
	"path"
	"path/filepath"
	"regexp"
	"slices"
	"strconv"
	"strings"

	"github.com/3-lines-studio/bifrost/internal/builder"
)

type rustPageMeta struct {
	HasLoader      bool
	HasStatic      bool
	Mode           string
	Cache          string
	TypedPropsName string
}

type rustServerMeta struct {
	File         string
	HasConfigure bool
	HasServe     bool
}

type rustDir struct {
	Directory   string
	Pattern     string
	Params      []routeParam
	RouteFile   string
	Middleware  string
	HTTPMethods []string
}

var (
	rustPubLoadRe       = regexp.MustCompile(`(?m)^\s*pub\s+(?:async\s+)?fn\s+load\b`)
	rustLoadPropsTypeRe = regexp.MustCompile(`pub\s+(?:async\s+)?fn\s+load\b[^{]*->\s*Result\s*<\s*(?:bifrost::)?PageData\s*<\s*([A-Z][A-Za-z0-9_]*)\s*>`)
	rustDeriveTSRe      = regexp.MustCompile(`#\[\s*derive\s*\([^)]*\b(?:bifrost::)?TS\b[^)]*\)\s*\]`)
	rustPubStaticRe     = regexp.MustCompile(`(?m)^\s*pub\s+(?:async\s+)?fn\s+static_pages\b`)
	rustPubModeRe       = regexp.MustCompile(`(?m)^\s*pub\s+const\s+MODE\s*:\s*&str\s*=\s*"([^"]*)"`)
	rustPubCacheRe      = regexp.MustCompile(`(?m)^\s*pub\s+const\s+CACHE\s*:\s*&str\s*=\s*"([^"]*)"`)
	rustPubMiddlewareRe = regexp.MustCompile(`(?m)^\s*pub\s+(?:async\s+)?fn\s+middleware\b`)
	rustPubConfigureRe  = regexp.MustCompile(`(?m)^\s*pub\s+fn\s+configure\b`)
	rustPubServeRe      = regexp.MustCompile(`(?m)^\s*pub\s+async\s+fn\s+serve\b`)
)

func rustMethodRegex(method string) *regexp.Regexp {
	return regexp.MustCompile(`(?m)^\s*pub\s+(?:async\s+)?fn\s+` + method + `\b`)
}

func isRustAppRouter(projectRoot string) (string, bool) {
	useFramework(projectRoot)
	appDir := filepath.Join(projectRoot, "app")
	info, err := os.Stat(appDir)
	if err != nil || !info.IsDir() {
		return "", false
	}
	if fileExists(filepath.Join(appDir, viewStyles.Page)) || hasPage(appDir) || hasRustRouterFile(appDir) {
		return appDir, true
	}
	return "", false
}

func hasRustRouterFile(root string) bool {
	return walkTree(root, func(_ string, entry os.DirEntry) bool {
		if entry.IsDir() {
			return false
		}
		name := entry.Name()
		return name == "route.rs" || name == "middleware.rs" || name == "page.rs"
	})
}

// stripRustComments removes // line comments and /* ... */ (including nested)
// block comments while preserving newlines and string literals so regex
// inspection is never fooled by commented-out declarations.
func stripRustComments(src string) string {
	var out strings.Builder
	out.Grow(len(src))
	n := len(src)
	for i := 0; i < n; {
		if src[i] == '/' && i+1 < n && src[i+1] == '/' {
			i += 2
			for i < n && src[i] != '\n' {
				i++
			}
			continue
		}
		if src[i] == '/' && i+1 < n && src[i+1] == '*' {
			i += 2
			depth := 1
			for i < n && depth > 0 {
				if src[i] == '/' && i+1 < n && src[i+1] == '*' {
					depth++
					i += 2
				} else if src[i] == '*' && i+1 < n && src[i+1] == '/' {
					depth--
					i += 2
				} else {
					if src[i] == '\n' {
						out.WriteByte('\n')
					}
					i++
				}
			}
			out.WriteByte(' ')
			continue
		}
		if src[i] == '"' {
			start := i
			i++
			for i < n {
				if src[i] == '\\' && i+1 < n {
					i += 2
				} else if src[i] == '"' {
					i++
					break
				} else {
					i++
				}
			}
			out.WriteString(src[start:i])
			continue
		}
		out.WriteByte(src[i])
		i++
	}
	return out.String()
}

func inspectRustPage(filePath string) (rustPageMeta, error) {
	data, err := os.ReadFile(filePath)
	if err != nil {
		return rustPageMeta{}, err
	}
	text := stripRustComments(string(data))
	meta := rustPageMeta{
		HasLoader: rustPubLoadRe.MatchString(text),
		HasStatic: rustPubStaticRe.MatchString(text),
	}
	if m := rustPubModeRe.FindStringSubmatch(text); len(m) == 2 {
		meta.Mode = m[1]
	}
	if m := rustPubCacheRe.FindStringSubmatch(text); len(m) == 2 {
		meta.Cache = m[1]
	}
	if meta.HasLoader && rustDeriveTSRe.MatchString(text) {
		if m := rustLoadPropsTypeRe.FindStringSubmatch(text); len(m) == 2 {
			meta.TypedPropsName = m[1]
		}
	}
	return meta, nil
}

func inspectRustServer(routeRoot string) (rustServerMeta, error) {
	file := filepath.Join(routeRoot, "server.rs")
	if !fileExists(file) {
		return rustServerMeta{}, nil
	}
	data, err := os.ReadFile(file)
	if err != nil {
		return rustServerMeta{}, err
	}
	text := stripRustComments(string(data))
	return rustServerMeta{
		File:         file,
		HasConfigure: rustPubConfigureRe.MatchString(text),
		HasServe:     rustPubServeRe.MatchString(text),
	}, nil
}

func discoverRustDirs(root string) ([]rustDir, error) {
	byDir := make(map[string]*rustDir)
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
		name := entry.Name()
		if name != "route.rs" && name != "middleware.rs" {
			return nil
		}
		dir := filepath.Dir(filePath)
		relative, err := filepath.Rel(root, dir)
		if err != nil {
			return err
		}
		relSlash := filepath.ToSlash(relative)
		pattern, params, err := routePattern(relative)
		if err != nil {
			return fmt.Errorf("bifrost: route %s: %w", relSlash, err)
		}
		rec, exists := byDir[relSlash]
		if !exists {
			rec = &rustDir{Directory: relSlash, Pattern: pattern, Params: params}
			byDir[relSlash] = rec
		}
		data, err := os.ReadFile(filePath)
		if err != nil {
			return err
		}
		text := stripRustComments(string(data))
		if name == "route.rs" {
			rec.RouteFile = filePath
			for _, method := range []string{"get", "post", "put", "patch", "delete", "head", "options"} {
				if rustMethodRegex(method).MatchString(text) {
					rec.HTTPMethods = append(rec.HTTPMethods, method)
				}
			}
		} else if name == "middleware.rs" && rustPubMiddlewareRe.MatchString(text) {
			rec.Middleware = filePath
		}
		return nil
	})
	if err != nil {
		return nil, err
	}
	dirs := make([]rustDir, 0, len(byDir))
	for _, d := range byDir {
		if len(d.HTTPMethods) > 0 || d.Middleware != "" {
			dirs = append(dirs, *d)
		}
	}
	slices.SortFunc(dirs, func(a, b rustDir) int { return strings.Compare(a.Directory, b.Directory) })
	return dirs, nil
}

func rustRouteRows(dirs []rustDir) []routeRow {
	var rows []routeRow
	for _, directory := range dirs {
		for _, method := range directory.HTTPMethods {
			rows = append(rows, routeRow{kind: "api", pattern: strings.ToUpper(method) + " " + directory.Pattern, source: path.Join(directory.Directory, "route.rs")})
		}
		if directory.Middleware != "" {
			rows = append(rows, routeRow{kind: "middleware", pattern: middlewareScope(directory.Pattern), source: path.Join(directory.Directory, "middleware.rs")})
		}
	}
	return rows
}

func prepareRustAppRouter(projectRoot, routeRoot string, renderConcurrency, renderQueue int) (appRouter, error) {
	if renderConcurrency < 0 {
		return appRouter{}, errors.New("bifrost: render concurrency must not be negative")
	}
	useFramework(projectRoot)
	routes, err := discoverRoutes(routeRoot)
	if err != nil {
		return appRouter{}, err
	}
	rustDirs, err := discoverRustDirs(routeRoot)
	if err != nil {
		return appRouter{}, err
	}
	if len(routes) == 0 && len(rustDirs) == 0 {
		return appRouter{}, fmt.Errorf("bifrost: no %s or route.rs found under %s", expectedPageNames(), routeRoot)
	}
	routes, err = appendNotFoundRoutes(routeRoot, routes)
	if err != nil {
		return appRouter{}, err
	}

	pageMetas := make([]rustPageMeta, len(routes))
	pageFiles := make([]string, len(routes))
	for i := range routes {
		if routes[i].NotFoundPage {
			continue
		}
		dir := routeRoot
		if routes[i].Directory != "." {
			dir = filepath.Join(routeRoot, filepath.FromSlash(routes[i].Directory))
		}
		pageRS := filepath.Join(dir, "page.rs")
		if !fileExists(pageRS) {
			continue
		}
		meta, err := inspectRustPage(pageRS)
		if err != nil {
			return appRouter{}, err
		}
		switch meta.Mode {
		case "", "server", "static", "client":
		default:
			return appRouter{}, fmt.Errorf("bifrost: %s/page.rs has unsupported MODE %q (use \"server\", \"static\", or \"client\")", routes[i].Directory, meta.Mode)
		}
		if meta.HasLoader && meta.HasStatic {
			return appRouter{}, fmt.Errorf("bifrost: %s/page.rs exports both load and static_pages; keep one", routes[i].Directory)
		}
		if meta.HasLoader && (meta.Mode == "static" || meta.Mode == "client") {
			return appRouter{}, fmt.Errorf("bifrost: %s/page.rs exports load with MODE %q", routes[i].Directory, meta.Mode)
		}
		if meta.HasStatic && meta.Mode == "client" {
			return appRouter{}, fmt.Errorf("bifrost: %s/page.rs exports static_pages with MODE \"client\"", routes[i].Directory)
		}
		if meta.Mode == "static" && !meta.HasStatic && len(routes[i].Params) > 0 {
			return appRouter{}, fmt.Errorf("bifrost: dynamic static route %s requires static_pages in page.rs", routes[i].Directory)
		}
		routes[i].HasLoader = meta.HasLoader
		routes[i].HasStatic = meta.HasStatic
		routes[i].Mode = meta.Mode
		routes[i].HasCache = meta.Cache != ""
		pageMetas[i] = meta
		pageFiles[i] = pageRS
	}

	pagePatterns := make(map[string]appRoute, len(routes))
	for _, route := range routes {
		pagePatterns[route.Pattern] = route
	}
	for _, directory := range rustDirs {
		route, exists := pagePatterns[directory.Pattern]
		if !exists {
			continue
		}
		for _, method := range directory.HTTPMethods {
			if method == "get" || method == "head" {
				return appRouter{}, fmt.Errorf("bifrost: %s in %s/route.rs conflicts with %s", method, directory.Directory, routeFramework(route).Names().Page)
			}
		}
	}

	if err := writeViews(projectRoot, routeRoot, routes); err != nil {
		return appRouter{}, err
	}
	if err := writeAppRouterTypes(projectRoot, routes); err != nil {
		return appRouter{}, err
	}

	generated := filepath.Join(projectRoot, ".bifrost", "app")
	if err := os.MkdirAll(filepath.Join(generated, "build"), 0o755); err != nil {
		return appRouter{}, err
	}
	placeholder := filepath.Join(generated, "build", "embed.placeholder")
	if !fileExists(placeholder) {
		if err := os.WriteFile(placeholder, []byte("generated by bifrost\n"), 0o644); err != nil {
			return appRouter{}, err
		}
	}

	serverMeta, err := inspectRustServer(routeRoot)
	if err != nil {
		return appRouter{}, err
	}
	if err := writeRustAppRouterEntry(projectRoot, generated, routes, pageFiles, pageMetas, rustDirs, serverMeta, renderConcurrency, renderQueue); err != nil {
		return appRouter{}, err
	}

	return appRouter{
		ProjectRoot: projectRoot,
		WorkDir:     projectRoot,
		Package:     ".",
		Output:      filepath.Join(generated, "build"),
		RouteParams: routeParams(routes),
		Rows:        rustRouteRows(rustDirs),
	}, nil
}

func rustAxumPattern(pattern string) string {
	base := pattern
	if base == "/{$}" {
		return "/"
	}
	base = strings.TrimSuffix(base, "/{$}")
	if base == "" {
		base = "/"
	}
	if idx := strings.Index(base, "{"); idx >= 0 && strings.HasSuffix(base, "...}") {
		name := strings.TrimSuffix(base[idx+1:], "...}")
		return base[:idx] + "{*" + name + "}"
	}
	return base
}

func writeRustAppRouterEntry(
	projectRoot, generated string,
	routes []appRoute,
	pageFiles []string,
	pageMetas []rustPageMeta,
	rustDirs []rustDir,
	serverMeta rustServerMeta,
	renderConcurrency, renderQueue int,
) error {
	var out strings.Builder
	out.WriteString("// Code generated by bifrost. DO NOT EDIT.\n\n")
	out.WriteString("static BIFROST_ASSETS: bifrost::Dir<'_> = include_dir::include_dir!(\"$CARGO_MANIFEST_DIR/.bifrost/app/build\");\n\n")

	for i, file := range pageFiles {
		if file == "" {
			continue
		}
		fmt.Fprintf(&out, "#[allow(dead_code)]\n#[path = %s]\nmod __bifrost_page_%d;\n", strconv.Quote(file), i)
	}
	for i, dir := range rustDirs {
		if dir.RouteFile != "" && len(dir.HTTPMethods) > 0 {
			fmt.Fprintf(&out, "#[path = %s]\nmod __bifrost_api_%d;\n", strconv.Quote(dir.RouteFile), i)
		}
		if dir.Middleware != "" {
			fmt.Fprintf(&out, "#[path = %s]\nmod __bifrost_mw_%d;\n", strconv.Quote(dir.Middleware), i)
		}
	}
	if serverMeta.File != "" && (serverMeta.HasConfigure || serverMeta.HasServe) {
		fmt.Fprintf(&out, "#[allow(dead_code)]\n#[path = %s]\nmod __bifrost_server;\n", strconv.Quote(serverMeta.File))
	}
	primaryFW := primaryRouteFramework(routes)
	out.WriteString("\n#[tokio::main]\nasync fn main() -> Result<(), Box<dyn std::error::Error>> {\n")
	fmt.Fprintf(&out, "    let mut builder = bifrost::Bifrost::builder()\n        .framework(%s)\n        .source_root(%s)\n        .assets(&BIFROST_ASSETS);\n",
		strconv.Quote(primaryFW.Name()), strconv.Quote(projectRoot))
	if renderConcurrency > 0 {
		fmt.Fprintf(&out, "    builder = builder.render_concurrency(%d);\n", renderConcurrency)
	}
	if renderQueue > 0 {
		fmt.Fprintf(&out, "    builder = builder.render_queue(%d);\n", renderQueue)
	}

	for i, route := range routes {
		fwOpt := ""
		if fw := routeFramework(route); fw.Name() != primaryFW.Name() {
			fwOpt = ".with_framework(" + strconv.Quote(fw.Name()) + ")"
		}
		if route.NotFoundPage {
			fmt.Fprintf(&out, "    builder = builder.server_raw(%s, %s, std::sync::Arc::new(|req: axum::extract::Request| {\n", strconv.Quote(route.Pattern), strconv.Quote(route.View))
			out.WriteString("        Box::pin(async move {\n")
			out.WriteString("            bifrost::app_router::not_found_page(req.uri().path())\n")
			out.WriteString("        })\n")
			fmt.Fprintf(&out, "    })).with_navigation()%s;\n", fwOpt)
			continue
		}
		if route.Mode == "client" {
			fmt.Fprintf(&out, "    builder = builder.client(%s, %s)%s;\n", strconv.Quote(route.Pattern), strconv.Quote(route.View), fwOpt)
			continue
		}
		if route.HasStatic || route.Mode == "static" {
			if route.HasStatic {
				fmt.Fprintf(&out, "    builder = builder.static_pages(%s, %s, || async {\n        bifrost::app_router::enrich_static_pages(__bifrost_page_%d::static_pages().await?)\n    })%s;\n",
					strconv.Quote(route.Pattern), strconv.Quote(route.View), i, fwOpt)
			} else {
				exactPath := exactStaticPath(route.Pattern)
				fmt.Fprintf(&out, "    builder = builder.static_pages(%s, %s, || async {\n        bifrost::app_router::enrich_static_pages(vec![bifrost::StaticPage::new(%s)])\n    })%s;\n",
					strconv.Quote(route.Pattern), strconv.Quote(route.View), strconv.Quote(exactPath), fwOpt)
			}
			continue
		}

		// Server route
		hasNotFound := route.NotFoundView != ""
		errFallbacks := len(route.ErrorViews)
		reqBinding := "req"
		if len(route.Params) > 0 {
			reqBinding = "mut req"
		}
		fmt.Fprintf(&out, "    builder = builder.server_raw(%s, %s, std::sync::Arc::new(|%s: axum::extract::Request| {\n", strconv.Quote(route.Pattern), strconv.Quote(route.View), reqBinding)
		out.WriteString("        Box::pin(async move {\n")
		out.WriteString("            let pathname = req.uri().path().to_string();\n")
		out.WriteString("            let raw_query = req.uri().query().map(|q| q.to_string());\n")
		if len(route.Params) > 0 {
			out.WriteString("            let extracted_params: std::collections::HashMap<String, String> =\n")
			out.WriteString("                axum::RequestExt::extract_parts::<axum::extract::Path<std::collections::HashMap<String, String>>>(&mut req)\n")
			out.WriteString("                    .await\n")
			out.WriteString("                    .map(|axum::extract::Path(m)| m)\n")
			out.WriteString("                    .unwrap_or_default();\n")
			out.WriteString("            let params_vec: Vec<(&str, serde_json::Value)> = vec![\n")
			for _, p := range route.Params {
				if p.Segments {
					fmt.Fprintf(&out, "                (%s, bifrost::app_router::request_segments(extracted_params.get(%s).map(|s| s.as_str()).unwrap_or(\"\"))),\n",
						strconv.Quote(p.Name), strconv.Quote(p.Value))
				} else {
					fmt.Fprintf(&out, "                (%s, serde_json::Value::String(extracted_params.get(%s).cloned().unwrap_or_default())),\n",
						strconv.Quote(p.Name), strconv.Quote(p.Value))
				}
			}
			out.WriteString("            ];\n")
		} else {
			out.WriteString("            let params_vec: Vec<(&str, serde_json::Value)> = Vec::new();\n")
		}
		if route.HasLoader {
			fmt.Fprintf(&out, "            let res = __bifrost_page_%d::load(req).await;\n", i)
			fmt.Fprintf(&out, "            bifrost::app_router::request_page(&pathname, raw_query.as_deref(), &params_vec, res, %t, %d)\n", hasNotFound, errFallbacks)
		} else {
			out.WriteString("            let _ = &req;\n")
			fmt.Fprintf(&out, "            bifrost::app_router::empty_request_page(&pathname, raw_query.as_deref(), &params_vec, %d)\n", errFallbacks)
		}
		out.WriteString("        })\n")
		fmt.Fprintf(&out, "    })).with_navigation()%s;\n", fwOpt)
		if pageMetas[i].Cache != "" {
			fmt.Fprintf(&out, "    builder = builder.with_cache(%s);\n", strconv.Quote(pageMetas[i].Cache))
		}
		if pageMetas[i].TypedPropsName != "" {
			fmt.Fprintf(&out, "    builder = builder.with_props_type::<__bifrost_page_%d::%s>();\n", i, pageMetas[i].TypedPropsName)
		}
	}

	out.WriteString("\n    let app = builder.build().await?;\n")
	out.WriteString("    if bifrost::building() {\n        return Ok(());\n    }\n\n")
	out.WriteString("    let mut router = axum::Router::new()\n")
	for i, dir := range rustDirs {
		if dir.RouteFile == "" || len(dir.HTTPMethods) == 0 {
			continue
		}
		axumPat := rustAxumPattern(dir.Pattern)
		var methods []string
		for _, m := range dir.HTTPMethods {
			methods = append(methods, fmt.Sprintf(".%s(__bifrost_api_%d::%s)", m, i, m))
		}
		fmt.Fprintf(&out, "        .route(%s, axum::routing::MethodRouter::new()%s)\n", strconv.Quote(axumPat), strings.Join(methods, ""))
	}
	out.WriteString("        .merge(app.router());\n\n")

	if serverMeta.HasConfigure {
		out.WriteString("    router = __bifrost_server::configure(router);\n")
	}

	// Apply directory-scoped middleware (innermost first so outermost runs first)
	for i := len(rustDirs) - 1; i >= 0; i-- {
		dir := rustDirs[i]
		if dir.Middleware == "" {
			continue
		}
		if dir.Directory == "." {
			fmt.Fprintf(&out, "    router = router.layer(axum::middleware::from_fn(__bifrost_mw_%d::middleware));\n", i)
		} else {
			prefix := strings.TrimSuffix(rustAxumPattern(dir.Pattern), "/")
			fmt.Fprintf(&out, "    router = router.layer(axum::middleware::from_fn(|req: axum::extract::Request, next: axum::middleware::Next| async move {\n")
			fmt.Fprintf(&out, "        let p = req.uri().path();\n")
			fmt.Fprintf(&out, "        if p == %s || p.starts_with(%s) {\n", strconv.Quote(prefix), strconv.Quote(prefix+"/"))
			fmt.Fprintf(&out, "            __bifrost_mw_%d::middleware(req, next).await\n", i)
			out.WriteString("        } else {\n")
			out.WriteString("            next.run(req).await\n")
			out.WriteString("        }\n")
			out.WriteString("    }));\n")
		}
	}

	out.WriteString("    router = router.layer(axum::middleware::from_fn(bifrost::redirect_trailing_slash));\n")
	if serverMeta.HasServe {
		out.WriteString("\n    __bifrost_server::serve(app.resolve_markdown(router)).await?;\n")
	} else {
		out.WriteString("\n    bifrost::serve(app.resolve_markdown(router)).await?;\n")
	}
	out.WriteString("    Ok(())\n")
	out.WriteString("}\n")

	target := filepath.Join(generated, "app_router.rs")
	content := []byte(out.String())
	if current, err := os.ReadFile(target); err == nil && bytes.Equal(current, content) {
		return nil
	}
	return os.WriteFile(target, content, 0o644)
}

func buildRustAppRouter(ctx context.Context, app appRouter, options builder.Options, buildExe bool) error {
	options.Package = app.Package
	options.Dir = app.WorkDir
	options.Output = app.Output
	options.RouteParams = app.RouteParams
	if err := builder.Build(ctx, options); err != nil {
		return err
	}
	if !buildExe {
		return nil
	}
	_, err := builder.CargoBuildBinary(ctx, app.ProjectRoot, true)
	return err
}
