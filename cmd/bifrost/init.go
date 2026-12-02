package main

import (
	"flag"
	"fmt"
	"go/format"
	"os"
	"os/exec"
	"path/filepath"
	"regexp"
	"strings"

	"github.com/3-lines-studio/bifrost/internal/view"
)

var moduleCleaner = regexp.MustCompile(`[^a-zA-Z0-9._/-]+`)

func runInit(args []string) error {
	flags := flag.NewFlagSet("init", flag.ContinueOnError)
	noInstall := flags.Bool("no-install", false, "skip running go get, go mod tidy, and bun install after scaffolding")
	classic := flags.Bool("classic", false, "advanced/legacy: scaffold the manual programmatic router (not recommended; prefer the default App Router)")
	langName := flags.String("lang", "go", "backend language: go or rust")
	frameworkName := flags.String("framework", "", "view framework: react, solid, or svelte (defaults to react for Go, svelte for Rust)")
	if err := flags.Parse(args); err != nil {
		return err
	}
	rest := flags.Args()
	if len(rest) != 1 {
		return fmt.Errorf("usage: bifrost init [--no-install] [--lang go|rust] [--framework react|solid|svelte] <directory>")
	}
	lang := strings.ToLower(strings.TrimSpace(*langName))
	if lang != "go" && lang != "rust" {
		return fmt.Errorf("bifrost: unsupported --lang %q (use go or rust)", *langName)
	}
	selectedFramework := *frameworkName
	if selectedFramework == "" {
		if lang == "rust" {
			selectedFramework = "svelte"
		} else {
			selectedFramework = "react"
		}
	}
	framework, err := view.For(selectedFramework)
	if err != nil {
		return err
	}
	if lang == "go" && *classic && framework.Name() != "react" {
		return fmt.Errorf("bifrost: --classic supports only the react view layer")
	}
	if lang == "rust" && *classic && framework.Name() != "svelte" {
		return fmt.Errorf("bifrost: --lang rust --classic supports only the svelte view layer")
	}
	if *classic {
		fmt.Fprintln(os.Stderr, "bifrost: note: --classic scaffolds the advanced/legacy programmatic router; most apps should use the default App Router")
	}
	directory, err := filepath.Abs(rest[0])
	if err != nil {
		return err
	}
	module := moduleCleaner.ReplaceAllString(filepath.Base(directory), "-")
	var files map[string]string
	if lang == "rust" {
		if *classic {
			files = rustSvelteClassicScaffold(module)
		} else {
			files = rustAppRouterScaffold(module, framework)
		}
	} else {
		files = map[string]string{
			"go.mod":                     "module " + module + "\n\ngo 1.27.0\n",
			"package.json":               "{\n  \"private\": true,\n  \"type\": \"module\",\n  \"dependencies\": {\n    \"react\": \"19.2.4\",\n    \"react-dom\": \"19.2.4\"\n  },\n  \"devDependencies\": {\n    \"@tailwindcss/vite\": \"4.3.3\",\n    \"@types/react\": \"19.2.14\",\n    \"@types/react-dom\": \"19.2.3\",\n    \"@vitejs/plugin-react\": \"6.0.5\",\n    \"tailwindcss\": \"4.3.3\",\n    \"vite\": \"8.2.1\"\n  }\n}\n",
			"main.go":                    "package main\n\nimport (\n\t\"context\"\n\t\"log\"\n\t\"os\"\n\t\"os/signal\"\n\t\"syscall\"\n\n\t\"github.com/3-lines-studio/bifrost\"\n)\n\nfunc main() {\n\tapp, err := bifrost.New(bifrost.Config{\n\t\tAssets: bifrostAssets,\n\t\tRoutes: []bifrost.Route{bifrost.Server(\"/{$}\", \"pages/home.tsx\", nil)},\n\t})\n\tif err != nil { log.Fatal(err) }\n\tif bifrost.Building() { return }\n\tdefer app.Close(context.Background())\n\tctx, stop := signal.NotifyContext(context.Background(), os.Interrupt, syscall.SIGTERM)\n\tdefer stop()\n\tif err := bifrost.Serve(ctx, app.Handler()); err != nil { log.Print(err) }\n}\n",
			"pages/home.tsx":             "import React from 'react';\nimport './style.css';\n\nexport function Head() { return <title>Bifrost</title>; }\nexport function Page() { return <main className=\"p-6\"><h1>Bifrost</h1></main>; }\n",
			"pages/style.css":            "@import \"tailwindcss\";\n",
			"vite.config.ts":             "import { defineConfig } from 'vite';\nimport react from '@vitejs/plugin-react';\nimport tailwindcss from '@tailwindcss/vite';\n\nexport default defineConfig({ plugins: [react(), tailwindcss()] });\n",
			"bifrost.d.ts":               "declare module 'virtual:bifrost/routes' {\n  export interface BifrostRoute {\n    pattern: string;\n    view: string;\n    kind: 'server' | 'static' | 'client';\n  }\n\n  export const routes: BifrostRoute[];\n\n  export function href(pattern: string, params?: Record<string, string | string[]>): string;\n}\n\ndeclare module 'virtual:bifrost/navigation' {\n  export function navigate(href: string): Promise<void>;\n  export function replace(href: string): Promise<void>;\n  export function refresh(): Promise<void>;\n  export function Link(props: { href: string; children?: unknown } & Record<string, unknown>): any;\n  export function usePathname(): string;\n  export function useParams(): Record<string, string | string[]>;\n  export function useSearchParams(): URLSearchParams;\n  export function useRouter(): {\n    push(href: string): Promise<void>;\n    replace(href: string): Promise<void>;\n    refresh(): Promise<void>;\n    back(): void;\n    forward(): void;\n  };\n}\n",
			"zz_bifrost_gen.go":          "// Code generated by bifrost. DO NOT EDIT.\n\npackage main\n\nimport (\n\t\"embed\"\n\t\"io/fs\"\n)\n\n//go:embed all:.bifrost\nvar bifrostEmbedded embed.FS\n\nvar bifrostAssets fs.FS = func() fs.FS { assets, err := fs.Sub(bifrostEmbedded, \".bifrost\"); if err != nil { panic(err) }; return assets }()\n",
			".bifrost/embed.placeholder": "generated by bifrost\n",
			".gitignore":                 ".bifrost/*\n!.bifrost/embed.placeholder\nnode_modules/\n",
		}
		if !*classic {
			files = appRouterScaffold(module, framework)
		}
	}
	for name := range files {
		path := filepath.Join(directory, filepath.FromSlash(name))
		if _, err := os.Stat(path); err == nil {
			return fmt.Errorf("refusing to overwrite %s", path)
		}
	}
	for name, content := range files {
		path := filepath.Join(directory, filepath.FromSlash(name))
		if err := os.MkdirAll(filepath.Dir(path), 0o755); err != nil {
			return err
		}
		data := []byte(content)
		if filepath.Ext(path) == ".go" {
			formatted, err := format.Source(data)
			if err != nil {
				return fmt.Errorf("format %s: %w", path, err)
			}
			data = formatted
		}
		if err := os.WriteFile(path, data, 0o644); err != nil {
			return err
		}
	}
	fmt.Printf("Created %s\n", directory)
	if *noInstall {
		if lang == "rust" {
			fmt.Printf("Run: cd %s && bun install && bifrost dev .\n", directory)
		} else {
			fmt.Printf("Run: cd %s && go get -tool github.com/3-lines-studio/bifrost/cmd/bifrost@latest && go mod tidy && bun install\n", directory)
		}
		return nil
	}
	if lang == "rust" {
		runScaffoldStep(directory, "bun", "install")
		return nil
	}
	runScaffoldStep(directory, "go", "get", "-tool", "github.com/3-lines-studio/bifrost/cmd/bifrost@latest")
	runScaffoldStep(directory, "go", "mod", "tidy")
	runScaffoldStep(directory, "bun", "install")
	return nil
}

