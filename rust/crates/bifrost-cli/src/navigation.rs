use crate::builder::{ViewPlan, resolve_source_file};
use crate::view::{Framework, js_quote};
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::Path;

#[derive(Debug, Clone)]
pub struct ClientRoute {
    pub id: String,
    pub regexp: String,
    pub params: Vec<String>,
    pub rank: Vec<u8>,
}

pub fn used_frameworks(plans: &[ViewPlan], fallback: Framework) -> Vec<Framework> {
    let mut seen: BTreeMap<&'static str, Framework> = BTreeMap::new();
    for plan in plans {
        seen.insert(plan.framework.name(), plan.framework);
    }
    if seen.is_empty() {
        return vec![fallback];
    }
    seen.into_values().collect()
}

pub fn navigation_file(fw: Framework, multi: bool) -> String {
    if !multi {
        return "navigation.tsx".to_string();
    }
    if fw == Framework::Svelte {
        "navigation-svelte.ts".to_string()
    } else {
        format!("navigation-{}.tsx", fw.name())
    }
}

pub fn write_navigation(
    source_root: &Path,
    output: &Path,
    plans: &[ViewPlan],
    routes: &[ClientRoute],
    fw: Framework,
) -> Result<(), String> {
    let entries_dir = output.join("entries");
    let frameworks = used_frameworks(plans, fw);
    let multi = frameworks.len() > 1;
    let mut table = String::new();
    for route in routes {
        let params: Vec<String> = route.params.iter().map(|p| js_quote(p)).collect();
        table.push_str(&format!(
            "{{ pattern: new RegExp({}), params: [{}], id: {} }},\n",
            js_quote(&route.regexp),
            params.join(", "),
            js_quote(&route.id)
        ));
    }
    for item in frameworks {
        for (name, content) in item.navigation_files() {
            fs::write(entries_dir.join(name), content)
                .map_err(|e| format!("bifrost: write navigation file {name}: {e}"))?;
        }
        let mut modules = String::new();
        for plan in plans {
            if !plan.navigation || plan.framework != item {
                continue;
            }
            let source = resolve_source_file(source_root, &plan.source)?;
            let slash = path_to_slash(&source);
            modules.push_str(&format!(
                "{}: () => import({}),\n",
                js_quote(&plan.id),
                js_quote(&slash)
            ));
        }
        if modules.is_empty() {
            continue;
        }
        let client = NAVIGATION_CLIENT.replacen(
            "./navigation-api",
            &format!("./{}", item.navigation_api_file()),
            1,
        );
        let source = format!(
            "{}const routes = [\n{table}];\nconst modules = {{\n{modules}}};\n{client}",
            item.navigation_runtime()
        );
        let nav_name = navigation_file(item, multi);
        fs::write(entries_dir.join(&nav_name), source)
            .map_err(|e| format!("bifrost: write {nav_name}: {e}"))?;
    }
    Ok(())
}

pub fn client_routes(
    navigation_views: &HashMap<String, String>,
    route_params: &HashMap<String, Vec<String>>,
) -> Vec<ClientRoute> {
    let mut routes = Vec::with_capacity(navigation_views.len());
    for (pattern, id) in navigation_views {
        let Some((regexp, mut params)) = client_pattern(pattern) else {
            continue;
        };
        if let Some(names) = route_params.get(pattern) {
            params = names.clone();
        }
        routes.push(ClientRoute {
            id: id.clone(),
            regexp,
            params,
            rank: pattern_rank(pattern),
        });
    }
    routes.sort_by(|a, b| a.rank.cmp(&b.rank).then_with(|| a.regexp.cmp(&b.regexp)));
    routes
}

