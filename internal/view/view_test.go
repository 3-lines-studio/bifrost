package view

import (
	"os"
	"path/filepath"
	"strings"
	"testing"
)

func TestForAndDetect(t *testing.T) {
	for _, tc := range []struct {
		input string
		want  string
	}{
		{"", "react"},
		{"react", "react"},
		{"solid", "solid"},
		{"svelte", "svelte"},
	} {
		fw, err := For(tc.input)
		if err != nil {
			t.Fatalf("For(%q): %v", tc.input, err)
		}
		if fw.Name() != tc.want {
			t.Fatalf("For(%q).Name() = %q, want %q", tc.input, fw.Name(), tc.want)
		}
	}
	if _, err := For("vue"); err == nil {
		t.Fatal("For(vue) succeeded")
	}

	writePkg := func(content string) string {
		dir := t.TempDir()
		if err := os.WriteFile(filepath.Join(dir, "package.json"), []byte(content), 0o644); err != nil {
			t.Fatal(err)
		}
		return dir
	}

	if got := Detect(t.TempDir()).Name(); got != "react" {
		t.Fatalf("Detect(empty) = %q, want react", got)
	}
	if got := Detect(writePkg(`{"dependencies":{"react":"19.2.4"}}`)).Name(); got != "react" {
		t.Fatalf("Detect(react) = %q, want react", got)
	}
	if got := Detect(writePkg(`{"dependencies":{"solid-js":"2.0.3"}}`)).Name(); got != "solid" {
		t.Fatalf("Detect(solid) = %q, want solid", got)
	}
	if got := Detect(writePkg(`{"dependencies":{"svelte":"5.58.0"}}`)).Name(); got != "svelte" {
		t.Fatalf("Detect(svelte) = %q, want svelte", got)
	}
}

func TestSupportedVersions(t *testing.T) {
	cases := []struct {
		fw      Framework
		version string
		ok      bool
	}{
		{React{}, "19.2.4", true},
		{React{}, "^19.0.0", true},
		{React{}, "19", true},
		{React{}, "18.3.1", false},
		{Solid{}, "2.0.3", true},
		{Solid{}, "^2.1.0", true},
		{Solid{}, "1.9.5", false},
		{Svelte{}, "5.58.0", true},
		{Svelte{}, "~5.2.0", true},
		{Svelte{}, "4.2.19", false},
	}
	for _, tc := range cases {
		if got := tc.fw.SupportedVersion(tc.version); got != tc.ok {
			t.Errorf("%s.SupportedVersion(%q) = %t, want %t", tc.fw.Name(), tc.version, got, tc.ok)
		}
	}
}

func TestToolchainValidation(t *testing.T) {
	writePkg := func(content string) string {
		dir := t.TempDir()
		if err := os.WriteFile(filepath.Join(dir, "package.json"), []byte(content), 0o644); err != nil {
			t.Fatal(err)
		}
		return dir
	}

	if majorMinor("19.2.4") != "19.2" || majorMinor("bad") != "" {
		t.Fatal("unexpected majorMinor parsing")
	}

	if _, err := (React{}).Toolchain(writePkg(`{"dependencies":{"react":"19.2.4","react-dom":"19.1.0"}}`)); err == nil {
		t.Fatal("React.Toolchain accepted mismatched major.minor versions")
	}
	if tc, err := (React{}).Toolchain(writePkg(`{"dependencies":{"react":"19.2.4","react-dom":"19.2.1"}}`)); err != nil || tc.Name != "react" || tc.Version != "19.2.4" {
		t.Fatalf("React.Toolchain = %+v, err=%v", tc, err)
	}

	if _, err := (Solid{}).Toolchain(writePkg(`{"dependencies":{"solid-js":"2.0.3"}}`)); err == nil {
		t.Fatal("Solid.Toolchain accepted missing @solidjs/web")
	}
	if tc, err := (Solid{}).Toolchain(writePkg(`{"dependencies":{"solid-js":"2.0.3","@solidjs/web":"2.0.3"}}`)); err != nil || tc.Name != "solid" || tc.Version != "2.0.3" {
		t.Fatalf("Solid.Toolchain = %+v, err=%v", tc, err)
	}

	if _, err := (Svelte{}).Toolchain(writePkg(`{"dependencies":{}}`)); err == nil {
		t.Fatal("Svelte.Toolchain accepted missing svelte")
	}
	if tc, err := (Svelte{}).Toolchain(writePkg(`{"dependencies":{"svelte":"5.58.0"}}`)); err != nil || tc.Name != "svelte" || tc.Version != "5.58.0" {
		t.Fatalf("Svelte.Toolchain = %+v, err=%v", tc, err)
	}
}

