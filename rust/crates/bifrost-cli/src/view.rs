use serde::Deserialize;
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Framework {
    React,
    Solid,
    Svelte,
}

#[derive(Debug, Clone, Copy)]
pub struct Names {
    pub page: &'static str,
    pub layout: &'static str,
    pub template: &'static str,
    pub error: &'static str,
    pub not_found: &'static str,
    pub loading: &'static str,
    pub metadata: &'static str,
}

#[derive(Debug, Clone)]
pub struct Toolchain {
    pub name: &'static str,
    pub version: String,
}

#[derive(Debug, Clone)]
pub struct Import {
    pub path: String,
    pub name: String,
    pub alias: String,
    pub default: bool,
}

#[derive(Debug, Clone)]
pub struct Wrapper {
    pub import: Import,
    pub key: String,
    pub template: bool,
}

#[derive(Debug, Clone)]
pub struct Metadata {
    pub import: Import,
    pub generate: bool,
}

#[derive(Debug, Clone)]
pub struct ViewOutput {
    pub main: String,
    pub pending: String,
    pub ext: &'static str,
}

#[derive(Debug, Clone)]
pub struct Spec {
    pub page: Import,
    pub wrappers: Vec<Wrapper>,
    pub errors: Vec<Import>,
    pub not_found: Option<Import>,
    pub loading: Option<Import>,
    pub metadata: Vec<Metadata>,
    pub metadata_uses_props: bool,
    pub not_found_page: bool,
}

pub fn js_quote(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_else(|_| format!("\"{s}\""))
}

impl Framework {
    #[allow(dead_code)]
    pub fn detect(dir: &Path) -> Self {
        if declares(dir, "svelte") {
            Self::Svelte
        } else if declares(dir, "solid-js") {
            Self::Solid
        } else {
            Self::React
        }
    }

    pub fn detect_all(dir: &Path) -> Vec<Self> {
        let mut frameworks = Vec::new();
        if declares(dir, "react") {
            frameworks.push(Self::React);
        } else if declares(dir, "solid-js") {
            frameworks.push(Self::Solid);
        }
        if declares(dir, "svelte") {
            frameworks.push(Self::Svelte);
        }
        if frameworks.is_empty() {
            frameworks.push(Self::React);
        }
        frameworks
    }

    pub fn for_name(name: &str) -> Result<Self, String> {
        match name {
            "" | "react" => Ok(Self::React),
            "solid" => Ok(Self::Solid),
            "svelte" => Ok(Self::Svelte),
            other => Err(format!("bifrost: unsupported view framework {other:?}")),
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::React => "react",
            Self::Solid => "solid",
            Self::Svelte => "svelte",
        }
    }