fn client_pattern(pattern: &str) -> Option<(String, Vec<String>)> {
    if !pattern.starts_with('/') {
        return None;
    }
    let mut expression = String::from("^");
    let mut params = Vec::new();
    for (index, segment) in pattern.split('/').enumerate() {
        if index > 0 {
            expression.push('/');
        }
        if segment.is_empty() {
            continue;
        }
        if segment.contains('{') || segment.contains('}') {
            if !segment.starts_with('{') || !segment.ends_with('}') {
                return None;
            }
            let body = &segment[1..segment.len() - 1];
            if body == "$" {
                continue;
            }
            if let Some(name) = body.strip_suffix("...") {
                params.push(name.to_string());
                expression.push_str("(.*)");
                continue;
            }
            if !is_identifier(body) {
                return None;
            }
            params.push(body.to_string());
            expression.push_str("([^/]+)");
            continue;
        }
        expression.push_str(&regex::escape(segment));
    }
    expression.push('$');
    Some((expression, params))
}

fn pattern_rank(pattern: &str) -> Vec<u8> {
    pattern
        .split('/')
        .map(|segment| {
            if !segment.starts_with('{') || !segment.ends_with('}') || segment == "{$}" {
                0
            } else if segment.ends_with("...}") {
                2
            } else {
                1
            }
        })
        .collect()
}

fn is_identifier(value: &str) -> bool {
    if value.is_empty() {
        return false;
    }
    value
        .chars()
        .enumerate()
        .all(|(i, c)| c == '_' || c.is_ascii_alphabetic() || (i > 0 && c.is_ascii_digit()))
}

