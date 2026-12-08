package view

import (
	"errors"
	"fmt"
	"strconv"
	"strings"
)

type React struct{}

func (React) Name() string { return "react" }

func (React) Extension() string { return ".tsx" }

func (React) DefaultExports() bool { return false }

func (React) ViewExtensions() []string { return []string{".tsx", ".jsx", ".ts", ".js"} }

func (React) Names() Names {
	return Names{
		Page:     "page.tsx",
		Layout:   "layout.tsx",
		Template: "template.tsx",
		Error:    "error.tsx",
		NotFound: "not-found.tsx",
		Loading:  "loading.tsx",
		Metadata: "metadata.tsx",
	}
}

func (React) Preamble(devPrefix string) string {
	return `<script type="module">import RefreshRuntime from "` + devPrefix + `@react-refresh";RefreshRuntime.injectIntoGlobalHook(window);window.$RefreshReg$=()=>{};window.$RefreshSig$=()=>type=>type;window.__vite_plugin_react_preamble_installed__=true;</script>`
}

func (React) HydrationScript() string { return "" }

func (React) EntryFiles(id string) (string, string) {
	return id + "-client.tsx", id + "-server.tsx"
}

func (React) MountEntry(source string) string {
	return "import React from 'react';\nimport { createRoot } from 'react-dom/client';\nimport { Page } from " + source + ";\nconst root=document.getElementById('app'); if(!root) throw new Error('missing #app'); createRoot(root).render(React.createElement(Page, {}));\n"
}

func (React) HydrateEntry(source string) string {
	return "import React from 'react';\nimport { hydrateRoot } from 'react-dom/client';\nimport { Page } from " + source + ";\nconst node=document.getElementById('__BIFROST_PROPS__'); const props=node?.textContent ? JSON.parse(node.textContent) : {}; const root=document.getElementById('app'); if(!root) throw new Error('missing #app'); hydrateRoot(root, React.createElement(Page, props));\n"
}

func (React) ServerEntry(source string) string {
	return "import React from 'react';\nimport { renderToReadableStream, renderToString } from 'react-dom/server';\nimport * as M from " + source + ";\nexport async function render(props, signal, options) { let renderError; const renderHead = Reflect.get(M, 'renderHead'); const Head = Reflect.get(M, 'Head'); const headElement = typeof renderHead === 'function' ? await renderHead(props) : typeof Head === 'function' ? React.createElement(Head, props) : null; const head = headElement ? renderToString(headElement) : ''; if (options?.headOnly) { const body = new ReadableStream({ start(controller) { controller.close(); } }); return { head, body }; } const source = await renderToReadableStream(React.createElement(M.Page, props), { signal, onError(error) { renderError = error instanceof Error ? error : new Error(String(error)); } }); const reader = source.getReader(); const body = new ReadableStream({ async pull(controller) { try { const result = await reader.read(); if (renderError) throw renderError; if (result.done) controller.close(); else controller.enqueue(result.value); } catch (error) { controller.error(error); } }, cancel(reason) { return reader.cancel(reason); } }); return { head, body }; }\n"
}

func (React) NavigationRuntime() string {
	return `import { flushSync } from "react-dom";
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
`
}

func (React) NavigationAPI() string {
	return `import { Component, createContext, createElement, useContext } from "react";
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

` + submitHelperTS + `
export function RouteProvider({ pathname = "", params = {}, searchParams = {}, children }: {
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
`
}

func (React) NavigationAPIFile() string { return "navigation-api.ts" }

func (r React) NavigationFiles() map[string]string {
	return map[string]string{r.NavigationAPIFile(): r.NavigationAPI()}
}

func (React) MetadataModule() string {
	return `import type { ReactNode } from 'react';

` + metadataCoreTS + `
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
`
}

func (React) Toolchain(dir string) (Toolchain, error) {
	version := PackageVersion(dir, "react")
	dom := PackageVersion(dir, "react-dom")
	if version == "" || dom == "" {
		return Toolchain{}, errors.New("bifrost: react and react-dom must be installed")
	}
	if majorMinor(version) != majorMinor(dom) {
		return Toolchain{}, fmt.Errorf("bifrost: React %s and React DOM %s must use the same major.minor version", version, dom)
	}
	return Toolchain{Name: "react", Version: version}, nil
}

func majorMinor(version string) string {
	parts := strings.Split(strings.TrimSpace(version), ".")
	if len(parts) < 2 {
		return ""
	}
	return parts[0] + "." + parts[1]
}

func (React) SupportedVersion(version string) bool {
	return supportedMajor(version, "19")
}

