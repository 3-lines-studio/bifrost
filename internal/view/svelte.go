package view

import (
	"errors"
	"fmt"
	"strconv"
	"strings"
)

type Svelte struct{}

func (Svelte) Name() string { return "svelte" }

func (Svelte) Extension() string { return ".svelte" }

func (Svelte) DefaultExports() bool { return true }

func (Svelte) ViewExtensions() []string { return []string{".svelte", ".ts"} }

func (Svelte) Names() Names {
	return Names{
		Page:     "page.svelte",
		Layout:   "layout.svelte",
		Template: "template.svelte",
		Error:    "error.svelte",
		NotFound: "not-found.svelte",
		Loading:  "loading.svelte",
		Metadata: "metadata.ts",
	}
}

func (Svelte) Preamble(string) string { return "" }

func (Svelte) HydrationScript() string { return "" }

func (Svelte) EntryFiles(id string) (string, string) {
	return id + "-client.ts", id + "-server.ts"
}

func (Svelte) MountEntry(source string) string {
	return "import { mount } from 'svelte';\nimport * as M from " + source + ";\nconst root=document.getElementById('app'); if(!root) throw new Error('missing #app'); if(typeof Reflect.get(M,'layers')==='function'){const props={pathname:location.pathname,params:{},searchParams:{}};mount(Reflect.get(M,'Shell'),{target:root,props:{state:{layers:Reflect.get(M,'layers')(props,location.pathname),props}}});}else{mount(M.default,{target:root,props:{}});}\n"
}

func (Svelte) HydrateEntry(source string) string {
	return "import { hydrate } from 'svelte';\nimport * as M from " + source + ";\nconst node=document.getElementById('__BIFROST_PROPS__'); const props=node?.textContent ? JSON.parse(node.textContent) : {}; const root=document.getElementById('app'); if(!root) throw new Error('missing #app'); if(typeof Reflect.get(M,'layers')==='function'){hydrate(Reflect.get(M,'Shell'),{target:root,props:{state:{layers:Reflect.get(M,'layers')(props,props.pathname),props}}});}else{hydrate(M.default,{target:root,props});}\n"
}

func (Svelte) ServerEntry(source string) string {
	return "import { render as renderComponent } from 'svelte/server';\nimport * as M from " + source + ";\nexport async function render(props, _signal, options) { const renderHead = Reflect.get(M, 'renderHead'); const metaHead = typeof renderHead === 'function' ? await renderHead(props) : ''; if (options?.headOnly) { const body = new ReadableStream({ start(controller) { controller.close(); } }); return { head: metaHead, body }; } const layers = Reflect.get(M, 'layers'); const result = typeof layers === 'function' ? await renderComponent(Reflect.get(M, 'Shell'), { props: { state: { layers: layers(props, props.pathname), props } } }) : await renderComponent(M.default, { props }); const html = result?.body ?? ''; const svelteHead = result?.head ?? ''; const head = svelteHead ? metaHead + '<meta name=\"bifrost-svelte-head\">' + svelteHead : metaHead; const bytes = new TextEncoder().encode(html); const body = new ReadableStream({ start(controller) { controller.enqueue(bytes); controller.close(); } }); return { head, body }; }\n"
}

func (Svelte) NavigationRuntime() string {
	return `import { flushSync, hydrate } from "svelte";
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
`
}

func (Svelte) NavigationAPIFile() string { return "navigation-api.svelte" }

func (Svelte) NavigationAPI() string {
	return `<script module>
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
`
}

func (s Svelte) NavigationFiles() map[string]string {
	return map[string]string{
		s.NavigationAPIFile():     s.NavigationAPI(),
		"navigation-link.svelte":  svelteLinkComponent,
		"navigation-form.svelte":  svelteFormComponent,
		"navigation-layer.svelte": svelteLayerComponent,
		"navigation-shell.svelte": svelteShellComponent,
	}
}

const svelteLinkComponent = `<script>
  let { href, children, ...rest } = $props();
</script>

<a {href} {...rest}>{@render children?.()}</a>
`

const svelteFormComponent = `<script>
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
`