    pub fn extension(self) -> &'static str {
        match self {
            Self::React | Self::Solid => ".tsx",
            Self::Svelte => ".svelte",
        }
    }

    pub fn default_exports(self) -> bool {
        matches!(self, Self::Svelte)
    }

    pub fn names(self) -> Names {
        match self {
            Self::Svelte => Names {
                page: "page.svelte",
                layout: "layout.svelte",
                template: "template.svelte",
                error: "error.svelte",
                not_found: "not-found.svelte",
                loading: "loading.svelte",
                metadata: "metadata.ts",
            },
            Self::React | Self::Solid => Names {
                page: "page.tsx",
                layout: "layout.tsx",
                template: "template.tsx",
                error: "error.tsx",
                not_found: "not-found.tsx",
                loading: "loading.tsx",
                metadata: "metadata.tsx",
            },
        }
    }

    pub fn entry_files(self, id: &str) -> (String, String) {
        match self {
            Self::Svelte => (format!("{id}-client.ts"), format!("{id}-server.ts")),
            Self::React | Self::Solid => (format!("{id}-client.tsx"), format!("{id}-server.tsx")),
        }
    }

    pub fn mount_entry(self, source_quoted: &str) -> String {
        match self {
            Self::Svelte => format!(
                "import {{ mount }} from 'svelte';\nimport * as M from {source_quoted};\nconst root=document.getElementById('app'); if(!root) throw new Error('missing #app'); if(typeof Reflect.get(M,'layers')==='function'){{const props={{pathname:location.pathname,params:{{}},searchParams:{{}}}};mount(Reflect.get(M,'Shell'),{{target:root,props:{{state:{{layers:Reflect.get(M,'layers')(props,location.pathname),props}}}}}});}}else{{mount(Reflect.get(M,'default'),{{target:root,props:{{}}}});}}\n"
            ),
            Self::React => format!(
                "import React from 'react';\nimport {{ createRoot }} from 'react-dom/client';\nimport {{ Page }} from {source_quoted};\nconst root=document.getElementById('app'); if(!root) throw new Error('missing #app'); createRoot(root).render(React.createElement(Page, {{}}));\n"
            ),
            Self::Solid => format!(
                "import {{ render }} from '@solidjs/web';\nimport {{ Page }} from {source_quoted};\nconst root=document.getElementById('app'); if(!root) throw new Error('missing #app'); render(() => Page({{}}), root);\n"
            ),
        }
    }

    pub fn hydrate_entry(self, source_quoted: &str) -> String {
        match self {
            Self::Svelte => format!(
                "import {{ hydrate }} from 'svelte';\nimport * as M from {source_quoted};\nconst node=document.getElementById('__BIFROST_PROPS__'); const props=node?.textContent ? JSON.parse(node.textContent) : {{}}; const root=document.getElementById('app'); if(!root) throw new Error('missing #app'); if(typeof Reflect.get(M,'layers')==='function'){{hydrate(Reflect.get(M,'Shell'),{{target:root,props:{{state:{{layers:Reflect.get(M,'layers')(props,props.pathname),props}}}}}});}}else{{hydrate(Reflect.get(M,'default'),{{target:root,props}});}}\n"
            ),
            Self::React => format!(
                "import React from 'react';\nimport {{ hydrateRoot }} from 'react-dom/client';\nimport {{ Page }} from {source_quoted};\nconst node=document.getElementById('__BIFROST_PROPS__'); const props=node?.textContent ? JSON.parse(node.textContent) : {{}}; const root=document.getElementById('app'); if(!root) throw new Error('missing #app'); hydrateRoot(root, React.createElement(Page, props));\n"
            ),
            Self::Solid => format!(
                "import {{ hydrate }} from '@solidjs/web';\nimport {{ Page }} from {source_quoted};\nconst node=document.getElementById('__BIFROST_PROPS__'); const props=node?.textContent ? JSON.parse(node.textContent) : {{}}; const root=document.getElementById('app'); if(!root) throw new Error('missing #app'); hydrate(() => Page(props), root);\n"
            ),
        }
    }

    pub fn server_entry(self, source_quoted: &str) -> String {
        match self {
            Self::Svelte => format!(
                "import {{ render as renderComponent }} from 'svelte/server';\nimport * as M from {source_quoted};\nexport async function render(props, _signal, options) {{ const renderHead = Reflect.get(M, 'renderHead'); const metaHead = typeof renderHead === 'function' ? await renderHead(props) : ''; if (options?.headOnly) {{ return {{ head: metaHead, body: '' }}; }} const layers = Reflect.get(M, 'layers'); const result = typeof layers === 'function' ? await renderComponent(Reflect.get(M, 'Shell'), {{ props: {{ state: {{ layers: layers(props, props.pathname), props }} }} }}) : await renderComponent(Reflect.get(M, 'default'), {{ props }}); const svelteHead = result?.head ?? ''; const head = svelteHead ? metaHead + '<meta name=\"bifrost-svelte-head\">' + svelteHead : metaHead; return {{ head, body: result?.body ?? '' }}; }}\n"
            ),
            Self::React => format!(
                "import React from 'react';\nimport {{ renderToReadableStream, renderToString }} from 'react-dom/server';\nimport * as M from {source_quoted};\nexport async function render(props, signal, options) {{ let renderError; const renderHead = Reflect.get(M, 'renderHead'); const Head = Reflect.get(M, 'Head'); const headElement = typeof renderHead === 'function' ? await renderHead(props) : typeof Head === 'function' ? React.createElement(Head, props) : null; const head = headElement ? renderToString(headElement) : ''; if (options?.headOnly) {{ const body = new ReadableStream({{ start(controller) {{ controller.close(); }} }}); return {{ head, body }}; }} const source = await renderToReadableStream(React.createElement(M.Page, props), {{ signal, onError(error) {{ renderError = error instanceof Error ? error : new Error(String(error)); }} }}); const reader = source.getReader(); const body = new ReadableStream({{ async pull(controller) {{ try {{ const result = await reader.read(); if (renderError) throw renderError; if (result.done) controller.close(); else controller.enqueue(result.value); }} catch (error) {{ controller.error(error); }} }}, cancel(reason) {{ return reader.cancel(reason); }} }}); return {{ head, body }}; }}\n"
            ),
            Self::Solid => format!(
                "import {{ generateHydrationScript, renderToStream, renderToString }} from '@solidjs/web';\nimport * as M from {source_quoted};\nexport async function render(props, signal, options) {{ let renderError; const onError = error => {{ renderError = error instanceof Error ? error : new Error(String(error)); }}; const renderHead = Reflect.get(M, 'renderHead'); const Head = Reflect.get(M, 'Head'); const headFn = typeof renderHead === 'function' ? await renderHead(props) : typeof Head === 'function' ? () => Head(props) : null; const renderedHead = headFn ? renderToString(typeof headFn === 'function' ? headFn : () => headFn) : ''; if (options?.headOnly) {{ const body = new ReadableStream({{ start(controller) {{ controller.close(); }} }}); return {{ head: renderedHead, body }}; }} const head = generateHydrationScript() + renderedHead; const source = renderToStream(() => M.Page(props), {{ signal, onError }}); const reader = source.readable.getReader(); const body = new ReadableStream({{ async pull(controller) {{ try {{ const result = await reader.read(); if (renderError) throw renderError; if (result.done) controller.close(); else controller.enqueue(result.value); }} catch (error) {{ controller.error(error); }} }}, cancel(reason) {{ return reader.cancel(reason); }} }}); return {{ head, body }}; }}\n"
            ),
        }
    }

    pub fn navigation_runtime(self) -> &'static str {
        match self {
            Self::Svelte => SVELTE_NAVIGATION_RUNTIME,
            Self::React => REACT_NAVIGATION_RUNTIME,
            Self::Solid => SOLID_NAVIGATION_RUNTIME,
        }
    }

    pub fn navigation_api_file(self) -> &'static str {
        match self {
            Self::Svelte => "navigation-api.svelte",
            Self::React => "navigation-api.ts",
            Self::Solid => "navigation-api.tsx",
        }
    }

    pub fn navigation_files(self) -> BTreeMap<&'static str, String> {
        let mut map = BTreeMap::new();
        match self {
            Self::Svelte => {
                map.insert("navigation-api.svelte", SVELTE_NAVIGATION_API.to_string());
                map.insert("navigation-link.svelte", SVELTE_LINK_COMPONENT.to_string());
                map.insert("navigation-form.svelte", SVELTE_FORM_COMPONENT.to_string());
                map.insert(
                    "navigation-layer.svelte",
                    SVELTE_LAYER_COMPONENT.to_string(),
                );
                map.insert(
                    "navigation-shell.svelte",
                    SVELTE_SHELL_COMPONENT.to_string(),
                );
            }
            Self::React => {
                map.insert(
                    "navigation-api.ts",
                    format!(
                        "{REACT_NAVIGATION_API_PART1}{SUBMIT_HELPER_TS}{REACT_NAVIGATION_API_PART2}"
                    ),
                );
            }
            Self::Solid => {
                map.insert(
                    "navigation-api.tsx",
                    format!(
                        "{SOLID_NAVIGATION_API_PART1}{SUBMIT_HELPER_TS}{SOLID_NAVIGATION_API_PART2}"
                    ),
                );
            }
        }
        map
    }

    pub fn metadata_module(self) -> String {
        match self {
            Self::Svelte => format!("{METADATA_CORE_TS}{SVELTE_METADATA_TAIL}"),
            Self::React => {
                format!(
                    "import type {{ ReactNode }} from 'react';\n\n{METADATA_CORE_TS}{REACT_METADATA_TAIL}"
                )
            }
            Self::Solid => {
                format!(
                    "import type {{ JSX }} from 'solid-js';\n\n{METADATA_CORE_TS}{SOLID_METADATA_TAIL}"
                )
            }
        }
    }

    pub fn toolchain(self, dir: &Path) -> Result<Toolchain, String> {
        match self {
            Self::Svelte => {
                let version = package_version(dir, "svelte");
                if version.is_empty() {
                    return Err("bifrost: svelte must be installed".to_string());
                }
                Ok(Toolchain {
                    name: "svelte",
                    version,
                })
            }
            Self::React => {
                let version = package_version(dir, "react");
                let dom = package_version(dir, "react-dom");
                if version.is_empty() || dom.is_empty() {
                    return Err("bifrost: react and react-dom must be installed".to_string());
                }
                if major_minor(&version) != major_minor(&dom) {
                    return Err(format!(
                        "bifrost: React {version} and React DOM {dom} must use the same major.minor version"
                    ));
                }
                Ok(Toolchain {
                    name: "react",
                    version,
                })
            }
            Self::Solid => {
                let version = package_version(dir, "solid-js");
                let web = package_version(dir, "@solidjs/web");
                if version.is_empty() || web.is_empty() {
                    return Err("bifrost: solid-js and @solidjs/web must be installed".to_string());
                }
                Ok(Toolchain {
                    name: "solid",
                    version,
                })
            }
        }
    }

    pub fn view_module(self, spec: &Spec) -> ViewOutput {
        match self {
            Self::Svelte => svelte_view_module(spec),
            Self::React => react_view_module(spec),
            Self::Solid => solid_view_module(spec),
        }
    }
}

