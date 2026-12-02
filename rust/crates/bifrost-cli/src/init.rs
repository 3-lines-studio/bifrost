use crate::view::Framework;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub struct InitOptions {
    pub directory: PathBuf,
    pub no_install: bool,
    pub classic: bool,
    pub lang: String,
    pub framework: String,
}

pub fn run_init(opts: InitOptions) -> Result<(), String> {
    let lang = if opts.lang.trim().is_empty() {
        "rust".to_string()
    } else {
        opts.lang.trim().to_lowercase()
    };
    if lang != "rust" {
        return Err(format!(
            "bifrost: unsupported --lang {:?} in the Rust CLI (use \"rust\", or use the Go CLI for Go apps)",
            opts.lang
        ));
    }

    let fw_name = if opts.framework.trim().is_empty() {
        "svelte"
    } else {
        opts.framework.trim()
    };
    let framework = Framework::for_name(fw_name)?;
    if opts.classic && framework != Framework::Svelte {
        return Err("bifrost: --classic supports only the svelte view layer".to_string());
    }
    if opts.classic {
        eprintln!(
            "bifrost: note: --classic scaffolds the advanced/legacy programmatic router; most apps should use the default App Router"
        );
    }

    let directory = if opts.directory.is_absolute() {
        opts.directory
    } else {
        std::env::current_dir()
            .map_err(|e| format!("bifrost: cwd: {e}"))?
            .join(opts.directory)
    };
    let base_name = directory
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("bifrost-app");
    let crate_name = rust_crate_name(base_name);

    let files = if opts.classic {
        rust_svelte_classic_scaffold(&crate_name)
    } else {
        rust_app_router_scaffold(&crate_name, framework)
    };

    for rel in files.keys() {
        let path = directory.join(rel);
        if path.exists() {
            return Err(format!("bifrost: refusing to overwrite {}", path.display()));
        }
    }
    for (rel, content) in &files {
        let path = directory.join(rel);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("bifrost: create {}: {e}", parent.display()))?;
        }
        fs::write(&path, content).map_err(|e| format!("bifrost: write {}: {e}", path.display()))?;
    }

    println!("Created {}", directory.display());
    if opts.no_install {
        println!(
            "Run: cd {} && bun install && bifrost dev .",
            directory.display()
        );
        return Ok(());
    }
    run_scaffold_step(&directory, "bun", &["install"]);
    Ok(())
}

fn run_scaffold_step(dir: &Path, bin: &str, args: &[&str]) {
    println!("Running {bin} {}...", args.join(" "));
    let res = Command::new(bin)
        .args(args)
        .current_dir(dir)
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .status();
    match res {
        Ok(status) if status.success() => {}
        _ => {
            eprintln!(
                "bifrost: {bin} {} failed; run it manually before bifrost dev",
                args.join(" ")
            );
        }
    }
}

fn rust_crate_name(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
            out.push(ch.to_ascii_lowercase());
        } else {
            out.push('-');
        }
    }
    let clean = out.trim_matches('-').to_string();
    if clean.is_empty() {
        "bifrost-app".to_string()
    } else {
        clean
    }
}

fn rust_app_router_scaffold(crate_name: &str, framework: Framework) -> BTreeMap<String, String> {
    let mut files = rust_svelte_app_router_scaffold(crate_name);
    match framework {
        Framework::Svelte => {}
        Framework::React => {
            files.remove("svelte.config.js");
            files.remove("app/layout.svelte");
            files.remove("app/page.svelte");
            files.remove("app/about/page.svelte");
            files.remove("app/not-found.svelte");
            files.insert("package.json".into(), REACT_SCAFFOLD_PACKAGE.into());
            files.insert("vite.config.ts".into(), REACT_SCAFFOLD_VITE.into());
            files.insert("app/layout.tsx".into(), REACT_SCAFFOLD_LAYOUT.into());
            files.insert("app/page.tsx".into(), REACT_SCAFFOLD_PAGE.into());
            files.insert(
                "app/about/page.tsx".into(),
                "export const metadata = { title: \"About\" };\nexport default function About() {\n  return <main className=\"space-y-2\"><h1 className=\"text-2xl font-bold\">About</h1><p>Statically prerendered at build time.</p></main>;\n}\n".into(),
            );
            files.insert(
                "app/not-found.tsx".into(),
                "export default function NotFound() {\n  return <main className=\"space-y-2\"><h1 className=\"text-2xl font-bold\">Not Found</h1></main>;\n}\n".into(),
            );
        }
        Framework::Solid => {
            files.remove("svelte.config.js");
            files.remove("app/layout.svelte");
            files.remove("app/page.svelte");
            files.remove("app/about/page.svelte");
            files.remove("app/not-found.svelte");
            files.insert("package.json".into(), SOLID_SCAFFOLD_PACKAGE.into());
            files.insert("vite.config.ts".into(), SOLID_SCAFFOLD_VITE.into());
            files.insert("app/layout.tsx".into(), SOLID_SCAFFOLD_LAYOUT.into());
            files.insert("app/page.tsx".into(), SOLID_SCAFFOLD_PAGE.into());
            files.insert(
                "app/about/page.tsx".into(),
                "export const metadata = { title: \"About\" };\nexport default function About() {\n  return <main class=\"space-y-2\"><h1 class=\"text-2xl font-bold\">About</h1><p>Statically prerendered at build time.</p></main>;\n}\n".into(),
            );
            files.insert(
                "app/not-found.tsx".into(),
                "export default function NotFound() {\n  return <main class=\"space-y-2\"><h1 class=\"text-2xl font-bold\">Not Found</h1></main>;\n}\n".into(),
            );
        }
    }
    files
}

