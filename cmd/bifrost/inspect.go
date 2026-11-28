package main

import (
	"bytes"
	"context"
	"encoding/json"
	"fmt"
	"go/ast"
	"go/parser"
	"go/token"
	"io"
	"os"
	"os/exec"
	"path/filepath"
	"reflect"
	"slices"
	"strconv"
	"strings"
)

type inspectedPackage struct {
	ImportPath            string
	Dir                   string
	Funcs                 map[string]*ast.FuncDecl
	Consts                map[string]string
	Types                 map[string]ast.Expr
	ConfigureReturnsError bool
	LoadPropsTS           string
}

type goListPackage struct {
	ImportPath string   `json:"ImportPath"`
	Dir        string   `json:"Dir"`
	GoFiles    []string `json:"GoFiles"`
}

func inspectAppPackages(ctx context.Context, dir string, importPaths []string) (map[string]*inspectedPackage, error) {
	seen := make(map[string]struct{}, len(importPaths))
	unique := make([]string, 0, len(importPaths))
	for _, importPath := range importPaths {
		if importPath == "" {
			continue
		}
		if _, ok := seen[importPath]; ok {
			continue
		}
		seen[importPath] = struct{}{}
		unique = append(unique, importPath)
	}
	result := make(map[string]*inspectedPackage, len(unique))
	if len(unique) == 0 {
		return result, nil
	}
	var stdout, stderr bytes.Buffer
	command := exec.CommandContext(ctx, "go", append([]string{"list", "-json"}, unique...)...)
	command.Dir = dir
	command.Stdout = &stdout
	command.Stderr = &stderr
	if err := command.Run(); err != nil {
		message := strings.TrimSpace(stderr.String())
		if message == "" {
			message = strings.TrimSpace(stdout.String())
		}
		return nil, fmt.Errorf("bifrost: the app packages do not load: %s", message)
	}
	decoder := json.NewDecoder(&stdout)
	fset := token.NewFileSet()
	for {
		var pkg goListPackage
		if err := decoder.Decode(&pkg); err != nil {
			if err == io.EOF {
				break
			}
			return nil, fmt.Errorf("bifrost: decode package list: %w", err)
		}
		inspected, err := parsePackageFiles(fset, pkg.ImportPath, pkg.Dir, pkg.GoFiles)
		if err != nil {
			return nil, err
		}
		result[pkg.ImportPath] = inspected
	}
	return result, nil
}

func inspectDirForSymbol(dir, name string) bool {
	entries, err := os.ReadDir(dir)
	if err != nil {
		return false
	}
	var files []string
	for _, entry := range entries {
		if entry.IsDir() || !strings.HasSuffix(entry.Name(), ".go") || strings.HasSuffix(entry.Name(), "_test.go") {
			continue
		}
		files = append(files, entry.Name())
	}
	if len(files) == 0 {
		return false
	}
	pkg, err := parsePackageFiles(token.NewFileSet(), "", dir, files)
	if err != nil {
		return false
	}
	_, ok := pkg.Funcs[name]
	return ok
}