pub fn path_to_slash(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

const NAVIGATION_CLIENT: &str = r##"import { setRouter } from "./navigation-api";

function decode(value) {
  try {
    return decodeURIComponent(value);
  } catch {
    return value;
  }
}

function matchRoute(pathname) {
  for (const route of routes) {
    const match = route.pattern.exec(pathname);
    if (!match) {
      continue;
    }
    const params = {};
    route.params.forEach((name, index) => {
      params[name] = decode(match[index + 1] || "");
    });
    return { id: route.id, params };
  }
  return undefined;
}

function searchParamsOf(url) {
  const values = {};
  for (const [key, value] of url.searchParams) {
    if (!Object.hasOwn(values, key)) {
      values[key] = value;
      continue;
    }
    if (Array.isArray(values[key])) {
      values[key].push(value);
      continue;
    }
    values[key] = [values[key], value];
  }
  return values;
}

export function start(page) {
  const app = document.getElementById("app");
  const propsNode = document.getElementById("__BIFROST_PROPS__");
  const buildNode = document.querySelector('meta[name="bifrost-build"]');
  const build = buildNode?.content;
  let documentClasses = (buildNode?.dataset.documentClass || "").split(/\s+/).filter(Boolean);
  const headStart = document.querySelector('meta[name="bifrost-head-start"]');
  const headEnd = document.querySelector('meta[name="bifrost-svelte-head"]') || document.querySelector('meta[name="bifrost-head-end"]');
  const props = JSON.parse(propsNode.textContent || "{}");
  let pending;
  let renderedURL = new URL(location.href);
  const root = runtime.hydrate(app, page, props, renderedURL.pathname, error => {
    console.error(error);
    if (pending) {
      location.replace(renderedURL.href);
    }
  });
  let sequence = 0;
  let currentKey = history.state?.__bifrostKey || createKey();
  const positions = new Map();
  history.replaceState({ ...history.state, __bifrostKey: currentKey }, "");
  history.scrollRestoration = "manual";

  function createKey() {
    sequence += 1;
    return performance.timeOrigin + ":" + sequence;
  }

  function saveScroll() {
    positions.set(currentKey, [scrollX, scrollY]);
  }

  function restoreScroll(url, position) {
    if (position) {
      scrollTo(...position);
      return;
    }
    if (url.hash) {
      let id;
      try {
        id = decodeURIComponent(url.hash.slice(1));
      } catch {
        id = url.hash.slice(1);
      }
      const target = document.getElementById(id) || document.getElementsByName(id)[0];
      if (target) {
        target.scrollIntoView();
        return;
      }
    }
    scrollTo(0, 0);
  }

  function sameHeadNode(previous, next, destination) {
    if (!previous.isEqualNode(next)) {
      return false;
    }
    if (previous instanceof Element) {
      for (const name of ["href", "src"]) {
        const value = previous.getAttribute(name);
        if (value !== null && new URL(value, renderedURL).href !== new URL(value, destination).href) {
          return false;
        }
      }
    }
    return true;
  }

  async function transition(url, mode = "push", position) {
    pending?.abort();
    const controller = new AbortController();
    pending = controller;
    saveScroll();
    app.setAttribute("aria-busy", "true");
    let destination = url;
    try {
      for (let node = headStart.nextSibling; node !== headEnd; node = node.nextSibling) {
        if (node instanceof Element && node.matches("base, meta[http-equiv]")) {
          throw new Error("Head requires document navigation");
        }
      }
      if (mode !== "refresh" && url.pathname !== renderedURL.pathname) {
        const matched = matchRoute(url.pathname);
        if (matched && !Object.hasOwn(modules, matched.id)) {
          throw new Error("Cross-framework navigation requires document navigation");
        }
      }
      const responsePromise = fetch(url, {
        headers: { Accept: "application/vnd.bifrost.navigation+json" },
        credentials: "same-origin",
        cache: "no-store",
        signal: controller.signal,
      });
      if (mode !== "refresh" && url.pathname !== renderedURL.pathname) {
        const route = matchRoute(url.pathname);
        const view = route && modules[route.id];
        if (view) {
          const nextPending = await view();
          if (controller.signal.aborted) {
            return;
          }
          if (typeof nextPending.renderPending === "function") {
            runtime.pending(root, nextPending, { params: route.params, pathname: url.pathname, searchParams: searchParamsOf(url) }, url.pathname);
          }
        }
      }
      const response = await responsePromise;
      if (controller.signal.aborted) {
        return;
      }
      if (response.redirected) {
        destination = new URL(response.url);
      }
      if (destination.origin !== location.origin || response.headers.has("Content-Disposition") || response.headers.get("Content-Type")?.split(";")[0] !== "application/vnd.bifrost.navigation+json") {
        throw new Error("Document navigation required");
      }
      const data = await response.json();
      if (data.build !== build || !Object.hasOwn(modules, data.view)) {
        throw new Error("Build changed");
      }
      const next = await modules[data.view]();
      if (controller.signal.aborted) {
        return;
      }
      const head = document.createElement("template");
      head.innerHTML = data.head;
      if (head.content.querySelector('base, meta[http-equiv]')) {
        throw new Error("Head requires document navigation");
      }
      const oldHead = [];
      for (let node = headStart.nextSibling; node !== headEnd; node = node.nextSibling) {
        oldHead.push(node);
      }
      const nextHead = Array.from(head.content.childNodes);
      const oldScripts = oldHead.filter(node => node instanceof Element && node.matches("script"));
      const nextScripts = Array.from(head.content.querySelectorAll("script"));
      for (const script of nextScripts) {
        if (!oldScripts.some(old => sameHeadNode(old, script, destination))) {
          throw new Error("New scripts require document navigation");
        }
      }
      const unusedHead = [...oldHead];
      const updatedHead = nextHead.map(node => {
        const index = unusedHead.findIndex(old => sameHeadNode(old, node, destination));
        if (index === -1) {
          return node;
        }
        return unusedHead.splice(index, 1)[0];
      });
      const preserveView = mode === "refresh" && destination.href === renderedURL.href;
      const scroll = [scrollX, scrollY];
      const tree = runtime.page(next, data.props, destination.pathname);
      if (mode !== "push") {
        currentKey = history.state?.__bifrostKey || createKey();
        history.replaceState({ ...history.state, __bifrostKey: currentKey }, "", destination);
      } else {
        currentKey = createKey();
        history.pushState({ __bifrostKey: currentKey }, "", destination);
      }
      renderedURL = destination;
      for (const node of unusedHead) {
        if (node instanceof Element && node.matches("script")) {
          continue;
        }
        node.remove();
      }
      let cursor = headStart.nextSibling;
      for (const node of updatedHead) {
        if (node === cursor) {
          cursor = cursor.nextSibling;
        } else {
          cursor.before(node);
        }
      }
      document.documentElement.lang = data.document.lang;
      const nextClasses = (data.document.class || "").split(/\s+/).filter(Boolean);
      for (const name of documentClasses) {
        if (!nextClasses.includes(name)) {
          document.documentElement.classList.remove(name);
        }
      }
      for (const name of nextClasses) {
        document.documentElement.classList.add(name);
      }
      documentClasses = nextClasses;
      if (data.document.dir) {
        document.documentElement.dir = data.document.dir;
      } else {
        document.documentElement.removeAttribute("dir");
      }
      propsNode.textContent = JSON.stringify(data.props);
      runtime.render(root, tree);
      if (preserveView) {
        scrollTo(...scroll);
        return;
      }
      const focus = app.querySelector("h1") || app.querySelector("main") || app;
      const tabIndex = focus.getAttribute("tabindex");
      focus.setAttribute("tabindex", "-1");
      focus.focus({ preventScroll: true });
      focus.addEventListener("blur", () => {
        if (tabIndex === null) {
          focus.removeAttribute("tabindex");
        } else {
          focus.setAttribute("tabindex", tabIndex);
        }
      }, { once: true });
      restoreScroll(destination, position);
    } catch {
      if (!controller.signal.aborted) {
        if (mode !== "push") {
          location.replace(destination.href);
        } else {
          location.assign(destination.href);
        }
      }
    } finally {
      if (pending === controller) {
        pending = undefined;
        app.removeAttribute("aria-busy");
      }
    }
  }

  const prefetched = new Set();

  function prefetchLink(target) {
    const link = target instanceof Element ? target.closest("a[href]") : null;
    if (!link || link.hasAttribute("download") || link.hasAttribute("data-bifrost-reload") || link.hasAttribute("data-bifrost-no-prefetch") || link.relList.contains("external")) {
      return;
    }
    let url;
    try {
      url = new URL(link.href);
    } catch {
      return;
    }
    if (url.origin !== location.origin || !["http:", "https:"].includes(url.protocol)) {
      return;
    }
    const route = matchRoute(url.pathname);
    if (!route || prefetched.has(route.id) || !Object.hasOwn(modules, route.id)) {
      return;
    }
    prefetched.add(route.id);
    void modules[route.id]().catch(() => { prefetched.delete(route.id); });
  }

  document.addEventListener("pointerenter", event => prefetchLink(event.target), true);
  document.addEventListener("focusin", event => prefetchLink(event.target), true);

  document.addEventListener("click", event => {
    if (event.defaultPrevented || event.button !== 0 || event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) {
      return;
    }
    const link = event.target instanceof Element ? event.target.closest("a[href]") : null;
    if (!link || link.hasAttribute("download") || link.hasAttribute("data-bifrost-reload") || link.relList.contains("external")) {
      return;
    }
    const target = link.getAttribute("target") || document.querySelector("base[target]")?.getAttribute("target");
    if (target && target.toLowerCase() !== "_self") {
      return;
    }
    const url = new URL(link.href);
    if (url.origin !== location.origin || !["http:", "https:"].includes(url.protocol)) {
      return;
    }
    event.preventDefault();
    navigate(url.href);
  });

  async function navigate(href) {
    const url = new URL(href, location.href);
    if (!["http:", "https:"].includes(url.protocol)) {
      throw new TypeError("Bifrost navigation requires an HTTP or HTTPS URL");
    }
    if (url.origin !== location.origin) {
      pending?.abort();
      location.assign(url.href);
      return;
    }
    if (url.pathname === renderedURL.pathname && url.search === renderedURL.search && (url.hash || url.href.endsWith("#"))) {
      pending?.abort();
      saveScroll();
      if (url.href !== location.href) {
        currentKey = createKey();
        history.pushState({ __bifrostKey: currentKey }, "", url);
      }
      renderedURL = url;
      restoreScroll(url);
      return;
    }
    await transition(url);
  }

  setRouter({
    navigate,
    replace(href) {
      return transition(new URL(href, location.href), "replace");
    },
    refresh() {
      return transition(new URL(location.href), "refresh");
    },
  });

  addEventListener("scroll", saveScroll, { passive: true });
  addEventListener("popstate", () => {
    const url = new URL(location.href);
    const position = positions.get(history.state?.__bifrostKey);
    if (url.pathname === renderedURL.pathname && url.search === renderedURL.search) {
      pending?.abort();
      currentKey = history.state?.__bifrostKey || currentKey;
      renderedURL = url;
      restoreScroll(url, position);
      return;
    }
    transition(url, "traverse", position);
  });
}
"##;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn write_navigation_emits_api_files_even_without_navigation_routes() {
        let dir = std::env::temp_dir().join(format!(
            "bifrost-nav-test-{}",
            std::process::id()
        ));
        let entries = dir.join("entries");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&entries).unwrap();

        let plan = ViewPlan {
            id: "v0".to_string(),
            source: "page.svelte".to_string(),
            mode: "client".to_string(),
            framework: Framework::Svelte,
            client_file: std::path::PathBuf::new(),
            server_file: None,
            navigation: false,
        };
        write_navigation(&dir, &dir, &[plan], &[], Framework::Svelte).unwrap();

        assert!(entries.join("navigation-api.svelte").exists());
        assert!(entries.join("navigation-shell.svelte").exists());
        assert!(!entries.join("navigation.tsx").exists());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn write_navigation_splits_routers_for_mixed_frameworks() {
        let dir = std::env::temp_dir().join(format!(
            "bifrost-nav-mixed-test-{}",
            std::process::id()
        ));
        let entries = dir.join("entries");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&entries).unwrap();
        fs::write(dir.join("home.tsx"), "export default function Page() { return null }\n").unwrap();
        fs::write(dir.join("about.svelte"), "<main>About</main>\n").unwrap();

        let plans = vec![
            ViewPlan {
                id: "v-react".to_string(),
                source: "home.tsx".to_string(),
                mode: "hydrate".to_string(),
                framework: Framework::React,
                client_file: entries.join("v-react-client.tsx"),
                server_file: Some(entries.join("v-react-server.tsx")),
                navigation: true,
            },
            ViewPlan {
                id: "v-svelte".to_string(),
                source: "about.svelte".to_string(),
                mode: "hydrate".to_string(),
                framework: Framework::Svelte,
                client_file: entries.join("v-svelte-client.ts"),
                server_file: Some(entries.join("v-svelte-server.ts")),
                navigation: true,
            },
        ];
        let mut nav_views = HashMap::new();
        nav_views.insert("/{$}".to_string(), "v-react".to_string());
        nav_views.insert("/about".to_string(), "v-svelte".to_string());
        let routes = client_routes(&nav_views, &HashMap::new());

        write_navigation(&dir, &dir, &plans, &routes, Framework::React).unwrap();

        let react_router = fs::read_to_string(entries.join("navigation-react.tsx")).unwrap();
        let svelte_router = fs::read_to_string(entries.join("navigation-svelte.ts")).unwrap();
        assert!(react_router.contains("home.tsx") && !react_router.contains("about.svelte"));
        assert!(react_router.contains("\"^/about$\""));
        assert!(svelte_router.contains("about.svelte") && !svelte_router.contains("home.tsx"));
        assert!(svelte_router.contains("\"^/$\""));
        assert!(entries.join("navigation-api.ts").exists());
        assert!(entries.join("navigation-api.svelte").exists());

        let _ = fs::remove_dir_all(&dir);
    }
}