fn rust_svelte_app_router_scaffold(crate_name: &str) -> BTreeMap<String, String> {
    let mut files = BTreeMap::new();
    files.insert(
        "Cargo.toml".into(),
        format!(
            "[workspace]\n\n[package]\nname = \"{crate_name}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[dependencies]\naxum = \"0.8\"\nbifrost = {{ git = \"https://github.com/3-lines-studio/bifrost\", package = \"bifrost\" }}\ninclude_dir = \"0.7\"\nserde = {{ version = \"1\", features = [\"derive\"] }}\nserde_json = \"1\"\ntokio = {{ version = \"1\", features = [\"macros\", \"rt-multi-thread\"] }}\n"
        ),
    );
    files.insert(
        "build.rs".into(),
        r#"fn main() {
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
"#
        .into(),
    );
    files.insert(
        "src/main.rs".into(),
        "include!(\"../.bifrost/app/app_router.rs\");\n".into(),
    );
    files.insert("package.json".into(), SVELTE_SCAFFOLD_PACKAGE.into());
    files.insert("vite.config.ts".into(), SVELTE_SCAFFOLD_VITE.into());
    files.insert("svelte.config.js".into(), SVELTE_SCAFFOLD_CONFIG.into());
    files.insert("app/style.css".into(), "@import \"tailwindcss\";\n".into());
    files.insert("app/layout.svelte".into(), SVELTE_SCAFFOLD_LAYOUT.into());
    files.insert("app/page.svelte".into(), SVELTE_SCAFFOLD_PAGE.into());
    files.insert(
        "app/page.rs".into(),
        r#"use axum::extract::{Query, Request};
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
"#
        .into(),
    );
    files.insert(
        "app/about/page.rs".into(),
        "pub const MODE: &str = \"static\";\n".into(),
    );
    files.insert(
        "app/about/page.svelte".into(),
        r#"<script module>
  export const metadata = { title: "About" };
</script>

<main class="space-y-2">
  <h1 class="text-2xl font-bold">About</h1>
  <p>Statically prerendered at build time by Svelte 5 + Vite.</p>
</main>
"#
        .into(),
    );
    files.insert(
        "app/not-found.svelte".into(),
        r#"<main class="space-y-2">
  <h1 class="text-2xl font-bold">Not Found</h1>
  <p>The page you requested does not exist.</p>
</main>
"#
        .into(),
    );
    files.insert(
        "app/api/health/route.rs".into(),
        r#"use axum::Json;

pub async fn get() -> Json<serde_json::Value> {
    Json(serde_json::json!({ "ok": true, "runtime": "rust" }))
}
"#
        .into(),
    );
    files.insert(
        ".gitignore".into(),
        ".bifrost/\nnode_modules/\ntarget/\n".into(),
    );
    files
}

