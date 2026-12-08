package view

import (
	"errors"
	"fmt"
	"strconv"
	"strings"
)

type Solid struct{}

func (Solid) Name() string { return "solid" }

func (Solid) Extension() string { return ".tsx" }

func (Solid) DefaultExports() bool { return false }

func (Solid) ViewExtensions() []string { return []string{".tsx", ".jsx", ".ts", ".js"} }

func (Solid) Names() Names {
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

func (Solid) Preamble(string) string { return "" }

func (Solid) HydrationScript() string { return "" }

func (Solid) EntryFiles(id string) (string, string) {
	return id + "-client.tsx", id + "-server.tsx"
}

func (Solid) MountEntry(source string) string {
	return "import { render } from '@solidjs/web';\nimport { Page } from " + source + ";\nconst root=document.getElementById('app'); if(!root) throw new Error('missing #app'); render(() => Page({}), root);\n"
}

func (Solid) HydrateEntry(source string) string {
	return "import { hydrate } from '@solidjs/web';\nimport { Page } from " + source + ";\nconst node=document.getElementById('__BIFROST_PROPS__'); const props=node?.textContent ? JSON.parse(node.textContent) : {}; const root=document.getElementById('app'); if(!root) throw new Error('missing #app'); hydrate(() => Page(props), root);\n"
}

func (Solid) ServerEntry(source string) string {
	return "import { generateHydrationScript, renderToStream, renderToString } from '@solidjs/web';\nimport * as M from " + source + ";\nexport async function render(props, signal, options) { let renderError; const onError = error => { renderError = error instanceof Error ? error : new Error(String(error)); }; const renderHead = Reflect.get(M, 'renderHead'); const Head = Reflect.get(M, 'Head'); const headFn = typeof renderHead === 'function' ? await renderHead(props) : typeof Head === 'function' ? () => Head(props) : null; const renderedHead = headFn ? renderToString(typeof headFn === 'function' ? headFn : () => headFn) : ''; if (options?.headOnly) { const body = new ReadableStream({ start(controller) { controller.close(); } }); return { head: renderedHead, body }; } const head = generateHydrationScript() + renderedHead; const source = renderToStream(() => M.Page(props), { signal, onError }); const reader = source.readable.getReader(); const body = new ReadableStream({ async pull(controller) { try { const result = await reader.read(); if (renderError) throw renderError; if (result.done) controller.close(); else controller.enqueue(result.value); } catch (error) { controller.error(error); } }, cancel(reason) { return reader.cancel(reason); } }); return { head, body }; }\n"
}

func (Solid) NavigationRuntime() string {
	return `import { createSignal } from "solid-js";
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
`
}

func (Solid) NavigationAPIFile() string { return "navigation-api.tsx" }

func (Solid) NavigationAPI() string {
	return `import { createContext, createMemo, useContext } from "solid-js";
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

` + submitHelperTS + `
export function RouteProvider(props: {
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
        <Comp params={props.state().props.params}>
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
`
}

func (s Solid) NavigationFiles() map[string]string {
	return map[string]string{s.NavigationAPIFile(): s.NavigationAPI()}
}

func (Solid) MetadataModule() string {
	return `import type { JSX } from 'solid-js';

` + metadataCoreTS + `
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
`
}

func (Solid) Toolchain(dir string) (Toolchain, error) {
	version := PackageVersion(dir, "solid-js")
	web := PackageVersion(dir, "@solidjs/web")
	if version == "" || web == "" {
		return Toolchain{}, errors.New("bifrost: solid-js and @solidjs/web must be installed")
	}
	return Toolchain{Name: "solid", Version: version}, nil
}

func (Solid) SupportedVersion(version string) bool {
	return supportedMajor(version, "2")
}

func (Solid) ViewModule(spec Spec) (ViewOutput, error) {
	var imports strings.Builder
	imports.WriteString("import { RouteShell } from 'virtual:bifrost/navigation';\n")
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
		imports.WriteString("import { refresh } from 'virtual:bifrost/navigation';\n")
	}

	wrappersCode := buildWrapperLayers(spec.Wrappers)
	leafCode := buildLeafLayer(spec, false)

	head := ""
	switch {
	case spec.MetadataUsesProps:
		head = "export async function renderHead(props: Record<string, unknown>) {\n  const values = [" + metadataValues(spec.Metadata) + "];\n  return () => <RouteMetadata values={values} />;\n}\n"
	case len(spec.Metadata) > 0:
		head = "export function Head(props: Record<string, unknown>) {\n  return <RouteMetadata values={[" + metadataValues(spec.Metadata) + "]} />;\n}\n"
	case !spec.NotFoundPage:
		head = "export * from " + strconv.Quote(spec.Page.Path) + ";\n"
	}

	var body strings.Builder
	body.WriteString(imports.String())
	body.WriteString(head)
	body.WriteString("export function layers(props: Record<string, unknown>, pageKey?: string) {\n")
	body.WriteString("  const key = pageKey ?? String(props.pathname ?? '');\n")
	body.WriteString("  const list = [\n")
	body.WriteString(wrappersCode)
	body.WriteString("  ];\n")
	body.WriteString(leafCode)
	body.WriteString("  return list;\n}\n")
	if spec.Loading != nil {
		body.WriteString("export function renderPending(props: Record<string, unknown>, pageKey?: string) {\n")
		body.WriteString("  const key = pageKey ?? String(props.pathname ?? '');\n")
		body.WriteString("  return [\n")
		body.WriteString(wrappersCode)
		body.WriteString("    { key: 'loading:' + key, component: RouteLoading, leafProps: () => ({}) },\n")
		body.WriteString("  ];\n}\n")
	}
	body.WriteString("export function renderPage(props: Record<string, unknown>, pageKey?: string) {\n")
	body.WriteString("  const current = { layers: layers(props, pageKey), props };\n")
	body.WriteString("  return <RouteShell state={() => current} />;\n}\n")
	body.WriteString("export function Page(props: Record<string, unknown>) {\n")
	body.WriteString("  return renderPage(props);\n}\n")
	return ViewOutput{Main: body.String()}, nil
}

func buildWrapperLayers(wrappers []Wrapper) string {
	var out strings.Builder
	for _, wrapper := range wrappers {
		keyExpr := strconv.Quote(wrapper.Key)
		if wrapper.Template {
			keyExpr = strconv.Quote(wrapper.Key+":") + " + key"
		}
		fmt.Fprintf(&out, "    { key: %s, component: %s },\n", keyExpr, wrapper.As)
	}
	return out.String()
}

func buildLeafLayer(spec Spec, _ bool) string {
	var out strings.Builder
	if spec.NotFound != nil {
		out.WriteString("  if (props.__bifrostNotFound) {\n")
		out.WriteString("    list.push({ key: 'not-found:' + key, component: NotFound, leafProps: () => ({}) });\n")
		out.WriteString("    return list;\n  }\n")
	}
	for index := range spec.Errors {
		fmt.Fprintf(&out, "  if (props.__bifrostError && props.__bifrostErrorLevel === %d) {\n", index)
		fmt.Fprintf(&out, "    list.push({ key: 'error-%d:' + key, component: ErrorPage%d, leafProps: p => ({ error: new Error(String(p.__bifrostError)), reset: () => void refresh() }) });\n", index, index)
		out.WriteString("    return list;\n  }\n")
	}
	if spec.NotFoundPage {
		out.WriteString("  list.push({ key: 'not-found-page:' + key, component: RoutePage, leafProps: () => ({}) });\n")
	} else {
		out.WriteString("  list.push({ key: 'page:' + key, component: RoutePage });\n")
	}
	return out.String()
}
