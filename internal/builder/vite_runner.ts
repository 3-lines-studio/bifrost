import { existsSync, readFileSync } from "node:fs";
import path from "node:path";
import { createBuilder, type Plugin } from "vite";

type Target = {
  entries: Record<string, string>;
  outDir: string;
  manifest: string;
};

type RouteSpec = {
  pattern: string;
  view: string;
  kind: string;
};

type Request = {
  root: string;
  sourceMaps: boolean;
  configFile?: string;
  assetBase?: string;
  routes?: RouteSpec[];
  client: Target;
  server?: Target;
};

const request = (await Bun.stdin.json()) as Request;
const expectedBase = request.assetBase ? request.assetBase.replace(/\/+$/, "") + "/_bifrost/dist/" : "/_bifrost/dist/";

function generateRoutesModule(routes: RouteSpec[]): string {
  return [
    `const routes = ${JSON.stringify(routes)};`,
    "export function href(pattern, params = {}) {",
    "  if (pattern === '/{$}') return '/';",
    "  const origin = 'http://placeholder';",
    "  const url = new URL(pattern.replace(/\\{([^}]+)\\}/g, (whole, name) => {",
    "    if (name === '$') return '';",
    "    const value = params[name];",
    "    if (value === undefined) throw new Error(`missing route param ${name} for pattern ${pattern}`);",
    "    const raw = Array.isArray(value) ? value.join('/') : String(value);",
    "    return raw.split('/').map(encodeURIComponent).join('/');",
    "  }), origin);",
    "  return url.pathname + url.search;",
    "}",
    "export { routes };",
    "",
  ].join("\n");
}

function bifrostRoutes(routes: RouteSpec[]): Plugin {
  const id = "virtual:bifrost/routes";
  const resolved = "\0" + id;
  return {
    name: "bifrost:routes",
    resolveId(source, importer) {
      if (source === "virtual:bifrost/navigation") {
        const cleanImporter = importer ? importer.split("?")[0].replace(/\\/g, "/") : "";
        const isSvelteImporter =
          cleanImporter.endsWith(".svelte") ||
          cleanImporter.endsWith(".svelte.ts") ||
          cleanImporter.endsWith(".svelte.js") ||
          /\/\.bifrost\/views\/page-\d+(?:-pending|-nav)?\.ts$/.test(cleanImporter);
        const extensions = isSvelteImporter ? [".svelte", ".ts", ".tsx"] : [".ts", ".tsx", ".svelte"];
        for (const extension of extensions) {
          const file = path.join(import.meta.dirname, "navigation-api" + extension);
          if (existsSync(file)) return file;
        }
        throw new Error("bifrost: missing navigation-api module");
      }
      return source === id ? resolved : null;
    },
    load(source) {
      return source === resolved ? generateRoutesModule(routes) : null;
    },
  };
}

function bifrostGuard(clientOutDir: string, serverOutDir?: string): Plugin {
  return {
    name: "bifrost:invariant-guard",
    enforce: "post",
    configResolved(config) {
      if (config.base !== expectedBase) {
        throw new Error(`Bifrost requires Vite base ${expectedBase}, got ${config.base}`);
      }
      const ssr = Boolean(config.build.ssr);
      const expected = ssr ? serverOutDir : clientOutDir;
      if (!expected) {
        if (ssr) {
          return;
        }
        throw new Error("Bifrost Vite SSR mode was changed by user configuration");
      }
      const environmentOutDir = config.environments?.[ssr ? "ssr" : "client"]?.build?.outDir;
      const isEnvironmentResolution = environmentOutDir !== undefined && path.resolve(environmentOutDir) === path.resolve(config.build.outDir);
      if (!isEnvironmentResolution) {
        return;
      }
      if (path.resolve(config.build.outDir) !== path.resolve(expected)) {
        throw new Error(`Bifrost requires Vite output ${expected}, got ${config.build.outDir}`);
      }
    },
  };
}