func rustCrateName(raw string) string {
	clean := strings.Trim(strings.ToLower(strings.ReplaceAll(raw, "/", "-")), "-")
	if clean == "" {
		return "bifrost-app"
	}
	return clean
}

func rustAppRouterScaffold(crateName string, framework view.Framework) map[string]string {
	files := rustSvelteAppRouterScaffold(crateName)
	switch framework.Name() {
	case "react":
		delete(files, "svelte.config.js")
		delete(files, "app/layout.svelte")
		delete(files, "app/page.svelte")
		delete(files, "app/about/page.svelte")
		delete(files, "app/not-found.svelte")
		reactFiles := reactAppRouterScaffold(crateName)
		files["package.json"] = reactFiles["package.json"]
		files["vite.config.ts"] = reactFiles["vite.config.ts"]
		files["app/layout.tsx"] = reactFiles["app/layout.tsx"]
		files["app/page.tsx"] = reactFiles["app/page.tsx"]
		files["app/about/page.tsx"] = "export const metadata = { title: \"About\" };\nexport default function About() {\n  return <main className=\"space-y-2\"><h1 className=\"text-2xl font-bold\">About</h1><p>Statically prerendered at build time.</p></main>;\n}\n"
		files["app/not-found.tsx"] = "export default function NotFound() {\n  return <main className=\"space-y-2\"><h1 className=\"text-2xl font-bold\">Not Found</h1></main>;\n}\n"
	case "solid":
		delete(files, "svelte.config.js")
		delete(files, "app/layout.svelte")
		delete(files, "app/page.svelte")
		delete(files, "app/about/page.svelte")
		delete(files, "app/not-found.svelte")
		files["package.json"] = solidScaffoldPackage
		files["vite.config.ts"] = solidScaffoldVite
		files["app/layout.tsx"] = solidScaffoldLayout
		files["app/page.tsx"] = solidScaffoldPage
		files["app/about/page.tsx"] = "export const metadata = { title: \"About\" };\nexport default function About() {\n  return <main class=\"space-y-2\"><h1 class=\"text-2xl font-bold\">About</h1><p>Statically prerendered at build time.</p></main>;\n}\n"
		files["app/not-found.tsx"] = "export default function NotFound() {\n  return <main class=\"space-y-2\"><h1 class=\"text-2xl font-bold\">Not Found</h1></main>;\n}\n"
	}
	return files
}

