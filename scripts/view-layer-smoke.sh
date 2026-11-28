#!/usr/bin/env bash
set -euo pipefail

framework=${1:?usage: view-layer-smoke.sh react|solid|svelte}
root=$(cd "$(dirname "$0")/.." && pwd)
tmp=$(mktemp -d)
server_pid=""
cleanup() {
  status=$?
  if [[ -n "$server_pid" ]]; then kill -TERM "$server_pid" 2>/dev/null || true; wait "$server_pid" 2>/dev/null || true; fi
  if [[ $status -ne 0 && -s "$tmp/build.log" ]]; then echo "== build log" >&2; tail -40 "$tmp/build.log" >&2; fi
  if [[ $status -ne 0 && -s "$tmp/server.log" ]]; then echo "== server log" >&2; tail -40 "$tmp/server.log" >&2; fi
  if [[ $status -ne 0 && -s "$tmp/root.html" ]]; then echo "== root html" >&2; cat "$tmp/root.html" >&2; fi
  if [[ $status -ne 0 && -s "$tmp/other.html" ]]; then echo "== other html" >&2; cat "$tmp/other.html" >&2; fi
  if [[ $status -ne 0 && -s "$tmp/missing.html" ]]; then echo "== missing html" >&2; cat "$tmp/missing.html" >&2; fi
  rm -rf "$tmp"
}
trap cleanup EXIT

cli="$tmp/bifrost"
(cd "$root" && go build -o "$cli" ./cmd/bifrost)

app="$tmp/app"
"$cli" init --no-install --framework "$framework" "$app" >/dev/null
mkdir -p "$app/app/other" "$app/app/bump"

cat >"$app/app/page.go" <<'GO'
package app

import (
	"net/http"
	"sync/atomic"
)

var Counter atomic.Int64

type HomeProps struct {
	Name  string `json:"name"`
	Count int64  `json:"count"`
}

func Load(r *http.Request) (HomeProps, error) {
	return HomeProps{
		Name:  r.URL.Query().Get("name"),
		Count: Counter.Load(),
	}, nil
}
GO

cat >"$app/app/bump/route.go" <<'GO'
package bump

import (
	"net/http"

	"smoke.test/app/app"
)

func Post(w http.ResponseWriter, r *http.Request) {
	app.Counter.Add(1)
	w.WriteHeader(http.StatusNoContent)
}
GO

case "$framework" in
  svelte)
    cat >"$app/app/layout.svelte" <<'SVELTE'
<script module>
  export const metadata = { title: "Site", description: "Shared description" };
</script>
<script>
  import { Link, usePathname } from "virtual:bifrost/navigation";
  let { children } = $props();
  let clicks = $state(0);
</script>

<section>
  root-layout
  <span id="layout-path">{usePathname()}</span>
  <button id="layout-btn" onclick={() => clicks++}>Layout {clicks}</button>
  <Link href="/">Home</Link>
  <Link href="/other">Other</Link>
  {@render children?.()}
</section>
SVELTE
    cat >"$app/app/page.svelte" <<'SVELTE'
<script module>
  export const metadata = { title: "Home" };
</script>
<script>
  import { Form, usePathname } from "virtual:bifrost/navigation";
  let { name, count } = $props();
</script>

<main data-path={usePathname()}>
  <h1>Home</h1>
  <p>page {name}</p>
  <p id="server-count">{count}</p>
  <Form action="/bump" method="post"><button id="bump-btn">Bump</button></Form>
</main>
SVELTE
    printf '<main><h1>Other</h1>other-page</main>\n' >"$app/app/other/page.svelte"
    printf '<main>root-not-found</main>\n' >"$app/app/not-found.svelte"
    ;;
  solid)
    cat >"$app/app/layout.tsx" <<'SOLID'
import { createSignal } from "solid-js";
import type { JSX } from "solid-js";
import { Link, usePathname } from "virtual:bifrost/navigation";

export const metadata = { title: "Site", description: "Shared description" };

export function Layout(props: { children?: JSX.Element }) {
  const [clicks, setClicks] = createSignal(0);
  return (
    <section>
      root-layout
      <span id="layout-path">{usePathname()}</span>
      <button id="layout-btn" onClick={() => setClicks(c => c + 1)}>Layout {clicks()}</button>
      <Link href="/">Home</Link>
      <Link href="/other">Other</Link>
      {props.children}
    </section>
  );
}
SOLID
    cat >"$app/app/page.tsx" <<'SOLID'
import { Form, usePathname } from "virtual:bifrost/navigation";

export const metadata = { title: "Home" };

export default function Page(props: { name: string; count: number }) {
  return (
    <main data-path={usePathname()}>
      <h1>Home</h1>
      <p>page {props.name}</p>
      <p id="server-count">{props.count}</p>
      <Form action="/bump" method="post"><button id="bump-btn">Bump</button></Form>
    </main>
  );
}
SOLID
    printf 'export default function Page() {\n  return <main><h1>Other</h1>other-page</main>;\n}\n' >"$app/app/other/page.tsx"
    printf 'export function NotFound() {\n  return <main>root-not-found</main>;\n}\n' >"$app/app/not-found.tsx"
    ;;
  react)
    cat >"$app/app/layout.tsx" <<'REACT'
import { useState } from "react";
import type { ReactNode } from "react";
import { Link, usePathname } from "virtual:bifrost/navigation";

export const metadata = { title: "Site", description: "Shared description" };