function hasUserViteConfig(root: string): boolean {
  for (const name of ["vite.config.ts", "vite.config.js", "vite.config.mjs", "vite.config.mts", "vite.config.cjs", "vite.config.cts"]) {
    if (existsSync(path.join(root, name))) return true;
  }
  return false;
}

async function defaultFrameworkPlugins(root: string): Promise<any[]> {
  let deps: Record<string, string> = {};
  try {
    const pkg = JSON.parse(readFileSync(path.join(root, "package.json"), "utf8"));
    deps = { ...(pkg.dependencies ?? {}), ...(pkg.devDependencies ?? {}) };
  } catch {
    return [];
  }
  const plugins: any[] = [];
  if (deps["@sveltejs/vite-plugin-svelte"]) {
    const mod = await import("@sveltejs/vite-plugin-svelte");
    const hasSvelteCfg = existsSync(path.join(root, "svelte.config.js")) || existsSync(path.join(root, "svelte.config.mjs"));
    plugins.push(mod.svelte(hasSvelteCfg ? undefined : { compilerOptions: { experimental: { async: true } } }));
  }
  if (deps["@vitejs/plugin-react"]) {
    const mod = await import("@vitejs/plugin-react");
    plugins.push(mod.default());
  } else if (deps["@solidjs/vite-plugin"]) {
    const mod = await import("@solidjs/vite-plugin");
    plugins.push(mod.default({ ssr: true }));
  }
  if (deps["@tailwindcss/vite"]) {
    const tw = await import("@tailwindcss/vite");
    plugins.push(tw.default());
  }
  return plugins;
}

const useAutoConfig = !request.configFile && !hasUserViteConfig(request.root);
const autoPlugins = useAutoConfig ? await defaultFrameworkPlugins(request.root) : [];

const shared = {
  root: request.root,
  configFile: useAutoConfig ? false as const : request.configFile,
  base: expectedBase,
  logLevel: "warn" as const,
  resolve: {
    dedupe: ["react", "react-dom"],
  },
};

const builder = await createBuilder({
  ...shared,
  builder: {},
  plugins: [...autoPlugins, bifrostRoutes(request.routes ?? []), bifrostGuard(request.client.outDir, request.server?.outDir)],
  environments: {
    client: {
      build: {
        outDir: request.client.outDir,
        emptyOutDir: false,
        copyPublicDir: false,
        manifest: request.client.manifest,
        sourcemap: request.sourceMaps ? "inline" : false,
        minify: true,
        assetsInlineLimit: 0,
        chunkSizeWarningLimit: 5000,
        rollupOptions: {
          input: request.client.entries,
          output: {
            entryFileNames: "assets/[name]-[hash].js",
            chunkFileNames: "assets/chunk-[name]-[hash].js",
            assetFileNames: "assets/[name]-[hash][extname]",
          },
        },
      },
    },
    ...(request.server && Object.keys(request.server.entries).length > 0
      ? {
          ssr: {
            consumer: "server",
            resolve: {
              noExternal: true,
            },
            build: {
              outDir: request.server.outDir,
              emptyOutDir: false,
              copyPublicDir: false,
              manifest: request.server.manifest,
              sourcemap: request.sourceMaps ? "inline" : false,
              minify: true,
              assetsInlineLimit: 0,
              chunkSizeWarningLimit: 5000,
              rollupOptions: {
                input: request.server.entries,
                output: {
                  entryFileNames: "[name]-[hash].js",
                  chunkFileNames: "chunks/[name]-[hash].js",
                  assetFileNames: "assets/[name]-[hash][extname]",
                },
              },
            },
          },
        }
      : {}),
  },
});

const targets = request.server && Object.keys(request.server.entries).length > 0 ? ["client", "ssr"] : ["client"];
for (const name of targets) {
  const environment = builder.environments[name];
  if (!environment) continue;
  await builder.build(environment);
}
