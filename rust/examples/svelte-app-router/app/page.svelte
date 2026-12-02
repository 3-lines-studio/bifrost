<script module>
  export const metadata = { title: "Home — Rust App Router" };
</script>
<script>
  import { usePathname } from "virtual:bifrost/navigation";
  let { name = "World", count = 0 } = $props();
</script>

<main data-path={usePathname()}>
  <h1>Hello {name}</h1>
  <p id="counter">Counter: {count}</p>
</main>