func rustSvelteAppRouterScaffold(crateName string) map[string]string {
	clean := rustCrateName(crateName)
	return map[string]string{
		"Cargo.toml": "[package]\nname = \"" + clean + "\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[dependencies]\naxum = \"0.8\"\nbifrost = { git = \"https://github.com/3-lines-studio/bifrost\", package = \"bifrost\" }\ninclude_dir = \"0.7\"\nserde = { version = \"1\", features = [\"derive\"] }\nserde_json = \"1\"\ntokio = { version = \"1\", features = [\"macros\", \"rt-multi-thread\"] }\n",
		"build.rs": `fn main() {
    println!("cargo:rerun-if-changed=.bifrost/app/app_router.rs");
    println!("cargo:rerun-if-changed=.bifrost/app/build/manifest.json");
    let app_dir = std::path::Path::new(".bifrost/app");
    let build_dir = app_dir.join("build");
    let _ = std::fs::create_dir_all(&build_dir);
    let placeholder = build_dir.join("embed.placeholder");
    if !placeholder.exists() {
        let _ = std::fs::write(&placeholder, "generated by bifrost\n");
    }
    let router = app_dir.join("app_router.rs");
    if !router.exists() {
        let _ = std::fs::write(
            &router,
            "fn main() { eprintln!(\"run bifrost dev . or bifrost build . first\"); }\n",
        );
    }
}
`,
		"src/main.rs":       "include!(\"../.bifrost/app/app_router.rs\");\n",
		"package.json":      svelteScaffoldPackage,
		"vite.config.ts":    svelteScaffoldVite,
		"svelte.config.js":  svelteScaffoldConfig,
		"app/style.css":     "@import \"tailwindcss\";\n",
		"app/layout.svelte": svelteScaffoldLayout,
		"app/page.svelte":   svelteScaffoldPage,
		"app/page.rs": `use axum::extract::{Query, Request};
use axum::RequestExt;
use bifrost::{Document, LoaderError, PageData};
use serde::Serialize;
use std::collections::HashMap;

#[derive(Serialize)]
pub struct HomeProps {
    pub name: String,
}

pub async fn load(mut req: Request) -> Result<PageData<HomeProps>, LoaderError> {
    let Query(query) = req
        .extract_parts::<Query<HashMap<String, String>>>()
        .await
        .unwrap_or(Query(HashMap::new()));
    let name = query.get("name").cloned().unwrap_or_default();
    Ok(PageData::new(HomeProps { name }).document(Document {
        lang: "en".into(),
        class: "theme-dark".into(),
        dir: "ltr".into(),
        ..Default::default()
    }))
}
`,
		"app/about/page.rs": "pub const MODE: &str = \"static\";\n",
		"app/about/page.svelte": `<script module>
  export const metadata = { title: "About" };
</script>

<main class="space-y-2">
  <h1 class="text-2xl font-bold">About</h1>
  <p>Statically prerendered at build time by Svelte 5 + Vite.</p>
</main>
`,
		"app/not-found.svelte": `<main class="space-y-2">
  <h1 class="text-2xl font-bold">Not Found</h1>
  <p>The page you requested does not exist.</p>
</main>
`,
		"app/api/health/route.rs": `use axum::Json;

pub async fn get() -> Json<serde_json::Value> {
    Json(serde_json::json!({ "ok": true, "runtime": "rust" }))
}
`,
		".gitignore": ".bifrost/\nnode_modules/\ntarget/\n",
	}
}