fn svelte_view_module(spec: &Spec) -> ViewOutput {
    let mut out = String::new();
    out.push_str("import { RouteShell");
    if !spec.errors.is_empty() {
        out.push_str(", refresh");
    }
    out.push_str(" } from 'virtual:bifrost/navigation';\n");
    if !spec.metadata.is_empty() {
        out.push_str(&format!(
            "import {{ renderMetadata }} from './{}';\n",
            Framework::Svelte.names().metadata
        ));
        for source in &spec.metadata {
            out.push_str(&format!(
                "import {{ {} as {} }} from {};\n",
                source.import.name,
                source.import.alias,
                js_quote(&source.import.path)
            ));
        }
    }
    out.push_str(&format!(
        "import RoutePage from {};\n",
        js_quote(&spec.page.path)
    ));
    for wrapper in &spec.wrappers {
        out.push_str(&format!(
            "import {} from {};\n",
            wrapper.import.alias,
            js_quote(&wrapper.import.path)
        ));
    }
    for error_view in &spec.errors {
        out.push_str(&format!(
            "import {} from {};\n",
            error_view.alias,
            js_quote(&error_view.path)
        ));
    }
    if let Some(ref nf) = spec.not_found {
        out.push_str(&format!("import NotFound from {};\n", js_quote(&nf.path)));
    }
    if let Some(ref loading) = spec.loading {
        out.push_str(&format!(
            "import RouteLoading from {};\n",
            js_quote(&loading.path)
        ));
    }
    out.push_str("export const Shell = RouteShell;\n");
    if !spec.metadata.is_empty() {
        if spec.metadata_uses_props {
            out.push_str(&format!(
                "export async function renderHead(props: Record<string, unknown>) {{\n  return renderMetadata([{}]);\n}}\n",
                metadata_values(&spec.metadata)
            ));
        } else {
            out.push_str(&format!(
                "export function renderHead() {{\n  return renderMetadata([{}]);\n}}\n",
                metadata_values(&spec.metadata)
            ));
        }
    }
    let wrappers_code = build_wrapper_layers(&spec.wrappers);
    let leaf_code = build_leaf_layer(spec);
    out.push_str("export function layers(props: Record<string, unknown>, pageKey?: string) {\n");
    out.push_str("  const key = pageKey ?? String(props.pathname ?? '');\n");
    out.push_str("  const list: Array<{ key: string; component: any; leafProps?: (p: Record<string, unknown>) => Record<string, unknown> }> = [\n");
    out.push_str(&wrappers_code);
    out.push_str("  ];\n");
    out.push_str(&leaf_code);
    out.push_str("  return list;\n}\n");
    if spec.loading.is_some() {
        out.push_str(
            "export function renderPending(props: Record<string, unknown>, pageKey?: string) {\n",
        );
        out.push_str("  const key = pageKey ?? String(props.pathname ?? '');\n");
        out.push_str("  return [\n");
        out.push_str(&wrappers_code);
        out.push_str(
            "    { key: 'loading:' + key, component: RouteLoading, leafProps: () => ({}) },\n",
        );
        out.push_str("  ];\n}\n");
    }
    ViewOutput {
        main: out,
        pending: String::new(),
        ext: ".ts",
    }
}

fn react_view_module(spec: &Spec) -> ViewOutput {
    let mut imports = String::new();
    imports.push_str("import { Fragment } from 'react';\n");
    imports.push_str("import { RouteProvider } from 'virtual:bifrost/navigation';\n");
    for source in &spec.metadata {
        let name = if source.generate {
            "generateMetadata"
        } else {
            "metadata"
        };
        imports.push_str(&format!(
            "import {{ {name} as {} }} from {};\n",
            source.import.alias,
            js_quote(&source.import.path)
        ));
    }
    if !spec.metadata.is_empty() {
        imports.push_str("import { Metadata as RouteMetadata } from './metadata.tsx';\n");
    }
    write_import(&mut imports, &spec.page);
    for wrapper in &spec.wrappers {
        write_import(&mut imports, &wrapper.import);
    }
    for error_view in &spec.errors {
        write_import(&mut imports, error_view);
    }
    if let Some(ref nf) = spec.not_found {
        write_import(&mut imports, nf);
    }
    if let Some(ref loading) = spec.loading {
        write_import(&mut imports, loading);
    }
    if !spec.errors.is_empty() {
        imports.push_str(
            "import { RouteErrorBoundary, refresh } from 'virtual:bifrost/navigation';\n",
        );
    }

    let mut body = if spec.not_found_page {
        "<RoutePage />".to_string()
    } else {
        "<RoutePage {...props} />".to_string()
    };
    if !spec.errors.is_empty() && !spec.not_found_page {
        let deepest = spec.errors.len() - 1;
        body = format!(
            "<RouteErrorBoundary resetKey={{pageKey}} fallback={{(error, reset) => <ErrorPage{deepest} error={{error}} reset={{reset}} />}}>{body}</RouteErrorBoundary>"
        );
    }
    for index in 0..spec.errors.len() {
        body = format!(
            "props.__bifrostError && props.__bifrostErrorLevel === {index} ? <ErrorPage{index} error={{new Error(String(props.__bifrostError))}} reset={{() => void refresh()}} /> : {body}"
        );
    }
    if spec.not_found.is_some() {
        body = format!("props.__bifrostNotFound ? <NotFound /> : {body}");
    }
    let wrap = |content: &str| {
        let mut wrapped = format!("<Fragment key={{pageKey}}>{{{content}}}</Fragment>");
        for wrapper in spec.wrappers.iter().rev() {
            let key = if wrapper.template {
                "pageKey".to_string()
            } else {
                js_quote(&wrapper.key)
            };
            wrapped = format!(
                "<{} key={{{key}}} {{...props}}>{wrapped}</{}>",
                wrapper.import.alias, wrapper.import.alias
            );
        }
        format!(
            "<RouteProvider pathname={{props.pathname}} params={{props.params}} searchParams={{props.searchParams}}>{wrapped}</RouteProvider>"
        )
    };
    let head = if spec.metadata_uses_props {
        format!(
            "export async function renderHead(props: Record<string, unknown>) {{\n  return <RouteMetadata values={{[{}]}} />;\n}}\n",
            metadata_values(&spec.metadata)
        )
    } else if !spec.metadata.is_empty() {
        format!(
            "export function Head() {{\n  return <RouteMetadata values={{[{}]}} />;\n}}\n",
            metadata_values(&spec.metadata)
        )
    } else if !spec.not_found_page {
        format!("export * from {};\n", js_quote(&spec.page.path))
    } else {
        String::new()
    };
    let mut source = format!(
        "{imports}{head}export function renderPage(props: Record<string, unknown>, pageKey?: string) {{\n  \"use no memo\";\n  return {};\n}}\nexport function Page(props: Record<string, unknown>) {{\n  return renderPage(props);\n}}\n",
        wrap(&body)
    );
    if spec.loading.is_some() {
        source.push_str(&format!(
            "export function renderPending(props: Record<string, unknown>, pageKey?: string) {{\n  \"use no memo\";\n  return {};\n}}\n",
            wrap("<RouteLoading />")
        ));
    }
    ViewOutput {
        main: source,
        pending: String::new(),
        ext: ".tsx",
    }
}