const svelteLayerComponent = `<script>
  import Self from "./navigation-layer.svelte";

  let { layers, index = 0, props } = $props();
  let current = $derived(layers[index]);
</script>

{#if current}
  {#key current.key}
    {#if index + 1 < layers.length}
      {@const Wrapper = current.component}
      <Wrapper params={props.params}>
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
`

const svelteShellComponent = `<script>
  import RouteProvider from "./navigation-api.svelte";
  import Layer from "./navigation-layer.svelte";

  let { state } = $props();
</script>

<RouteProvider pathname={state.props.pathname} params={state.props.params} searchParams={state.props.searchParams}>
  <Layer layers={state.layers} index={0} props={state.props} />
</RouteProvider>
`

func (Svelte) MetadataModule() string {
	return metadataCoreTS + `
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
`
}

func (Svelte) Toolchain(dir string) (Toolchain, error) {
	version := PackageVersion(dir, "svelte")
	if version == "" {
		return Toolchain{}, errors.New("bifrost: svelte must be installed")
	}
	return Toolchain{Name: "svelte", Version: version}, nil
}

func (Svelte) SupportedVersion(version string) bool {
	return supportedMajor(version, "5")
}

func (Svelte) ViewModule(spec Spec) (ViewOutput, error) {
	var out strings.Builder
	out.WriteString("import { RouteShell")
	if len(spec.Errors) > 0 {
		out.WriteString(", refresh")
	}
	out.WriteString(" } from 'virtual:bifrost/navigation';\n")
	if len(spec.Metadata) > 0 {
		out.WriteString("import { renderMetadata } from './" + Svelte{}.Names().Metadata + "';\n")
		for _, source := range spec.Metadata {
			fmt.Fprintf(&out, "import { %s as %s } from %s;\n", source.Name, source.As, strconv.Quote(source.Path))
		}
	}
	out.WriteString("import RoutePage from " + strconv.Quote(spec.Page.Path) + ";\n")
	for _, wrapper := range spec.Wrappers {
		out.WriteString("import " + wrapper.As + " from " + strconv.Quote(wrapper.Path) + ";\n")
	}
	for _, errorView := range spec.Errors {
		out.WriteString("import " + errorView.As + " from " + strconv.Quote(errorView.Path) + ";\n")
	}
	if spec.NotFound != nil {
		out.WriteString("import NotFound from " + strconv.Quote(spec.NotFound.Path) + ";\n")
	}
	if spec.Loading != nil {
		out.WriteString("import RouteLoading from " + strconv.Quote(spec.Loading.Path) + ";\n")
	}
	out.WriteString("export const Shell = RouteShell;\n")
	if len(spec.Metadata) > 0 {
		if spec.MetadataUsesProps {
			out.WriteString("export async function renderHead(props: Record<string, unknown>) {\n  return renderMetadata([" + metadataValues(spec.Metadata) + "]);\n}\n")
		} else {
			out.WriteString("export function renderHead() {\n  return renderMetadata([" + metadataValues(spec.Metadata) + "]);\n}\n")
		}
	}
	wrappersCode := buildWrapperLayers(spec.Wrappers)
	leafCode := buildLeafLayer(spec, false)
	out.WriteString("export function layers(props: Record<string, unknown>, pageKey?: string) {\n")
	out.WriteString("  const key = pageKey ?? String(props.pathname ?? '');\n")
	out.WriteString("  const list: Array<{ key: string; component: any; leafProps?: (p: Record<string, unknown>) => Record<string, unknown> }> = [\n")
	out.WriteString(wrappersCode)
	out.WriteString("  ];\n")
	out.WriteString(leafCode)
	out.WriteString("  return list;\n}\n")
	if spec.Loading != nil {
		out.WriteString("export function renderPending(props: Record<string, unknown>, pageKey?: string) {\n")
		out.WriteString("  const key = pageKey ?? String(props.pathname ?? '');\n")
		out.WriteString("  return [\n")
		out.WriteString(wrappersCode)
		out.WriteString("    { key: 'loading:' + key, component: RouteLoading, leafProps: () => ({}) },\n")
		out.WriteString("  ];\n}\n")
	}
	return ViewOutput{Main: out.String(), Ext: ".ts"}, nil
}
