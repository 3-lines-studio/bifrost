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
mkdir -p "$app/app/other"
case "$framework" in
  svelte)
    printf '<script module>\n  export const metadata = { title: "Site", description: "Shared description" };\n</script>\n<script>\n  let { children } = $props();\n</script>\n\n<section>root-layout {@render children?.()}</section>\n' >"$app/app/layout.svelte"
    printf '<script module>\n  export const metadata = { title: "Home" };\n</script>\n<script>\n  import { usePathname } from "virtual:bifrost/navigation";\n  let { name } = $props();\n  const pathname = usePathname();\n</script>\n\n<main data-path={pathname}>page {name}</main>\n' >"$app/app/page.svelte"
    printf '<main>other-page</main>\n' >"$app/app/other/page.svelte"
    printf '<main>root-not-found</main>\n' >"$app/app/not-found.svelte"
    ;;
  solid)
    printf 'import type { JSX } from "solid-js";\n\nexport const metadata = { title: "Site", description: "Shared description" };\n\nexport function Layout(props: { children?: JSX.Element }) {\n  return <section>root-layout {props.children}</section>;\n}\n' >"$app/app/layout.tsx"
    printf 'import { usePathname } from "virtual:bifrost/navigation";\n\nexport const metadata = { title: "Home" };\n\nexport default function Page(props: { name: string }) {\n  return <main data-path={usePathname()}>page {props.name}</main>;\n}\n' >"$app/app/page.tsx"
    printf 'export default function Page() {\n  return <main>other-page</main>;\n}\n' >"$app/app/other/page.tsx"
    printf 'export function NotFound() {\n  return <main>root-not-found</main>;\n}\n' >"$app/app/not-found.tsx"
    ;;
  react)
    printf 'import type { ReactNode } from "react";\n\nexport const metadata = { title: "Site", description: "Shared description" };\n\nexport function Layout({ children }: { children: ReactNode }) {\n  return <section>root-layout {children}</section>;\n}\n' >"$app/app/layout.tsx"
    printf 'import { usePathname } from "virtual:bifrost/navigation";\n\nexport const metadata = { title: "Home" };\n\nexport default function Page({ name }: { name: string }) {\n  return <main data-path={usePathname()}>page {name}</main>;\n}\n' >"$app/app/page.tsx"
    printf 'export default function Page() {\n  return <main>other-page</main>;\n}\n' >"$app/app/other/page.tsx"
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

echo "$framework smoke passed"
