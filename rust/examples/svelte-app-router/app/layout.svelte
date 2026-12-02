<script module>
  export const metadata = { title: "Bifrost Rust App Router" };
</script>
<script>
  import { Link, usePathname } from "virtual:bifrost/navigation";
  let { children } = $props();
  let layoutClicks = $state(0);
</script>

<div data-shell="root-layout">
  <header>
    <span id="layout-path">{usePathname()}</span>
    <button onclick={() => layoutClicks++}>Layout {layoutClicks}</button>
    <nav>
      <Link href="/">Home</Link> |
      <Link href="/posts/hello-rust">Post</Link> |
      <Link href="/about">About</Link>
    </nav>
  </header>
  {@render children?.()}
</div>