fn solid_view_module(spec: &Spec) -> ViewOutput {
    let mut imports = String::new();
    imports.push_str("import { RouteShell } from 'virtual:bifrost/navigation';\n");
    for source in &spec.metadata {
        let name = if source.generate {
            "generateMetadata"
        } else {
            "metadata"
        };
        imports.push_str(&format!(
            "import {{ {name} as {} }} from {};\n",
            source.import.alias,
            js_quote(&source.import.path)
        ));
    }
    if !spec.metadata.is_empty() {
        imports.push_str("import { Metadata as RouteMetadata } from './metadata.tsx';\n");
    }
    write_import(&mut imports, &spec.page);
    for wrapper in &spec.wrappers {
        write_import(&mut imports, &wrapper.import);
    }
    for error_view in &spec.errors {
        write_import(&mut imports, error_view);
    }
    if let Some(ref nf) = spec.not_found {
        write_import(&mut imports, nf);
    }
    if let Some(ref loading) = spec.loading {
        write_import(&mut imports, loading);
    }
    if !spec.errors.is_empty() {
        imports.push_str("import { refresh } from 'virtual:bifrost/navigation';\n");
    }

    let wrappers_code = build_wrapper_layers(&spec.wrappers);
    let leaf_code = build_leaf_layer(spec);

    let head = if spec.metadata_uses_props {
        format!(
            "export async function renderHead(props: Record<string, unknown>) {{\n  const values = [{}];\n  return () => <RouteMetadata values={{values}} />;\n}}\n",
            metadata_values(&spec.metadata)
        )
    } else if !spec.metadata.is_empty() {
        format!(
            "export function Head(props: Record<string, unknown>) {{\n  return <RouteMetadata values={{[{}]}} />;\n}}\n",
            metadata_values(&spec.metadata)
        )
    } else if !spec.not_found_page {
        format!("export * from {};\n", js_quote(&spec.page.path))
    } else {
        String::new()
    };

    let mut body = String::new();
    body.push_str(&imports);
    body.push_str(&head);
    body.push_str("export function layers(props: Record<string, unknown>, pageKey?: string) {\n");
    body.push_str("  const key = pageKey ?? String(props.pathname ?? '');\n");
    body.push_str("  const list = [\n");
    body.push_str(&wrappers_code);
    body.push_str("  ];\n");
    body.push_str(&leaf_code);
    body.push_str("  return list;\n}\n");
    if spec.loading.is_some() {
        body.push_str(
            "export function renderPending(props: Record<string, unknown>, pageKey?: string) {\n",
        );
        body.push_str("  const key = pageKey ?? String(props.pathname ?? '');\n");
        body.push_str("  return [\n");
        body.push_str(&wrappers_code);
        body.push_str(
            "    { key: 'loading:' + key, component: RouteLoading, leafProps: () => ({}) },\n",
        );
        body.push_str("  ];\n}\n");
    }
    body.push_str(
        "export function renderPage(props: Record<string, unknown>, pageKey?: string) {\n",
    );
    body.push_str("  const current = { layers: layers(props, pageKey), props };\n");
    body.push_str("  return <RouteShell state={() => current} />;\n}\n");
    body.push_str("export function Page(props: Record<string, unknown>) {\n");
    body.push_str("  return renderPage(props);\n}\n");

    ViewOutput {
        main: body,
        pending: String::new(),
        ext: ".tsx",
    }
}

fn write_import(out: &mut String, item: &Import) {
    if item.default {
        out.push_str(&format!(
            "import {} from {};\n",
            item.alias,
            js_quote(&item.path)
        ));
    } else {
        out.push_str(&format!(
            "import {{ {} as {} }} from {};\n",
            item.name,
            item.alias,
            js_quote(&item.path)
        ));
    }
}