func rustSvelteClassicScaffold(crateName string) map[string]string {
	clean := rustCrateName(crateName)
	return map[string]string{
		"Cargo.toml": "[package]\nname = \"" + clean + "\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[dependencies]\naxum = \"0.8\"\nbifrost = { git = \"https://github.com/3-lines-studio/bifrost\", package = \"bifrost\" }\ninclude_dir = \"0.7\"\nserde = { version = \"1\", features = [\"derive\"] }\nserde_json = \"1\"\ntokio = { version = \"1\", features = [\"macros\", \"rt-multi-thread\"] }\n",
		"build.rs":   "fn main() {\n    println!(\"cargo:rerun-if-changed=.bifrost/manifest.json\");\n}\n",
		"src/main.rs": `use axum::extract::{Query, Request};
use axum::routing::get;
use axum::{Json, RequestExt, Router};
use bifrost::{Bifrost, Document, LoaderError, PageData, TS};
use include_dir::{include_dir, Dir};
use serde::Serialize;
use std::collections::HashMap;

static ASSETS: Dir<'_> = include_dir!("$CARGO_MANIFEST_DIR/.bifrost");

#[derive(Serialize, TS)]
#[ts(crate = "bifrost::ts_rs")]
struct HomeProps {
    name: String,
}

async fn load_home(mut req: Request) -> Result<PageData<HomeProps>, LoaderError> {
    let Query(query) = req
        .extract_parts::<Query<HashMap<String, String>>>()
        .await
        .unwrap_or(Query(HashMap::new()));
    let name = query
        .get("name")
        .filter(|s| !s.is_empty())
        .cloned()
        .unwrap_or_else(|| "World".to_string());
    Ok(PageData::new(HomeProps { name }).document(Document {
        lang: "en".into(),
        ..Default::default()
    }))
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let app = Bifrost::builder()
        .framework("svelte")
        .assets(&ASSETS)
        .server_typed("/{$}", "pages/home.svelte", load_home)
        .with_navigation()
        .static_page("/about", "pages/about.svelte")
        .client("/app", "pages/app.svelte")
        .build()
        .await?;

    if bifrost::building() {
        return Ok(());
    }

    let router = Router::new()
        .route("/api/health", get(|| async { Json(serde_json::json!({"ok": true})) }))
        .merge(app.router());

    bifrost::serve(app.resolve_markdown(router)).await?;
    Ok(())
}
`,
		"package.json":     svelteScaffoldPackage,
		"vite.config.ts":   svelteScaffoldVite,
		"svelte.config.js": svelteScaffoldConfig,
		"pages/style.css":  "@import \"tailwindcss\";\n",
		"pages/home.svelte": `<script lang="ts">
  import "./style.css";
  import type { PageProps } from "virtual:bifrost/routes";

  let { name = "World" }: PageProps<"/{$}"> = $props();
  let count = $state(0);
</script>

<svelte:head>
  <title>Bifrost Rust + Svelte</title>
</svelte:head>

<main class="p-6 space-y-4">
  <h1 class="text-2xl font-bold">Hello {name}</h1>
  <button class="px-3 py-1 border rounded" onclick={() => count++}>
    Clicks: {count}
  </button>
</main>
`,
		"pages/about.svelte": `<svelte:head>
  <title>About</title>
</svelte:head>

<main class="p-6">
  <h1 class="text-2xl font-bold">About</h1>
  <p>Prerendered statically at build time by Svelte 5 + Vite.</p>
</main>
`,
		"pages/app.svelte": `<script lang="ts">
  let clicks = $state(0);
</script>

<main class="p-6">
  <h1 class="text-2xl font-bold">Client App</h1>
  <button onclick={() => clicks++}>Clicks: {clicks}</button>
</main>
`,
		".bifrost/embed.placeholder": "generated by bifrost\n",
		".gitignore":                 ".bifrost/*\n!.bifrost/embed.placeholder\nnode_modules/\ntarget/\n",
	}
}