func parsePackageFiles(fset *token.FileSet, importPath, dir string, goFiles []string) (*inspectedPackage, error) {
	pkg := &inspectedPackage{
		ImportPath: importPath,
		Dir:        dir,
		Funcs:      make(map[string]*ast.FuncDecl),
		Consts:     make(map[string]string),
		Types:      make(map[string]ast.Expr),
	}
	for _, name := range goFiles {
		file, err := parser.ParseFile(fset, filepath.Join(dir, name), nil, 0)
		if err != nil {
			return nil, fmt.Errorf("bifrost: parse %s: %w", filepath.Join(dir, name), err)
		}
		for _, decl := range file.Decls {
			switch d := decl.(type) {
			case *ast.FuncDecl:
				if d.Recv != nil || !d.Name.IsExported() {
					continue
				}
				pkg.Funcs[d.Name.Name] = d
				if d.Name.Name == "Configure" && d.Type.Results != nil && d.Type.Results.NumFields() == 1 {
					pkg.ConfigureReturnsError = true
				}
			case *ast.GenDecl:
				switch d.Tok {
				case token.CONST:
					for _, spec := range d.Specs {
						vs, ok := spec.(*ast.ValueSpec)
						if !ok {
							continue
						}
						for i, ident := range vs.Names {
							if !ident.IsExported() || i >= len(vs.Values) {
								continue
							}
							if lit, ok := vs.Values[i].(*ast.BasicLit); ok && lit.Kind == token.STRING {
								if unquoted, err := strconv.Unquote(lit.Value); err == nil {
									pkg.Consts[ident.Name] = unquoted
								}
							}
						}
					}
				case token.TYPE:
					for _, spec := range d.Specs {
						ts, ok := spec.(*ast.TypeSpec)
						if !ok {
							continue
						}
						pkg.Types[ts.Name.Name] = ts.Type
					}
				}
			}
		}
	}
	if loadDecl, ok := pkg.Funcs["Load"]; ok {
		pkg.LoadPropsTS = inferLoadPropsTS(pkg, loadDecl)
	}
	return pkg, nil
}

func (p *inspectedPackage) hasFunc(name string) bool {
	if p == nil {
		return false
	}
	_, ok := p.Funcs[name]
	return ok
}

func (p *inspectedPackage) constString(name string) (string, bool) {
	if p == nil {
		return "", false
	}
	v, ok := p.Consts[name]
	return v, ok
}

func inferLoadPropsTS(pkg *inspectedPackage, fn *ast.FuncDecl) string {
	// 1. Concrete return type: func Load(*http.Request) (MyProps, error)
	if fn.Type.Results != nil && len(fn.Type.Results.List) >= 1 {
		first := fn.Type.Results.List[0].Type
		if !isAnyExpr(first) && !isPageDataExpr(first) {
			if ts := goExprToTS(pkg, first, map[string]bool{}); ts != "" && ts != "unknown" {
				return ts
			}
		}
	}
	if fn.Body == nil {
		return ""
	}
	// 2. Track local variable types declared inside Load (var x Props / x := Props{})
	localTypes := make(map[string]ast.Expr)
	ast.Inspect(fn.Body, func(node ast.Node) bool {
		switch stmt := node.(type) {
		case *ast.ValueSpec:
			for i, name := range stmt.Names {
				if stmt.Type != nil {
					localTypes[name.Name] = stmt.Type
				} else if i < len(stmt.Values) {
					if t := exprTypeHint(stmt.Values[i]); t != nil {
						localTypes[name.Name] = t
					}
				}
			}
		case *ast.AssignStmt:
			if stmt.Tok != token.DEFINE {
				return true
			}
			for i, lhs := range stmt.Lhs {
				ident, ok := lhs.(*ast.Ident)
				if !ok || i >= len(stmt.Rhs) {
					continue
				}
				if t := exprTypeHint(stmt.Rhs[i]); t != nil {
					localTypes[ident.Name] = t
				}
			}
		}
		return true
	})

	// 3. Inspect return statements for struct / PageData{Props: ...} / map literals
	var inferred string
	ast.Inspect(fn.Body, func(node ast.Node) bool {
		if inferred != "" {
			return false
		}
		ret, ok := node.(*ast.ReturnStmt)
		if !ok || len(ret.Results) == 0 {
			return true
		}
		expr := ret.Results[0]
		if isNilIdent(expr) {
			return true
		}
		if propsExpr := extractPageDataProps(expr); propsExpr != nil {
			expr = propsExpr
		}
		if ts := valueExprToTS(pkg, expr, localTypes); ts != "" && ts != "unknown" {
			inferred = ts
			return false
		}
		return true
	})
	return inferred
}