func TestSolidViewAndMetadataModules(t *testing.T) {
	solid := Solid{}
	meta := solid.MetadataModule()
	if strings.Contains(meta, "ReactNode") {
		t.Fatalf("Solid metadata module references ReactNode:\n%s", meta)
	}
	if !strings.Contains(meta, "JSX.Element[]") {
		t.Fatalf("Solid metadata module missing JSX.Element[]:\n%s", meta)
	}

	out, err := solid.ViewModule(Spec{
		Page:     Import{Path: "/app/page.tsx", Name: "Page", As: "RoutePage", Default: true},
		Wrappers: []Wrapper{{Import: Import{Path: "/app/layout.tsx", Name: "Layout", As: "Layout0"}, Key: "layout.tsx"}},
		Metadata: []Metadata{{Import: Import{Path: "/app/layout.tsx", Name: "metadata", As: "Metadata0"}}},
		NotFound: &Import{Path: "/app/not-found.tsx", Name: "NotFound", As: "NotFound"},
		Loading:  &Import{Path: "/app/loading.tsx", Name: "Loading", As: "RouteLoading"},
	})
	if err != nil {
		t.Fatal(err)
	}
	if out.Pending != "" {
		t.Fatalf("Solid returned separate pending module")
	}
	for _, want := range []string{
		`import { RouteShell } from 'virtual:bifrost/navigation';`,
		`import { Metadata as RouteMetadata } from './metadata.tsx';`,
		`export function layers(`,
		`{ key: "layout.tsx", component: Layout0 }`,
		`export function renderPage(`,
		`export function renderPending(`,
	} {
		if !strings.Contains(out.Main, want) {
			t.Fatalf("Solid ViewModule missing %q:\n%s", want, out.Main)
		}
	}
	solidAPI := solid.NavigationAPI()
	for _, want := range []string{`export function RouteShell(`, `export function Form(`, `export async function submit(`} {
		if !strings.Contains(solidAPI, want) {
			t.Fatalf("Solid NavigationAPI missing %q:\n%s", want, solidAPI)
		}
	}
}