fn metadata_values(sources: &[Metadata]) -> String {
    sources
        .iter()
        .map(|s| {
            if s.generate {
                format!("await {}(props)", s.import.alias)
            } else {
                s.import.alias.clone()
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn build_wrapper_layers(wrappers: &[Wrapper]) -> String {
    let mut out = String::new();
    for wrapper in wrappers {
        let key_expr = if wrapper.template {
            format!("{} + key", js_quote(&format!("{}:", wrapper.key)))
        } else {
            js_quote(&wrapper.key)
        };
        out.push_str(&format!(
            "    {{ key: {key_expr}, component: {} }},\n",
            wrapper.import.alias
        ));
    }
    out
}

fn build_leaf_layer(spec: &Spec) -> String {
    let mut out = String::new();
    if spec.not_found.is_some() {
        out.push_str("  if (props.__bifrostNotFound) {\n");
        out.push_str("    list.push({ key: 'not-found:' + key, component: NotFound, leafProps: () => ({}) });\n");
        out.push_str("    return list;\n  }\n");
    }
    for index in 0..spec.errors.len() {
        out.push_str(&format!(
            "  if (props.__bifrostError && props.__bifrostErrorLevel === {index}) {{\n"
        ));
        out.push_str(&format!(
            "    list.push({{ key: 'error-{index}:' + key, component: ErrorPage{index}, leafProps: p => ({{ error: new Error(String(p.__bifrostError)), reset: () => void refresh() }}) }});\n"
        ));
        out.push_str("    return list;\n  }\n");
    }
    if spec.not_found_page {
        out.push_str("  list.push({ key: 'not-found-page:' + key, component: RoutePage, leafProps: () => ({}) });\n");
    } else {
        out.push_str("  list.push({ key: 'page:' + key, component: RoutePage });\n");
    }
    out
}

fn major_minor(version: &str) -> String {
    let mut parts = version.trim().split('.');
    match (parts.next(), parts.next()) {
        (Some(a), Some(b)) => format!("{a}.{b}"),
        _ => String::new(),
    }
}

pub fn package_version(root: &Path, name: &str) -> String {
    let Ok(mut current) =
        fs::canonicalize(root).or_else(|_| std::env::current_dir().map(|d| d.join(root)))
    else {
        return String::new();
    };
    loop {
        let mut installed_path = current.join("node_modules");
        for part in name.split('/') {
            installed_path = installed_path.join(part);
        }
        installed_path = installed_path.join("package.json");
        let v = installed_version(&installed_path);
        if !v.is_empty() {
            return v;
        }
        let v = declared_version(&current.join("package.json"), name);
        if !v.is_empty() {
            return v;
        }
        if !current.pop() {
            return String::new();
        }
    }
}

pub fn declares(dir: &Path, name: &str) -> bool {
    !declared_version(&dir.join("package.json"), name).is_empty()
}

#[derive(Deserialize)]
struct InstalledPkg {
    #[serde(default)]
    version: String,
}

#[derive(Deserialize)]
struct DeclaredPkg {
    #[serde(default)]
    dependencies: BTreeMap<String, String>,
    #[serde(default, rename = "devDependencies")]
    dev_dependencies: BTreeMap<String, String>,
}

fn installed_version(path: &Path) -> String {
    let Ok(data) = fs::read(path) else {
        return String::new();
    };
    serde_json::from_slice::<InstalledPkg>(&data)
        .map(|p| p.version)
        .unwrap_or_default()
}

fn declared_version(path: &Path, name: &str) -> String {
    let Ok(data) = fs::read(path) else {
        return String::new();
    };
    let Ok(pkg) = serde_json::from_slice::<DeclaredPkg>(&data) else {
        return String::new();
    };
    if let Some(v) = pkg.dependencies.get(name)
        && !v.is_empty()
    {
        return v.clone();
    }
    pkg.dev_dependencies.get(name).cloned().unwrap_or_default()
}

// ---------------------------------------------------------------------------
// Embedded view framework templates (matching internal/view/*.go)
// ---------------------------------------------------------------------------

const METADATA_CORE_TS: &str = r#"type Dict = Record<string, unknown>;

const metadataKeys = ['title', 'description', 'keywords', 'alternates', 'robots', 'openGraph'];
const alternatesKeys = ['canonical'];
const robotsKeys = ['index', 'follow'];
const openGraphKeys = ['title', 'description', 'url', 'images'];

function record(value: unknown, where: string, keys: string[]): Dict {
	if (typeof value !== 'object' || value === null || Array.isArray(value)) throw new Error('bifrost: ' + where + ' must be an object');
	const result = value as Dict;
	for (const key of Object.keys(result)) {
		if (result[key] === undefined) continue;
		if (!keys.includes(key)) throw new Error('bifrost: unsupported ' + where + ' key "' + key + '"; supported keys: ' + keys.join(', '));
	}
	return result;
}

function text(value: unknown, where: string): string {
	if (typeof value !== 'string') throw new Error('bifrost: ' + where + ' must be a string');
	return value;
}

function flag(value: unknown, where: string): boolean {
	if (typeof value !== 'boolean') throw new Error('bifrost: ' + where + ' must be a boolean');
	return value;
}

function list(value: unknown, where: string): string[] {
	if (typeof value === 'string') return [value];
	if (Array.isArray(value) && value.every(item => typeof item === 'string')) return value as string[];
	throw new Error('bifrost: ' + where + ' must be a string or an array of strings');
}

function merge(values: unknown[]): Dict {
	const merged: Dict = {};
	for (const value of values) {
		if (value === undefined) continue;
		const source = record(value, 'metadata', metadataKeys);
		for (const key of Object.keys(source)) {
			if (source[key] !== undefined) merged[key] = source[key];
		}
	}
	return merged;
}
"#;

const SUBMIT_HELPER_TS: &str = r#"export type SubmitOptions = {
  action?: string;
  method?: string;
  replace?: boolean;
  onSuccess?: (response: Response) => void;
  onError?: (error: unknown) => void;
};

export async function submit(
  target: HTMLFormElement | FormData,
  options: SubmitOptions = {},
): Promise<Response> {
  const form = typeof HTMLFormElement !== "undefined" && target instanceof HTMLFormElement ? target : undefined;
  const action = options.action ?? form?.getAttribute("action") ?? location.pathname + location.search;
  const method = (options.method ?? form?.getAttribute("method") ?? "post").toUpperCase();
  const data = form ? new FormData(form) : target;
  const url = new URL(action, location.href);
  if (method === "GET") {
    const params = new URLSearchParams();
    for (const [key, value] of data.entries()) {
      if (typeof value === "string") params.append(key, value);
    }
    url.search = params.toString();
    if (options.replace) await replace(url.href);
    else await navigate(url.href);
    const synthetic = new Response(null, { status: 200 });
    options.onSuccess?.(synthetic);
    return synthetic;
  }
  form?.setAttribute("data-bifrost-pending", "true");
  form?.setAttribute("aria-busy", "true");
  try {
    const response = await fetch(url.href, {
      method,
      body: data,
      credentials: "same-origin",
    });
    if (response.redirected) {
      if (options.replace) await replace(response.url);
      else await navigate(response.url);
    } else if (response.ok) {
      await refresh();
    }
    if (response.ok || response.redirected) {
      options.onSuccess?.(response);
    } else {
      options.onError?.(response);
    }
    return response;
  } catch (error) {
    options.onError?.(error);
    throw error;
  } finally {
    form?.removeAttribute("data-bifrost-pending");
    form?.removeAttribute("aria-busy");
  }
}
"#;

const SVELTE_METADATA_TAIL: &str = r#"
function tag(name: string, attributes: Record<string, string>): string {
	let result = '<' + name;
	for (const [key, value] of Object.entries(attributes)) {
		result += ' ' + key + '="' + value.replace(/&/g, '&amp;').replace(/"/g, '&quot;').replace(/</g, '&lt;') + '"';
	}
	return result + '>';
}

export function renderMetadata(values: unknown[]): string {
	const data = merge(values);
	let head = '';
	if (data.title !== undefined) head += tag('title', {}) + text(data.title, 'metadata.title').replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;') + '</title>';
	if (data.description !== undefined) head += tag('meta', { name: 'description', content: text(data.description, 'metadata.description') });
	if (data.keywords !== undefined) head += tag('meta', { name: 'keywords', content: list(data.keywords, 'metadata.keywords').join(', ') });
	if (data.alternates !== undefined) {
		const alternates = record(data.alternates, 'metadata.alternates', alternatesKeys);
		if (alternates.canonical !== undefined) head += tag('link', { rel: 'canonical', href: text(alternates.canonical, 'metadata.alternates.canonical') });
	}
	if (data.robots !== undefined) {
		const robots = record(data.robots, 'metadata.robots', robotsKeys);
		const index = robots.index === undefined ? true : flag(robots.index, 'metadata.robots.index');
		const follow = robots.follow === undefined ? true : flag(robots.follow, 'metadata.robots.follow');
		head += tag('meta', { name: 'robots', content: (index ? 'index' : 'noindex') + ',' + (follow ? 'follow' : 'nofollow') });
	}
	if (data.openGraph !== undefined) {
		const openGraph = record(data.openGraph, 'metadata.openGraph', openGraphKeys);
		if (openGraph.title !== undefined) head += tag('meta', { property: 'og:title', content: text(openGraph.title, 'metadata.openGraph.title') });
		if (openGraph.description !== undefined) head += tag('meta', { property: 'og:description', content: text(openGraph.description, 'metadata.openGraph.description') });
		if (openGraph.url !== undefined) head += tag('meta', { property: 'og:url', content: text(openGraph.url, 'metadata.openGraph.url') });
		if (openGraph.images !== undefined) {
			for (const image of list(openGraph.images, 'metadata.openGraph.images')) {
				head += tag('meta', { property: 'og:image', content: image });
			}
		}
	}
	return head;
}
"#;

const REACT_METADATA_TAIL: &str = r#"
export function Metadata({ values }: { values: unknown[] }) {
	const data = merge(values);
	const tags: ReactNode[] = [];
	if (data.title !== undefined) tags.push(<title key="title">{text(data.title, 'metadata.title')}</title>);
	if (data.description !== undefined) tags.push(<meta key="description" name="description" content={text(data.description, 'metadata.description')} />);
	if (data.keywords !== undefined) tags.push(<meta key="keywords" name="keywords" content={list(data.keywords, 'metadata.keywords').join(', ')} />);
	if (data.alternates !== undefined) {
		const alternates = record(data.alternates, 'metadata.alternates', alternatesKeys);
		if (alternates.canonical !== undefined) tags.push(<link key="canonical" rel="canonical" href={text(alternates.canonical, 'metadata.alternates.canonical')} />);
	}
	if (data.robots !== undefined) {
		const robots = record(data.robots, 'metadata.robots', robotsKeys);
		const index = robots.index === undefined ? true : flag(robots.index, 'metadata.robots.index');
		const follow = robots.follow === undefined ? true : flag(robots.follow, 'metadata.robots.follow');
		tags.push(<meta key="robots" name="robots" content={(index ? 'index' : 'noindex') + ',' + (follow ? 'follow' : 'nofollow')} />);
	}
	if (data.openGraph !== undefined) {
		const openGraph = record(data.openGraph, 'metadata.openGraph', openGraphKeys);
		if (openGraph.title !== undefined) tags.push(<meta key="og:title" property="og:title" content={text(openGraph.title, 'metadata.openGraph.title')} />);
		if (openGraph.description !== undefined) tags.push(<meta key="og:description" property="og:description" content={text(openGraph.description, 'metadata.openGraph.description')} />);
		if (openGraph.url !== undefined) tags.push(<meta key="og:url" property="og:url" content={text(openGraph.url, 'metadata.openGraph.url')} />);
		if (openGraph.images !== undefined) list(openGraph.images, 'metadata.openGraph.images').forEach((image, index) => tags.push(<meta key={'og:image:' + index} property="og:image" content={image} />));
	}
	return <>{tags}</>;
}
"#;

const SOLID_METADATA_TAIL: &str = r#"
export function Metadata({ values }: { values: unknown[] }) {
	const data = merge(values);
	const tags: JSX.Element[] = [];
	if (data.title !== undefined) tags.push(<title>{text(data.title, 'metadata.title')}</title>);
	if (data.description !== undefined) tags.push(<meta name="description" content={text(data.description, 'metadata.description')} />);
	if (data.keywords !== undefined) tags.push(<meta name="keywords" content={list(data.keywords, 'metadata.keywords').join(', ')} />);
	if (data.alternates !== undefined) {
		const alternates = record(data.alternates, 'metadata.alternates', alternatesKeys);
		if (alternates.canonical !== undefined) tags.push(<link rel="canonical" href={text(alternates.canonical, 'metadata.alternates.canonical')} />);
	}
	if (data.robots !== undefined) {
		const robots = record(data.robots, 'metadata.robots', robotsKeys);
		const index = robots.index === undefined ? true : flag(robots.index, 'metadata.robots.index');
		const follow = robots.follow === undefined ? true : flag(robots.follow, 'metadata.robots.follow');
		tags.push(<meta name="robots" content={(index ? 'index' : 'noindex') + ',' + (follow ? 'follow' : 'nofollow')} />);
	}
	if (data.openGraph !== undefined) {
		const openGraph = record(data.openGraph, 'metadata.openGraph', openGraphKeys);
		if (openGraph.title !== undefined) tags.push(<meta property="og:title" content={text(openGraph.title, 'metadata.openGraph.title')} />);
		if (openGraph.description !== undefined) tags.push(<meta property="og:description" content={text(openGraph.description, 'metadata.openGraph.description')} />);
		if (openGraph.url !== undefined) tags.push(<meta property="og:url" content={text(openGraph.url, 'metadata.openGraph.url')} />);
		if (openGraph.images !== undefined) list(openGraph.images, 'metadata.openGraph.images').forEach(image => tags.push(<meta property="og:image" content={image} />));
	}
	return tags;
}
"#;

const SVELTE_NAVIGATION_RUNTIME: &str = r#"import { flushSync, hydrate } from "svelte";
import { createShellState } from "./navigation-api.svelte";

const runtime = {
  hydrate(app, view, props, pathname) {
    const state = createShellState({ layers: view.layers(props, pathname), props });
    hydrate(view.Shell, { target: app, props: { state } });
    return {
      render(tree) {
        flushSync(() => {
          state.layers = tree.layers;
          state.props = tree.props;
        });
      },
      pending(tree) {
        flushSync(() => {
          state.layers = tree.layers;
          state.props = tree.props;
        });
      },
    };
  },
  page(view, props, pathname) {
    return { layers: view.layers(props, pathname), props };
  },
  render(root, tree) {
    root.render(tree);
  },
  pending(root, view, props, pathname) {
    root.pending({ layers: view.renderPending(props, pathname), props });
  },
};
"#;

const SVELTE_NAVIGATION_API: &str = r#"<script module>
  import { getContext, setContext } from "svelte";
  export { default as Link } from "./navigation-link.svelte";
  export { default as Form } from "./navigation-form.svelte";
  export { default as RouteShell } from "./navigation-shell.svelte";

  const routeKey = Symbol.for("bifrost.route");
  const routerKey = Symbol.for("bifrost.router");

  export function setRouter(value) {
    globalThis[routerKey] = value;
  }

  function getRouter() {
    const router = globalThis[routerKey];
    if (!router) throw new Error("Bifrost navigation requires a mounted App Router app");
    return router;
  }

  export function createShellState(initial) {
    let state = $state(initial);
    return state;
  }

  export async function navigate(href) {
    await getRouter().navigate(href);
  }

  export async function replace(href) {
    await getRouter().replace(href);
  }

  export async function refresh() {
    await getRouter().refresh();
  }

  export async function submit(target, options = {}) {
    const form = typeof HTMLFormElement !== "undefined" && target instanceof HTMLFormElement ? target : undefined;
    const action = options.action ?? form?.getAttribute("action") ?? location.pathname + location.search;
    const method = (options.method ?? form?.getAttribute("method") ?? "post").toUpperCase();
    const data = form ? new FormData(form) : target;
    const url = new URL(action, location.href);
    if (method === "GET") {
      const params = new URLSearchParams();
      for (const [key, value] of data.entries()) {
        if (typeof value === "string") params.append(key, value);
      }
      url.search = params.toString();
      if (options.replace) await replace(url.href);
      else await navigate(url.href);
      const synthetic = new Response(null, { status: 200 });
      options.onSuccess?.(synthetic);
      return synthetic;
    }
    form?.setAttribute("data-bifrost-pending", "true");
    form?.setAttribute("aria-busy", "true");
    try {
      const response = await fetch(url.href, {
        method,
        body: data,
        credentials: "same-origin",
      });
      if (response.redirected) {
        if (options.replace) await replace(response.url);
        else await navigate(response.url);
      } else if (response.ok) {
        await refresh();
      }
      if (response.ok || response.redirected) {
        options.onSuccess?.(response);
      } else {
        options.onError?.(response);
      }
      return response;
    } catch (error) {
      options.onError?.(error);
      throw error;
    } finally {
      form?.removeAttribute("data-bifrost-pending");
      form?.removeAttribute("aria-busy");
    }
  }

  export function useRoute() {
    return getContext(routeKey) ?? { pathname: "", params: {}, searchParams: {} };
  }

  export function usePathname() {
    return useRoute().pathname;
  }

  export function useParams() {
    return useRoute().params;
  }

  export function useSearchParams() {
    const values = new URLSearchParams();
    for (const [key, value] of Object.entries(useRoute().searchParams)) {
      if (Array.isArray(value)) {
        for (const item of value) values.append(key, String(item));
        continue;
      }
      values.append(key, String(value));
    }
    return values;
  }

  export function useRouter() {
    return {
      push: href => navigate(href),
      replace: href => replace(href),
      refresh: () => refresh(),
      back: () => history.back(),
      forward: () => history.forward(),
    };
  }
</script>

<script>
  let { pathname = "", params = {}, searchParams = {}, children } = $props();

  setContext(routeKey, {
    get pathname() { return pathname; },
    get params() { return params; },
    get searchParams() { return searchParams; },
  });
</script>

{@render children?.()}
"#;

const SVELTE_LINK_COMPONENT: &str = r#"<script>
  let { href, children, ...rest } = $props();
</script>

<a {href} {...rest}>{@render children?.()}</a>
"#;

const SVELTE_FORM_COMPONENT: &str = r#"<script>
  import { submit } from "./navigation-api.svelte";

  let { action, method = "post", replace = false, onSuccess, onError, onsubmit, children, ...rest } = $props();

  function handleSubmit(event) {
    onsubmit?.(event);
    if (event.defaultPrevented) return;
    event.preventDefault();
    void submit(event.currentTarget, { action, method, replace, onSuccess, onError });
  }
</script>

<form {action} {method} onsubmit={handleSubmit} {...rest}>{@render children?.()}</form>
"#;

const SVELTE_LAYER_COMPONENT: &str = r#"<script>
  import Self from "./navigation-layer.svelte";

  let { layers, index = 0, props } = $props();
  let current = $derived(layers[index]);
</script>

{#if current}
  {#key current.key}
    {#if index + 1 < layers.length}
      {@const Wrapper = current.component}
      <Wrapper {...props}>
        <Self {layers} index={index + 1} {props} />
      </Wrapper>
    {:else}
      {@const Leaf = current.component}
      {#if current.leafProps}
        <Leaf {...current.leafProps(props)} />
      {:else}
        <Leaf {...props} />
      {/if}
    {/if}
  {/key}
{/if}
"#;

const SVELTE_SHELL_COMPONENT: &str = r#"<script>
  import RouteProvider from "./navigation-api.svelte";
  import Layer from "./navigation-layer.svelte";

  let { state } = $props();
</script>

<RouteProvider pathname={state.props.pathname} params={state.props.params} searchParams={state.props.searchParams}>
  <Layer layers={state.layers} index={0} props={state.props} />
</RouteProvider>
"#;

const REACT_NAVIGATION_RUNTIME: &str = r#"import { flushSync } from "react-dom";
import { hydrateRoot } from "react-dom/client";

const runtime = {
  hydrate(app, view, props, pathname, onUncaughtError) {
    return hydrateRoot(app, view.renderPage(props, pathname), { onUncaughtError });
  },
  page(view, props, pathname) {
    return view.renderPage(props, pathname);
  },
  render(root, tree) {
    flushSync(() => root.render(tree));
  },
  pending(root, view, props, pathname) {
    flushSync(() => root.render(view.renderPending(props, pathname)));
  },
};
"#;

const REACT_NAVIGATION_API_PART1: &str = r#"import { Component, createContext, createElement, useContext } from "react";
import type { AnchorHTMLAttributes, FormEvent, FormHTMLAttributes, ReactNode } from "react";

type Router = {
  navigate(href: string): Promise<void>;
  replace(href: string): Promise<void>;
  refresh(): Promise<void>;
};

type Route = {
  pathname: string;
  params: Record<string, unknown>;
  searchParams: Record<string, unknown>;
};

const route = /*#__PURE__*/ createContext<Route>({ pathname: "", params: {}, searchParams: {} });

const routerKey = Symbol.for("bifrost.router");

export function setRouter(value: Router) {
  (globalThis as Record<symbol, unknown>)[routerKey] = value;
}

function getRouter(): Router {
  const router = (globalThis as Record<symbol, unknown>)[routerKey] as Router | undefined;
  if (!router) {
    throw new Error("Bifrost navigation requires a mounted App Router app");
  }
  return router;
}

export async function navigate(href: string): Promise<void> {
  await getRouter().navigate(href);
}

export async function replace(href: string): Promise<void> {
  await getRouter().replace(href);
}

export async function refresh(): Promise<void> {
  await getRouter().refresh();
}

"#;

const REACT_NAVIGATION_API_PART2: &str = r#"export function RouteProvider({ pathname = "", params = {}, searchParams = {}, children }: {
  pathname?: string;
  params?: Record<string, unknown>;
  searchParams?: Record<string, unknown>;
  children?: ReactNode;
}) {
  return createElement(route.Provider, { value: { pathname, params, searchParams } }, children);
}

export function usePathname(): string {
  return useContext(route).pathname;
}

export function useParams(): Record<string, unknown> {
  return useContext(route).params;
}

export function useSearchParams(): URLSearchParams {
  const { searchParams } = useContext(route);
  const values = new URLSearchParams();
  for (const [key, value] of Object.entries(searchParams)) {
    if (Array.isArray(value)) {
      for (const item of value) {
        values.append(key, String(item));
      }
      continue;
    }
    values.append(key, String(value));
  }
  return values;
}

export function useRouter() {
  return {
    push: (href: string) => navigate(href),
    replace: (href: string) => replace(href),
    refresh: () => refresh(),
    back: () => history.back(),
    forward: () => history.forward(),
  };
}

export function Link({ href, children, ...rest }: { href: string } & AnchorHTMLAttributes<HTMLAnchorElement>) {
  return createElement("a", { href, ...rest }, children);
}

export function Form({
  action,
  method = "post",
  replace: replaceHistory,
  onSuccess,
  onError,
  onSubmit,
  children,
  ...rest
}: {
  action?: string;
  method?: string;
  replace?: boolean;
  onSuccess?: (response: Response) => void;
  onError?: (error: unknown) => void;
  children?: ReactNode;
} & Omit<FormHTMLAttributes<HTMLFormElement>, "action" | "method">) {
  const handleSubmit = (event: FormEvent<HTMLFormElement>) => {
    onSubmit?.(event);
    if (event.defaultPrevented) return;
    event.preventDefault();
    void submit(event.currentTarget, {
      action,
      method,
      replace: replaceHistory,
      onSuccess,
      onError,
    });
  };
  return createElement("form", { action, method, onSubmit: handleSubmit, ...rest }, children);
}

type ErrorBoundaryProps = {
  resetKey?: string;
  fallback: (error: Error, reset: () => void) => ReactNode;
  children?: ReactNode;
};

type ErrorBoundaryState = {
  error: Error | null;
};

export class RouteErrorBoundary extends Component<ErrorBoundaryProps, ErrorBoundaryState> {
  state: ErrorBoundaryState = { error: null };

  static getDerivedStateFromError(error: unknown): ErrorBoundaryState {
    return { error: error instanceof Error ? error : new Error(String(error)) };
  }

  componentDidUpdate(prevProps: ErrorBoundaryProps) {
    if (this.state.error && prevProps.resetKey !== this.props.resetKey) {
      this.setState({ error: null });
    }
  }

  render() {
    if (this.state.error) {
      return this.props.fallback(this.state.error, () => {
        this.setState({ error: null });
        void refresh();
      });
    }
    return this.props.children;
  }
}
"#;

const SOLID_NAVIGATION_RUNTIME: &str = r#"import { createSignal } from "solid-js";
import { hydrate } from "@solidjs/web";
import { RouteShell } from "./navigation-api.tsx";

const runtime = {
  hydrate(app, view, props, pathname, onError) {
    const [state, setState] = createSignal({ layers: view.layers(props, pathname), props });
    hydrate(() => <RouteShell state={state} />, app, { onError });
    return {
      render(tree) {
        setState(tree);
      },
      pending(tree) {
        setState(tree);
      },
    };
  },
  page(view, props, pathname) {
    return { layers: view.layers(props, pathname), props };
  },
  render(root, tree) {
    root.render(tree);
  },
  pending(root, view, props, pathname) {
    root.pending({ layers: view.renderPending(props, pathname), props });
  },
};
"#;

const SOLID_NAVIGATION_API_PART1: &str = r#"import { createContext, createMemo, useContext } from "solid-js";
import type { JSX } from "solid-js";

type Router = {
  navigate(href: string): Promise<void>;
  replace(href: string): Promise<void>;
  refresh(): Promise<void>;
};

type Route = {
  pathname: string;
  params: Record<string, unknown>;
  searchParams: Record<string, unknown>;
};

export type ShellLayer = {
  key: string;
  component: (props: any) => JSX.Element;
  leafProps?: (props: Record<string, unknown>) => Record<string, unknown>;
};

export type ShellState = {
  layers: ShellLayer[];
  props: Record<string, unknown>;
};

const defaultRoute: Route = { pathname: "", params: {}, searchParams: {} };
const route = /*#__PURE__*/ createContext<() => Route>(() => defaultRoute);
const Route = route;

const routerKey = Symbol.for("bifrost.router");

export function setRouter(value: Router) {
  (globalThis as Record<symbol, unknown>)[routerKey] = value;
}

function getRouter(): Router {
  const router = (globalThis as Record<symbol, unknown>)[routerKey] as Router | undefined;
  if (!router) {
    throw new Error("Bifrost navigation requires a mounted App Router app");
  }
  return router;
}

export async function navigate(href: string): Promise<void> {
  await getRouter().navigate(href);
}

export async function replace(href: string): Promise<void> {
  await getRouter().replace(href);
}

export async function refresh(): Promise<void> {
  await getRouter().refresh();
}

"#;

const SOLID_NAVIGATION_API_PART2: &str = r#"export function RouteProvider(props: {
  route?: () => Route;
  pathname?: string;
  params?: Record<string, unknown>;
  searchParams?: Record<string, unknown>;
  children?: JSX.Element;
}) {
  const value = props.route ?? (() => ({
    pathname: props.pathname ?? "",
    params: props.params ?? {},
    searchParams: props.searchParams ?? {},
  }));
  return <Route value={value}>{props.children}</Route>;
}

function liveProps(get: () => Record<string, unknown>): Record<string, unknown> {
  return new Proxy({} as Record<string, unknown>, {
    get(_, key) {
      return get()[key as string];
    },
    has(_, key) {
      return key in get();
    },
    ownKeys() {
      return Reflect.ownKeys(get());
    },
    getOwnPropertyDescriptor(_, key) {
      const target = get();
      if (key in target) {
        return { enumerable: true, configurable: true, value: target[key as string] };
      }
      return undefined;
    },
  });
}

function RouteLayer(props: { state: () => ShellState; index: number }): JSX.Element {
  const layer = createMemo(
    () => {
      const list = props.state().layers;
      const current = list[props.index];
      if (!current) return undefined;
      return { current, hasChild: props.index + 1 < list.length };
    },
    { equals: (a, b) => a?.current.key === b?.current.key && a?.current.component === b?.current.component && a?.hasChild === b?.hasChild },
  );
  return createMemo(() => {
    const entry = layer();
    if (!entry) return null;
    const Comp = entry.current.component;
    if (entry.hasChild) {
      return (
        <Comp {...props.state().props}>
          <RouteLayer state={props.state} index={props.index + 1} />
        </Comp>
      );
    }
    const leaf = liveProps(() => (entry.current.leafProps ? entry.current.leafProps(props.state().props) : props.state().props));
    return <Comp {...leaf} />;
  }) as unknown as JSX.Element;
}

export function RouteShell(props: { state: () => ShellState }) {
  const routeAccessor = () => {
    const current = props.state().props;
    return {
      pathname: typeof current.pathname === "string" ? current.pathname : "",
      params: (current.params as Record<string, unknown>) ?? {},
      searchParams: (current.searchParams as Record<string, unknown>) ?? {},
    };
  };
  return (
    <RouteProvider route={routeAccessor}>
      <RouteLayer state={props.state} index={0} />
    </RouteProvider>
  );
}

export function usePathname(): string {
  return useContext(route)().pathname;
}

export function useParams(): Record<string, unknown> {
  return useContext(route)().params;
}

export function useSearchParams(): URLSearchParams {
  const { searchParams } = useContext(route)();
  const values = new URLSearchParams();
  for (const [key, value] of Object.entries(searchParams)) {
    if (Array.isArray(value)) {
      for (const item of value) {
        values.append(key, String(item));
      }
      continue;
    }
    values.append(key, String(value));
  }
  return values;
}

export function useRouter() {
  return {
    push: (href: string) => navigate(href),
    replace: (href: string) => replace(href),
    refresh: () => refresh(),
    back: () => history.back(),
    forward: () => history.forward(),
  };
}

export function Link(props: { href: string; children?: JSX.Element } & Record<string, unknown>) {
  return <a {...props} />;
}

export function Form(props: {
  action?: string;
  method?: string;
  replace?: boolean;
  onSuccess?: (response: Response) => void;
  onError?: (error: unknown) => void;
  onSubmit?: (event: SubmitEvent) => void;
  children?: JSX.Element;
} & Record<string, unknown>) {
  const handleSubmit = (event: SubmitEvent) => {
    props.onSubmit?.(event);
    if (event.defaultPrevented) return;
    event.preventDefault();
    void submit(event.currentTarget as HTMLFormElement, {
      action: props.action,
      method: props.method,
      replace: props.replace,
      onSuccess: props.onSuccess,
      onError: props.onError,
    });
  };
  return (
    <form
      action={props.action}
      method={props.method ?? "post"}
      onSubmit={handleSubmit}
      class={props.class as string | undefined}
      id={props.id as string | undefined}
    >
      {props.children}
    </form>
  );
}
"#;