func isAnyExpr(expr ast.Expr) bool {
	if ident, ok := expr.(*ast.Ident); ok && ident.Name == "any" {
		return true
	}
	if iface, ok := expr.(*ast.InterfaceType); ok && (iface.Methods == nil || len(iface.Methods.List) == 0) {
		return true
	}
	return false
}

func isPageDataExpr(expr ast.Expr) bool {
	if star, ok := expr.(*ast.StarExpr); ok {
		expr = star.X
	}
	sel, ok := expr.(*ast.SelectorExpr)
	return ok && sel.Sel.Name == "PageData"
}

func isNilIdent(expr ast.Expr) bool {
	ident, ok := expr.(*ast.Ident)
	return ok && ident.Name == "nil"
}

func exprTypeHint(expr ast.Expr) ast.Expr {
	if unary, ok := expr.(*ast.UnaryExpr); ok && unary.Op == token.AND {
		expr = unary.X
	}
	if comp, ok := expr.(*ast.CompositeLit); ok && comp.Type != nil {
		return comp.Type
	}
	return nil
}

func extractPageDataProps(expr ast.Expr) ast.Expr {
	if unary, ok := expr.(*ast.UnaryExpr); ok && unary.Op == token.AND {
		expr = unary.X
	}
	comp, ok := expr.(*ast.CompositeLit)
	if !ok || !isPageDataExpr(comp.Type) {
		return nil
	}
	for _, elt := range comp.Elts {
		kv, ok := elt.(*ast.KeyValueExpr)
		if !ok {
			continue
		}
		if key, ok := kv.Key.(*ast.Ident); ok && key.Name == "Props" {
			return kv.Value
		}
	}
	return nil
}

func valueExprToTS(pkg *inspectedPackage, expr ast.Expr, locals map[string]ast.Expr) string {
	if unary, ok := expr.(*ast.UnaryExpr); ok && unary.Op == token.AND {
		expr = unary.X
	}
	switch e := expr.(type) {
	case *ast.Ident:
		if t, ok := locals[e.Name]; ok {
			return goExprToTS(pkg, t, map[string]bool{})
		}
	case *ast.CompositeLit:
		if e.Type == nil {
			return ""
		}
		if mapType, ok := e.Type.(*ast.MapType); ok {
			return mapLiteralToTS(pkg, mapType, e.Elts)
		}
		return goExprToTS(pkg, e.Type, map[string]bool{})
	}
	return ""
}

func mapLiteralToTS(pkg *inspectedPackage, mapType *ast.MapType, elts []ast.Expr) string {
	valTS := goExprToTS(pkg, mapType.Value, map[string]bool{})
	if len(elts) == 0 {
		return "Record<string, " + valTS + ">"
	}
	fields := make([]string, 0, len(elts))
	for _, elt := range elts {
		kv, ok := elt.(*ast.KeyValueExpr)
		if !ok {
			return "Record<string, " + valTS + ">"
		}
		lit, ok := kv.Key.(*ast.BasicLit)
		if !ok || lit.Kind != token.STRING {
			return "Record<string, " + valTS + ">"
		}
		key, err := strconv.Unquote(lit.Value)
		if err != nil {
			return "Record<string, " + valTS + ">"
		}
		fieldTS := valTS
		if fieldTS == "unknown" {
			if inferred := basicValueTS(pkg, kv.Value); inferred != "" {
				fieldTS = inferred
			}
		}
		fields = append(fields, strconv.Quote(key)+": "+fieldTS)
	}
	slices.Sort(fields)
	return "{ " + strings.Join(fields, "; ") + " }"
}

func basicValueTS(pkg *inspectedPackage, expr ast.Expr) string {
	switch e := expr.(type) {
	case *ast.BasicLit:
		switch e.Kind {
		case token.STRING, token.CHAR:
			return "string"
		case token.INT, token.FLOAT:
			return "number"
		}
	case *ast.Ident:
		if e.Name == "true" || e.Name == "false" {
			return "boolean"
		}
	case *ast.CompositeLit:
		if e.Type != nil {
			return goExprToTS(pkg, e.Type, map[string]bool{})
		}
	}
	return "unknown"
}