export function Layout({ children }: { children: ReactNode }) {
  const [clicks, setClicks] = useState(0);
  const pathname = usePathname();
  return (
    <section>
      root-layout
      <span id="layout-path">{pathname}</span>
      <button id="layout-btn" onClick={() => setClicks(c => c + 1)}>Layout {clicks}</button>
      <Link href="/">Home</Link>
      <Link href="/other">Other</Link>
      {children}
    </section>
  );
}
REACT
    cat >"$app/app/page.tsx" <<'REACT'
import { Form, usePathname } from "virtual:bifrost/navigation";

export const metadata = { title: "Home" };

export default function Page({ name, count }: { name: string; count: number }) {
  return (
    <main data-path={usePathname()}>
      <h1>Home</h1>
      <p>page {name}</p>
      <p id="server-count">{count}</p>
      <Form action="/bump" method="post"><button id="bump-btn">Bump</button></Form>
    </main>
  );
}
REACT
    printf 'export default function Page() {\n  return <main><h1>Other</h1>other-page</main>;\n}\n' >"$app/app/other/page.tsx"
    printf 'export function NotFound() {\n  return <main>root-not-found</main>;\n}\n' >"$app/app/not-found.tsx"
    ;;
esac

(cd "$app" && bun install >/dev/null 2>&1)
cat >"$app/go.mod" <<MOD
module smoke.test/app

go 1.27.0

require github.com/3-lines-studio/bifrost v0.0.0

replace github.com/3-lines-studio/bifrost => $root
MOD

"$cli" build "$app" >"$tmp/build.log" 2>&1
! grep -q "IMPORT_IS_UNDEFINED" "$tmp/build.log"
test -f "$app/.bifrost/types.d.ts"
grep -q '"count": number' "$app/.bifrost/types.d.ts"
port=$((18300 + RANDOM % 400))
BIFROST_ADDR=127.0.0.1:$port "$app/.bifrost/bifrost-app" >"$tmp/server.log" 2>&1 &
server_pid=$!
for _ in $(seq 1 300); do curl -fsS "http://127.0.0.1:$port/" >"$tmp/root.html" 2>/dev/null && break; sleep 0.05; done

grep -q root-layout "$tmp/root.html"
grep -q "page " "$tmp/root.html"
! grep -q "root-not-found" "$tmp/root.html"
! grep -q "__bifrostNotFound" "$tmp/root.html"
grep -q 'data-path="/"' "$tmp/root.html"
grep -Eq '<title[^>]*>Home</title>' "$tmp/root.html"
grep -q 'content="Shared description"' "$tmp/root.html"
! grep -Eq '<title[^>]*>Site</title>' "$tmp/root.html"
curl -fsS "http://127.0.0.1:$port/other" >"$tmp/other.html"
grep -q root-layout "$tmp/other.html"
grep -q other-page "$tmp/other.html"
grep -Eq '<title[^>]*>Site</title>' "$tmp/other.html"
test "$(curl -sS -o "$tmp/missing.html" -w '%{http_code}' "http://127.0.0.1:$port/nope")" = 404
grep -q root-not-found "$tmp/missing.html"
grep -q "page-0" "$tmp/root.html" || grep -q modulepreload "$tmp/root.html"

chromium_bin="${CHROMIUM_PATH:-/usr/bin/chromium}"
if [[ -x "$chromium_bin" ]]; then
  SMOKE_ORIGIN="http://127.0.0.1:$port" CHROMIUM_PATH="$chromium_bin" bun -e '
    import assert from "node:assert/strict";
    import { chromium } from "playwright-core";
    const browser = await chromium.launch({ executablePath: process.env.CHROMIUM_PATH, headless: true });
    try {
      const page = await browser.newPage();
      const errors = [];
      let documents = 0;
      page.on("pageerror", err => errors.push(err.message));
      page.on("request", req => { if (req.isNavigationRequest() && req.frame() === page.mainFrame()) documents++; });
      await page.goto(process.env.SMOKE_ORIGIN + "/");
      for (let i = 0; i < 40; i++) {
        await page.locator("#layout-btn").click();
        if ((await page.locator("#layout-btn").textContent())?.includes("Layout 1")) break;
        await page.waitForTimeout(100);
      }
      assert.match(await page.locator("#layout-btn").textContent(), /Layout 1/);
      assert.equal(await page.locator("#layout-path").textContent(), "/");
      await page.locator("#bump-btn").click();
      await page.waitForFunction(() => document.getElementById("server-count")?.textContent === "1");
      assert.match(await page.locator("#layout-btn").textContent(), /Layout 1/);
      await page.getByRole("link", { name: "Other", exact: true }).click();
      await page.getByRole("heading", { name: "Other", exact: true }).waitFor();
      assert.equal(await page.locator("#layout-path").textContent(), "/other");
      assert.match(await page.locator("#layout-btn").textContent(), /Layout 1/);
      await page.getByRole("link", { name: "Home", exact: true }).click();
      await page.getByRole("heading", { name: "Home", exact: true }).waitFor();
      assert.equal(await page.locator("#layout-path").textContent(), "/");
      assert.match(await page.locator("#layout-btn").textContent(), /Layout 1/);
      assert.equal(await page.locator("#server-count").textContent(), "1");
      assert.equal(documents, 1);
      assert.deepEqual(errors, []);
    } finally {
      await browser.close();
    }
  ' --cwd "$root"
fi

echo "$framework smoke passed"
