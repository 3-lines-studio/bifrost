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
	return "import { generateHydrationScript, renderToStream, renderToString } from '@solidjs/web';\nimport * as M from " + source + ";\nexport async function render(props, signal) { let renderError; const onError = error => { renderError = error instanceof Error ? error : new Error(String(error)); }; const renderHead = Reflect.get(M, 'renderHead'); const Head = Reflect.get(M, 'Head'); const headFn = typeof renderHead === 'function' ? await renderHead(props) : typeof Head === 'function' ? () => Head(props) : null; const head = generateHydrationScript() + (headFn ? renderToString(typeof headFn === 'function' ? headFn : () => headFn) : ''); const source = renderToStream(() => M.Page(props), { signal, onError }); const reader = source.readable.getReader(); const body = new ReadableStream({ async pull(controller) { try { const result = await reader.read(); if (renderError) throw renderError; if (result.done) controller.close(); else controller.enqueue(result.value); } catch (error) { controller.error(error); } }, cancel(reason) { return reader.cancel(reason); } }); return { head, body }; }\n"
}

func (Solid) NavigationRuntime() string {
	return `import { hydrate, render } from "@solidjs/web";

const runtime = {
  hydrate(app, view, props, pathname, onError) {
    let dispose = hydrate(() => view.renderPage(props, pathname), app, { onError });
    const swap = tree => {
      dispose();
      app.replaceChildren();
      dispose = render(() => tree, app);
    };
    return { render: swap, pending: swap };
  },
  page(view, props, pathname) {
    return view.renderPage(props, pathname);
  },
  render(root, tree) {
    root.render(tree);
  },
  pending(root, view, props, pathname) {
    root.pending(view.renderPending(props, pathname));
  },
};
`
}

func (Solid) NavigationAPIFile() string { return "navigation-api.tsx" }

func (Solid) NavigationAPI() string {
	return `import { createContext, useContext } from "solid-js";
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

const route = createContext<Route>({ pathname: "", params: {}, searchParams: {} });
const Route = route;

let router: Router | undefined;

export function setRouter(value: Router) {
  router = value;
}

export async function navigate(href: string): Promise<void> {
  if (!router) {
    throw new Error("Bifrost navigation requires a mounted App Router app");
  }
  await router.navigate(href);
}

export async function replace(href: string): Promise<void> {
  if (!router) {
    throw new Error("Bifrost navigation requires a mounted App Router app");
  }
  await router.replace(href);
}

export async function refresh(): Promise<void> {
  if (!router) {
    throw new Error("Bifrost navigation requires a mounted App Router app");
  }
  await router.refresh();
}

export function RouteProvider(props: {
  pathname?: string;
  params?: Record<string, unknown>;
  searchParams?: Record<string, unknown>;
  children?: JSX.Element;
}) {
  return (
    <Route value={{ pathname: props.pathname ?? "", params: props.params ?? {}, searchParams: props.searchParams ?? {} }}>
      {props.children}
    </Route>
  );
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

export function Link(props: { href: string; children?: JSX.Element } & Record<string, unknown>) {
  return <a {...props} />;
}
`
}

func (Solid) MetadataModule() string {
	return `import type { JSX } from 'solid-js';

type Dict = Record<string, unknown>;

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
		imports.WriteString("import { refresh } from 'virtual:bifrost/navigation';\n")
	}

	body := "<RoutePage {...props} />"
	if spec.NotFoundPage {
		body = "<RoutePage />"
	}
	for index := range spec.Errors {
		body = fmt.Sprintf("props.__bifrostError && props.__bifrostErrorLevel === %d ? <ErrorPage%d error={new Error(String(props.__bifrostError))} reset={() => void refresh()} /> : %s", index, index, body)
	}
	if spec.NotFound != nil {
		body = "props.__bifrostNotFound ? <NotFound /> : " + body
	}
	wrap := func(content string) string {
		wrapped := "{" + content + "}"
		for index := len(spec.Wrappers) - 1; index >= 0; index-- {
			wrapper := spec.Wrappers[index]
			wrapped = fmt.Sprintf("<%s params={props.params}>%s</%s>", wrapper.As, wrapped, wrapper.As)
		}
		return "<RouteProvider pathname={props.pathname} params={props.params} searchParams={props.searchParams}>" + wrapped + "</RouteProvider>"
	}
	head := ""
	switch {
	case spec.MetadataUsesProps:
		head = "export async function renderHead(props: Record<string, unknown>) {\n  const values = [" + metadataValues(spec.Metadata) + "];\n  return () => <RouteMetadata values={values} />;\n}\n"
	case len(spec.Metadata) > 0:
		head = "export function Head(props: Record<string, unknown>) {\n  return <RouteMetadata values={[" + metadataValues(spec.Metadata) + "]} />;\n}\n"
	case !spec.NotFoundPage:
		head = "export * from " + strconv.Quote(spec.Page.Path) + ";\n"
	}
	source := imports.String() + head + "export function renderPage(props: Record<string, unknown>, pageKey?: string) {\n  return " + wrap(body) + ";\n}\nexport function Page(props: Record<string, unknown>) {\n  return renderPage(props);\n}\n"
	if spec.Loading != nil {
		source += "export function renderPending(props: Record<string, unknown>, pageKey?: string) {\n  return " + wrap("<RouteLoading />") + ";\n}\n"
	}
	return ViewOutput{Main: source}, nil
}