func goExprToTS(pkg *inspectedPackage, expr ast.Expr, seen map[string]bool) string {
	switch t := expr.(type) {
	case *ast.Ident:
		switch t.Name {
		case "string":
			return "string"
		case "bool":
			return "boolean"
		case "int", "int8", "int16", "int32", "int64",
			"uint", "uint8", "uint16", "uint32", "uint64", "uintptr",
			"float32", "float64", "byte", "rune":
			return "number"
		case "any":
			return "unknown"
		}
		if pkg != nil {
			if def, ok := pkg.Types[t.Name]; ok && !seen[t.Name] {
				seen[t.Name] = true
				defer delete(seen, t.Name)
				return goExprToTS(pkg, def, seen)
			}
		}
		return "unknown"
	case *ast.StarExpr:
		inner := goExprToTS(pkg, t.X, seen)
		if inner == "unknown" {
			return "unknown"
		}
		return inner + " | null"
	case *ast.ArrayType:
		if ident, ok := t.Elt.(*ast.Ident); ok && ident.Name == "byte" {
			return "string"
		}
		return "Array<" + goExprToTS(pkg, t.Elt, seen) + ">"
	case *ast.MapType:
		return "Record<string, " + goExprToTS(pkg, t.Value, seen) + ">"
	case *ast.SelectorExpr:
		if x, ok := t.X.(*ast.Ident); ok {
			if x.Name == "time" && t.Sel.Name == "Time" {
				return "string"
			}
			if x.Name == "json" && t.Sel.Name == "RawMessage" {
				return "unknown"
			}
		}
		return "unknown"
	case *ast.StructType:
		return structTypeToTS(pkg, t, seen)
	case *ast.InterfaceType:
		return "unknown"
	}
	return "unknown"
}

func structTypeToTS(pkg *inspectedPackage, st *ast.StructType, seen map[string]bool) string {
	if st.Fields == nil || len(st.Fields.List) == 0 {
		return "Record<string, never>"
	}
	fields := make([]string, 0, len(st.Fields.List))
	for _, field := range st.Fields.List {
		tagName, omitEmpty, skip := parseJSONTag(field.Tag)
		if skip {
			continue
		}
		fieldTS := goExprToTS(pkg, field.Type, seen)
		if len(field.Names) == 0 {
			// Embedded struct: inline its fields when resolved locally.
			if strings.HasPrefix(fieldTS, "{ ") && strings.HasSuffix(fieldTS, " }") {
				inner := strings.TrimSuffix(strings.TrimPrefix(fieldTS, "{ "), " }")
				if inner != "" {
					fields = append(fields, inner)
				}
			}
			continue
		}
		for _, name := range field.Names {
			if !name.IsExported() {
				continue
			}
			jsonName := name.Name
			if tagName != "" {
				jsonName = tagName
			}
			optional := ""
			if omitEmpty {
				optional = "?"
			}
			fields = append(fields, strconv.Quote(jsonName)+optional+": "+fieldTS)
		}
	}
	if len(fields) == 0 {
		return "Record<string, never>"
	}
	return "{ " + strings.Join(fields, "; ") + " }"
}

func parseJSONTag(tagLit *ast.BasicLit) (name string, omitEmpty, skip bool) {
	if tagLit == nil {
		return "", false, false
	}
	raw, err := strconv.Unquote(tagLit.Value)
	if err != nil {
		return "", false, false
	}
	tag := reflect.StructTag(raw).Get("json")
	if tag == "-" {
		return "", false, true
	}
	if tag == "" {
		return "", false, false
	}
	parts := strings.Split(tag, ",")
	name = parts[0]
	for _, opt := range parts[1:] {
		if opt == "omitempty" || opt == "omitzero" {
			omitEmpty = true
		}
	}
	return name, omitEmpty, false
}