func TestSvelteViewNavigationAndMetadataModules(t *testing.T) {
	svelte := Svelte{}
	api := svelte.NavigationAPI()
	moduleEnd := strings.Index(api, "</script>")
	if moduleEnd < 0 || !strings.Contains(api[:moduleEnd], `import { getContext, setContext } from "svelte";`) {
		t.Fatalf("Svelte NavigationAPI must import getContext in <script module>:\n%s", api)
	}
	for _, want := range []string{
		`export { default as Link } from "./navigation-link.svelte";`,
		`export { default as Form } from "./navigation-form.svelte";`,
		`export { default as RouteShell } from "./navigation-shell.svelte";`,
		`export function createShellState(`,
		`export async function submit(`,
	} {
		if !strings.Contains(api, want) {
			t.Fatalf("Svelte NavigationAPI missing %q:\n%s", want, api)
		}
	}
	files := svelte.NavigationFiles()
	for _, name := range []string{"navigation-api.svelte", "navigation-link.svelte", "navigation-form.svelte", "navigation-layer.svelte", "navigation-shell.svelte"} {
		if files[name] == "" {
			t.Fatalf("Svelte NavigationFiles missing %q", name)
		}
	}
	meta := svelte.MetadataModule()
	if !strings.Contains(meta, "const data = merge(values);") {
		t.Fatalf("Svelte MetadataModule must merge metadata values:\n%s", meta)
	}

	out, err := svelte.ViewModule(Spec{
		Page:     Import{Path: "/app/page.svelte", Name: "Page", As: "RoutePage", Default: true},
		Wrappers: []Wrapper{{Import: Import{Path: "/app/layout.svelte", Name: "Layout", As: "Layout0", Default: true}, Key: "layout.svelte"}},
		Metadata: []Metadata{{Import: Import{Path: "/app/layout.svelte", Name: "metadata", As: "Metadata0"}}},
		Loading:  &Import{Path: "/app/loading.svelte", Name: "Loading", As: "RouteLoading", Default: true},
	})
	if err != nil {
		t.Fatal(err)
	}
	if out.Ext != ".ts" {
		t.Fatalf("Svelte ViewModule Ext = %q, want .ts", out.Ext)
	}
	for _, want := range []string{
		`export const Shell = RouteShell;`,
		`export function renderHead()`,
		`export function layers(`,
		`{ key: "layout.svelte", component: Layout0 }`,
		`export function renderPending(`,
		`component: RouteLoading`,
	} {
		if !strings.Contains(out.Main, want) {
			t.Fatalf("Svelte ViewModule missing %q:\n%s", want, out.Main)
		}
	}

	serverEntry := svelte.ServerEntry(`"./page.ts"`)
	for _, want := range []string{
		`if (options?.headOnly)`,
		`<meta name="bifrost-svelte-head">`,
	} {
		if !strings.Contains(serverEntry, want) {
			t.Fatalf("Svelte ServerEntry missing %q:\n%s", want, serverEntry)
		}
	}
	if strings.Contains(serverEntry, `options?.headOnly && typeof renderHead`) {
		t.Fatalf("Svelte ServerEntry must return metaHead on headOnly without rendering <svelte:head>:\n%s", serverEntry)
	}
}

func TestServerEntriesAvoidStaticOptionalHeadAccess(t *testing.T) {
	for _, fw := range []Framework{React{}, Solid{}} {
		entry := fw.ServerEntry(`"./page.tsx"`)
		if strings.Contains(entry, "M.renderHead") || strings.Contains(entry, "M.Head") {
			t.Fatalf("%s ServerEntry accesses optional head exports statically:\n%s", fw.Name(), entry)
		}
		if !strings.Contains(entry, "Reflect.get(M, 'renderHead')") || !strings.Contains(entry, "Reflect.get(M, 'Head')") {
			t.Fatalf("%s ServerEntry missing Reflect.get lookup:\n%s", fw.Name(), entry)
		}
	}
}

func TestDetectAll(t *testing.T) {
	cases := []struct {
		name string
		pkg  string
		want []string
	}{
		{name: "empty defaults to react", pkg: "", want: []string{"react"}},
		{name: "react only", pkg: `{"dependencies":{"react":"19.2.4"}}`, want: []string{"react"}},
		{name: "solid only", pkg: `{"dependencies":{"solid-js":"1.9.0"}}`, want: []string{"solid"}},
		{name: "svelte only", pkg: `{"dependencies":{"svelte":"5.58.0"}}`, want: []string{"svelte"}},
		{name: "react and svelte", pkg: `{"dependencies":{"react":"19.2.4","svelte":"5.58.0"}}`, want: []string{"react", "svelte"}},
		{name: "solid and svelte", pkg: `{"dependencies":{"solid-js":"1.9.0","svelte":"5.58.0"}}`, want: []string{"solid", "svelte"}},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			dir := t.TempDir()
			if tc.pkg != "" {
				if err := os.WriteFile(filepath.Join(dir, "package.json"), []byte(tc.pkg), 0o644); err != nil {
					t.Fatal(err)
				}
			}
			got := DetectAll(dir)
			if len(got) != len(tc.want) {
				t.Fatalf("DetectAll = %v, want %v", got, tc.want)
			}
			for i, fw := range got {
				if fw.Name() != tc.want[i] {
					t.Fatalf("DetectAll[%d] = %q, want %q", i, fw.Name(), tc.want[i])
				}
			}
		})
	}
}