func runScaffoldStep(directory string, args ...string) {
	command := exec.Command(args[0], args[1:]...)
	command.Dir = directory
	command.Stdout = os.Stdout
	command.Stderr = os.Stderr
	fmt.Printf("Running %s...\n", strings.Join(args, " "))
	if err := command.Run(); err != nil {
		fmt.Fprintf(os.Stderr, "bifrost: %s failed; run it manually before bifrost dev\n", strings.Join(args, " "))
	}
}

func appRouterScaffold(module string, framework view.Framework) map[string]string {
	files := reactAppRouterScaffold(module)
	switch framework.Name() {
	case "solid":
		delete(files, "app/layout.tsx")
		delete(files, "app/page.tsx")
		files["package.json"] = solidScaffoldPackage
		files["vite.config.ts"] = solidScaffoldVite
		files["app/layout.tsx"] = solidScaffoldLayout
		files["app/page.tsx"] = solidScaffoldPage
	case "svelte":
		delete(files, "app/layout.tsx")
		delete(files, "app/page.tsx")
		files["package.json"] = svelteScaffoldPackage
		files["vite.config.ts"] = svelteScaffoldVite
		files["svelte.config.js"] = svelteScaffoldConfig
		files["app/layout.svelte"] = svelteScaffoldLayout
		files["app/page.svelte"] = svelteScaffoldPage
	}
	return files
}

func reactAppRouterScaffold(module string) map[string]string {
	return map[string]string{
		"go.mod": "module " + module + "\n\ngo 1.27.0\n",
		"package.json": `{
  "private": true,
  "type": "module",
  "dependencies": {
    "react": "19.2.4",
    "react-dom": "19.2.4"
  },
  "devDependencies": {
    "@tailwindcss/vite": "4.3.3",
    "@types/react": "19.2.14",
    "@types/react-dom": "19.2.3",
    "@vitejs/plugin-react": "6.0.5",
    "tailwindcss": "4.3.3",
    "vite": "8.2.1"
  }
}
`,
		"vite.config.ts": `import { defineConfig } from 'vite';
import react from '@vitejs/plugin-react';
import tailwindcss from '@tailwindcss/vite';

export default defineConfig({ plugins: [react(), tailwindcss()] });
`,
		"bifrost.d.ts": `/// <reference path="./.bifrost/types.d.ts" />

declare module 'virtual:bifrost/routes' {
  export interface BifrostRoute {
    pattern: string;
    view: string;
    kind: 'server' | 'static' | 'client';
  }

  export const routes: BifrostRoute[];

  export function href(pattern: string, params?: Record<string, string | string[]>): string;
}

declare module 'virtual:bifrost/navigation' {
  export type SubmitOptions = {
    action?: string;
    method?: string;
    replace?: boolean;
    onSuccess?: (response: Response) => void;
    onError?: (error: unknown) => void;
  };
  export function navigate(href: string): Promise<void>;
  export function replace(href: string): Promise<void>;
  export function refresh(): Promise<void>;
  export function submit(target: HTMLFormElement | FormData, options?: SubmitOptions): Promise<Response>;
  export function Link(props: { href: string; children?: unknown } & Record<string, unknown>): any;
  export function Form(props: { action?: string; method?: string; replace?: boolean; onSuccess?: (response: Response) => void; onError?: (error: unknown) => void; children?: unknown } & Record<string, unknown>): any;
  export function usePathname(): string;
  export function useParams(): Record<string, string | string[]>;
  export function useSearchParams(): URLSearchParams;
  export function useRouter(): {
    push(href: string): Promise<void>;
    replace(href: string): Promise<void>;
    refresh(): Promise<void>;
    back(): void;
    forward(): void;
  };
}
`,
		"app/layout.tsx": `import type { ReactNode } from "react";
import "./style.css";

export const metadata = {
  title: "Bifrost",
};

export function Layout({ children }: { children: ReactNode }) {
  return (
    <>
      <header className="p-4">
        <a href="/">Bifrost</a>
      </header>
      <main className="p-4">{children}</main>
    </>
  );
}
`,
		"app/page.tsx": `export default function Page({ name }: { name: string }) {
  return (
    <>
      <h1 className="text-2xl">Hello {name}</h1>
      <p>
        The App Router found this page at <code>app/page.tsx</code>, and <code>app/page.go</code> loads its props.
      </p>
    </>
  );
}
`,
		"app/page.go": `package app

import (
	"net/http"

	"github.com/3-lines-studio/bifrost"
)

func Load(r *http.Request) (any, error) {
	return bifrost.PageData{
		Props:    map[string]string{"name": r.URL.Query().Get("name")},
		Document: bifrost.Document{Lang: "en", Class: "theme-dark", Dir: "ltr"},
	}, nil
}
`,
		"app/style.css": `@import "tailwindcss";
`,
		".gitignore": `.bifrost/*
!.bifrost/embed.placeholder
node_modules/
`,
	}
}