fn rust_svelte_classic_scaffold(crate_name: &str) -> BTreeMap<String, String> {
    let mut files = BTreeMap::new();
    files.insert(
        "Cargo.toml".into(),
        format!(
            "[workspace]\n\n[package]\nname = \"{crate_name}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[dependencies]\naxum = \"0.8\"\nbifrost = {{ git = \"https://github.com/3-lines-studio/bifrost\", package = \"bifrost\" }}\ninclude_dir = \"0.7\"\nserde = {{ version = \"1\", features = [\"derive\"] }}\nserde_json = \"1\"\ntokio = {{ version = \"1\", features = [\"macros\", \"rt-multi-thread\"] }}\n"
        ),
    );
    files.insert(
        "build.rs".into(),
        "fn main() {\n    println!(\"cargo:rerun-if-changed=.bifrost/manifest.json\");\n}\n".into(),
    );
    files.insert(
        "src/main.rs".into(),
        r#"use axum::extract::{Query, Request};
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
"#
        .into(),
    );
    files.insert("package.json".into(), SVELTE_SCAFFOLD_PACKAGE.into());
    files.insert("vite.config.ts".into(), SVELTE_SCAFFOLD_VITE.into());
    files.insert("svelte.config.js".into(), SVELTE_SCAFFOLD_CONFIG.into());
    files.insert(
        "pages/style.css".into(),
        "@import \"tailwindcss\";\n".into(),
    );
    files.insert(
        "pages/home.svelte".into(),
        r#"<script lang="ts">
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
"#
        .into(),
    );
    files.insert(
        "pages/about.svelte".into(),
        r#"<svelte:head>
  <title>About</title>
</svelte:head>

<main class="p-6">
  <h1 class="text-2xl font-bold">About</h1>
  <p>Prerendered statically at build time by Svelte 5 + Vite.</p>
</main>
"#
        .into(),
    );
    files.insert(
        "pages/app.svelte".into(),
        r#"<script lang="ts">
  let clicks = $state(0);
</script>

<main class="p-6">
  <h1 class="text-2xl font-bold">Client App</h1>
  <button onclick={() => clicks++}>Clicks: {clicks}</button>
</main>
"#
        .into(),
    );
    files.insert(
        ".bifrost/embed.placeholder".into(),
        "generated by bifrost\n".into(),
    );
    files.insert(
        ".gitignore".into(),
        ".bifrost/*\n!.bifrost/embed.placeholder\nnode_modules/\ntarget/\n".into(),
    );
    files
}

const SVELTE_SCAFFOLD_PACKAGE: &str = r#"{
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
"#;

const SVELTE_SCAFFOLD_VITE: &str = r#"import { defineConfig } from "vite";
import { svelte } from "@sveltejs/vite-plugin-svelte";
import tailwindcss from "@tailwindcss/vite";

export default defineConfig({ plugins: [svelte(), tailwindcss()] });
"#;

const SVELTE_SCAFFOLD_CONFIG: &str = r#"export default {
  compilerOptions: {
    experimental: {
      async: true,
    },
  },
};
"#;

const SVELTE_SCAFFOLD_LAYOUT: &str = r#"<script module>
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
"#;

const SVELTE_SCAFFOLD_PAGE: &str = r#"<script>
  let { name } = $props();
</script>

<div>
  <h1 class="text-2xl">Hello {name}</h1>
  <p>
    The App Router found this page at <code>app/page.svelte</code>, and <code>app/page.rs</code> loads its props.
  </p>
</div>
"#;

const REACT_SCAFFOLD_PACKAGE: &str = r#"{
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
"#;

const REACT_SCAFFOLD_VITE: &str = r#"import { defineConfig } from 'vite';
import react from '@vitejs/plugin-react';
import tailwindcss from '@tailwindcss/vite';

export default defineConfig({ plugins: [react(), tailwindcss()] });
"#;

const REACT_SCAFFOLD_LAYOUT: &str = r#"import type { ReactNode } from "react";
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
"#;

const REACT_SCAFFOLD_PAGE: &str = r#"export default function Page({ name }: { name: string }) {
  return (
    <>
      <h1 className="text-2xl">Hello {name}</h1>
      <p>
        The App Router found this page at <code>app/page.tsx</code>, and <code>app/page.rs</code> loads its props.
      </p>
    </>
  );
}
"#;

const SOLID_SCAFFOLD_PACKAGE: &str = r#"{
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
"#;

const SOLID_SCAFFOLD_VITE: &str = r#"import { defineConfig } from "vite";
import solid from "@solidjs/vite-plugin";
import tailwindcss from "@tailwindcss/vite";

export default defineConfig({ plugins: [solid({ ssr: true }), tailwindcss()] });
"#;

const SOLID_SCAFFOLD_LAYOUT: &str = r#"import type { JSX } from "solid-js";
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
"#;

const SOLID_SCAFFOLD_PAGE: &str = r#"export default function Page(props: { name: string }) {
  return (
    <div>
      <h1 class="text-2xl">Hello {props.name}</h1>
      <p>
        The App Router found this page at <code>app/page.tsx</code>, and <code>app/page.rs</code> loads its props.
      </p>
    </div>
  );
}
"#;
