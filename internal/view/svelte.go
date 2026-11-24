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
	return "import { mount } from 'svelte';\nimport Page from " + source + ";\nconst root=document.getElementById('app'); if(!root) throw new Error('missing #app'); mount(Page, { target: root, props: {} });\n"
}

func (Svelte) HydrateEntry(source string) string {
	return "import { hydrate } from 'svelte';\nimport Page from " + source + ";\nconst node=document.getElementById('__BIFROST_PROPS__'); const props=node?.textContent ? JSON.parse(node.textContent) : {}; const root=document.getElementById('app'); if(!root) throw new Error('missing #app'); hydrate(Page, { target: root, props });\n"
}

func (Svelte) ServerEntry(source string) string {
	return "import { render as renderComponent } from 'svelte/server';\nimport Page from " + source + ";\nexport async function render(props) { const result = await renderComponent(Page, { props }); const html = result?.body ?? ''; const head = result?.head ?? ''; const bytes = new TextEncoder().encode(html); const body = new ReadableStream({ start(controller) { controller.enqueue(bytes); controller.close(); } }); return { head, body }; }\n"
}

func (Svelte) NavigationRuntime() string {
	return `import { flushSync, hydrate, mount, unmount } from "svelte";

const runtime = {
  hydrate(app, view, props) {
    let component = hydrate(view.default, { target: app, props });
    return {
      render(tree) {
        unmount(component);
        app.replaceChildren();
        flushSync(() => {});
        component = mount(tree.component, { target: app, props: tree.props });
      },
      pending(tree) {
        this.render(tree);
      },
    };
  },
  page(view, props) {
    return { component: view.default, props };
  },
  render(root, tree) {
    root.render(tree);
  },
  pending(root, view, props) {
    root.pending({ component: view.renderPending, props });
  },
};
`
}

func (Svelte) NavigationAPIFile() string { return "navigation-api.svelte" }

func (Svelte) NavigationAPI() string {
	return `<script module>
  import { getContext, setContext } from "svelte";

  const routeKey = Symbol.for("bifrost.route");

  let router;

  export function setRouter(value) {
    router = value;
  }

  export async function navigate(href) {
    if (!router) throw new Error("Bifrost navigation requires a mounted App Router app");
    await router.navigate(href);
  }

  export async function replace(href) {
    if (!router) throw new Error("Bifrost navigation requires a mounted App Router app");
    await router.replace(href);
  }

  export async function refresh() {
    if (!router) throw new Error("Bifrost navigation requires a mounted App Router app");
    await router.refresh();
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

  setContext(routeKey, { pathname, params, searchParams });
</script>

{@render children?.()}
`
}

func (Svelte) MetadataModule() string {
	return `type Dict = Record<string, unknown>;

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
	main, err := svelteView(spec, false)
	if err != nil {
		return ViewOutput{}, err
	}
	output := ViewOutput{Main: main}
	if spec.Loading != nil {
		pending, err := svelteView(spec, true)
		if err != nil {
			return ViewOutput{}, err
		}
		output.Pending = pending
	}
	return output, nil
}

func svelteView(spec Spec, pending bool) (string, error) {
	var script strings.Builder
	script.WriteString("<script>\n")
	if !pending && len(spec.Metadata) > 0 {
		script.WriteString("  import { renderMetadata } from './" + Svelte{}.Names().Metadata + "';\n")
		for _, source := range spec.Metadata {
			fmt.Fprintf(&script, "  import { %s as %s } from %s;\n", source.Name, source.As, strconv.Quote(source.Path))
		}
	}
	if !pending {
		script.WriteString("  import RoutePage from " + strconv.Quote(spec.Page.Path) + ";\n")
	} else {
		script.WriteString("  import RouteLoading from " + strconv.Quote(spec.Loading.Path) + ";\n")
	}
	for _, wrapper := range spec.Wrappers {
		script.WriteString("  import " + wrapper.As + " from " + strconv.Quote(wrapper.Path) + ";\n")
	}
	if !pending {
		for _, errorView := range spec.Errors {
			script.WriteString("  import " + errorView.As + " from " + strconv.Quote(errorView.Path) + ";\n")
		}
		if spec.NotFound != nil {
			script.WriteString("  import NotFound from " + strconv.Quote(spec.NotFound.Path) + ";\n")
		}
	}
	script.WriteString("  import RouteProvider, { refresh } from 'virtual:bifrost/navigation';\n")
	if !pending && len(spec.Errors) > 0 {
		script.WriteString("  const reset = () => void refresh();\n")
	}
	script.WriteString("  let props = $props();\n")
	if !pending && len(spec.Metadata) > 0 {
		script.WriteString("  const head = renderMetadata([" + metadataValues(spec.Metadata) + "]);\n")
	}
	script.WriteString("</script>\n\n")

	var markup strings.Builder
	if !pending && len(spec.Metadata) > 0 {
		markup.WriteString("<svelte:head>{@html head}</svelte:head>\n")
	}
	body := "<RoutePage {...props} />"
	switch {
	case pending:
		body = "<RouteLoading />"
	case spec.NotFoundPage:
		body = "<RoutePage />"
	}
	if !pending {
		for index := range spec.Errors {
			body = "{#if props.__bifrostError && props.__bifrostErrorLevel === " + strconv.Itoa(index) + "}<" + spec.Errors[index].As + " error={new Error(String(props.__bifrostError))} reset={reset} />{:else}" + body + "{/if}"
		}
		if spec.NotFound != nil {
			body = "{#if props.__bifrostNotFound}<NotFound />{:else}" + body + "{/if}"
		}
	}
	if len(spec.Wrappers) > 0 {
		nested := body
		for index := len(spec.Wrappers) - 1; index >= 0; index-- {
			wrapper := spec.Wrappers[index]
			markup.WriteString("{#snippet wrapper" + strconv.Itoa(index) + "()}" + nested + "{/snippet}\n")
			nested = "<" + wrapper.As + " params={props.params}>{@render wrapper" + strconv.Itoa(index) + "()}</" + wrapper.As + ">"
		}
		body = nested
	}
	body = "<RouteProvider pathname={props.pathname} params={props.params} searchParams={props.searchParams}>" + body + "</RouteProvider>"
	markup.WriteString(body + "\n")
	return script.String() + markup.String(), nil
}