func (React) ViewModule(spec Spec) (ViewOutput, error) {
	var imports strings.Builder
	imports.WriteString("import { Fragment } from 'react';\n")
	imports.WriteString("import { RouteProvider } from 'virtual:bifrost/navigation';\n")
	for _, source := range spec.Metadata {
		name := "metadata"
		if source.Generate {
			name = "generateMetadata"
		}
		fmt.Fprintf(&imports, "import { %s as %s } from %s;\n", name, source.As, strconv.Quote(source.Path))
	}
	if len(spec.Metadata) > 0 {
		imports.WriteString("import { Metadata as RouteMetadata } from './metadata.tsx';\n")
	}
	if err := writeImport(&imports, spec.Page); err != nil {
		return ViewOutput{}, err
	}
	for _, wrapper := range spec.Wrappers {
		if err := writeImport(&imports, wrapper.Import); err != nil {
			return ViewOutput{}, err
		}
	}
	for _, errorView := range spec.Errors {
		if err := writeImport(&imports, errorView); err != nil {
			return ViewOutput{}, err
		}
	}
	if spec.NotFound != nil {
		if err := writeImport(&imports, *spec.NotFound); err != nil {
			return ViewOutput{}, err
		}
	}
	if spec.Loading != nil {
		if err := writeImport(&imports, *spec.Loading); err != nil {
			return ViewOutput{}, err
		}
	}
	if len(spec.Errors) > 0 {
		imports.WriteString("import { RouteErrorBoundary, refresh } from 'virtual:bifrost/navigation';\n")
	}

	body := "<RoutePage {...props} />"
	if spec.NotFoundPage {
		body = "<RoutePage />"
	}
	if len(spec.Errors) > 0 && !spec.NotFoundPage {
		deepest := len(spec.Errors) - 1
		body = fmt.Sprintf("<RouteErrorBoundary resetKey={pageKey} fallback={(error, reset) => <ErrorPage%d error={error} reset={reset} />}>%s</RouteErrorBoundary>", deepest, body)
	}
	for index := range spec.Errors {
		body = fmt.Sprintf("props.__bifrostError && props.__bifrostErrorLevel === %d ? <ErrorPage%d error={new Error(String(props.__bifrostError))} reset={() => void refresh()} /> : %s", index, index, body)
	}
	if spec.NotFound != nil {
		body = "props.__bifrostNotFound ? <NotFound /> : " + body
	}
	wrap := func(content string) string {
		wrapped := "<Fragment key={pageKey}>{" + content + "}</Fragment>"
		for index := len(spec.Wrappers) - 1; index >= 0; index-- {
			wrapper := spec.Wrappers[index]
			key := strconv.Quote(wrapper.Key)
			if wrapper.Template {
				key = "pageKey"
			}
			wrapped = fmt.Sprintf("<%s key={%s} params={props.params}>%s</%s>", wrapper.As, key, wrapped, wrapper.As)
		}
		return "<RouteProvider pathname={props.pathname} params={props.params} searchParams={props.searchParams}>" + wrapped + "</RouteProvider>"
	}
	head := ""
	switch {
	case spec.MetadataUsesProps:
		head = "export async function renderHead(props: Record<string, unknown>) {\n  return <RouteMetadata values={[" + metadataValues(spec.Metadata) + "]} />;\n}\n"
	case len(spec.Metadata) > 0:
		head = "export function Head() {\n  return <RouteMetadata values={[" + metadataValues(spec.Metadata) + "]} />;\n}\n"
	case !spec.NotFoundPage:
		head = "export * from " + strconv.Quote(spec.Page.Path) + ";\n"
	}
	source := imports.String() + head + "export function renderPage(props: Record<string, unknown>, pageKey?: string) {\n  \"use no memo\";\n  return " + wrap(body) + ";\n}\nexport function Page(props: Record<string, unknown>) {\n  return renderPage(props);\n}\n"
	if spec.Loading != nil {
		source += "export function renderPending(props: Record<string, unknown>, pageKey?: string) {\n  \"use no memo\";\n  return " + wrap("<RouteLoading />") + ";\n}\n"
	}
	return ViewOutput{Main: source}, nil
}

func writeImport(imports *strings.Builder, item Import) error {
	if item.Default {
		fmt.Fprintf(imports, "import %s from %s;\n", item.As, strconv.Quote(item.Path))
		return nil
	}
	fmt.Fprintf(imports, "import { %s as %s } from %s;\n", item.Name, item.As, strconv.Quote(item.Path))
	return nil
}

func metadataValues(sources []Metadata) string {
	values := make([]string, 0, len(sources))
	for _, source := range sources {
		if source.Generate {
			values = append(values, fmt.Sprintf("await %s(props)", source.As))
			continue
		}
		values = append(values, source.As)
	}
	return strings.Join(values, ", ")
}