const solidScaffoldPackage = `{
  "private": true,
  "type": "module",
  "dependencies": {
    "@solidjs/web": "2.0.3",
    "solid-js": "2.0.3"
  },
  "devDependencies": {
    "@solidjs/vite-plugin": "3.0.1",
    "@tailwindcss/vite": "4.3.3",
    "tailwindcss": "4.3.3",
    "vite": "8.2.1"
  }
}
`

const solidScaffoldVite = `import { defineConfig } from "vite";
import solid from "@solidjs/vite-plugin";
import tailwindcss from "@tailwindcss/vite";

export default defineConfig({ plugins: [solid({ ssr: true }), tailwindcss()] });
`

const solidScaffoldLayout = `import type { JSX } from "solid-js";
import "./style.css";

export const metadata = {
  title: "Bifrost",
};

export function Layout(props: { children?: JSX.Element }) {
  return (
    <div>
      <header class="p-4">
        <a href="/">Bifrost</a>
      </header>
      <main class="p-4">{props.children}</main>
    </div>
  );
}
`

const solidScaffoldPage = `export default function Page(props: { name: string }) {
  return (
    <div>
      <h1 class="text-2xl">Hello {props.name}</h1>
      <p>
        The App Router found this page at <code>app/page.tsx</code>, and <code>app/page.go</code> loads its props.
      </p>
    </div>
  );
}
`

const svelteScaffoldPackage = `{
  "private": true,
  "type": "module",
  "dependencies": {
    "svelte": "5.58.0"
  },
  "devDependencies": {
    "@sveltejs/vite-plugin-svelte": "6.2.1",
    "@tailwindcss/vite": "4.3.3",
    "tailwindcss": "4.3.3",
    "vite": "8.2.1"
  }
}
`

const svelteScaffoldVite = `import { defineConfig } from "vite";
import { svelte } from "@sveltejs/vite-plugin-svelte";
import tailwindcss from "@tailwindcss/vite";

export default defineConfig({ plugins: [svelte(), tailwindcss()] });
`

const svelteScaffoldLayout = `<script module>
  export const metadata = {
    title: "Bifrost",
  };
</script>

<script>
  import "./style.css";

  let { children } = $props();
</script>

<div>
  <header class="p-4">
    <a href="/">Bifrost</a>
  </header>
  <main class="p-4">{@render children?.()}</main>
</div>
`

const svelteScaffoldPage = `<script>
  let { name } = $props();
</script>

<div>
  <h1 class="text-2xl">Hello {name}</h1>
  <p>
    The App Router found this page at <code>app/page.svelte</code>, and <code>app/page.go</code> loads its props.
  </p>
</div>
`

const svelteScaffoldConfig = `export default {
  compilerOptions: {
    experimental: {
      async: true,
    },
  },
};
`
