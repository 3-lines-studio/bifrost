<script>
  let { name = "World", items = [] } = $props();
  let count = $state(0);
</script>

<svelte:head>
  <title>Bifrost Rust + Svelte</title>
</svelte:head>

<main>
  <h1>Hello {name} from Rust + Svelte 5</h1>
  <button onclick={() => count++}>Clicks: {count}</button>
  <nav>
    <a href="/post/hello-rust">Sample Post</a> |
    <a href="/about">About (Static)</a> |
    <a href="/app">App (Client)</a>
  </nav>
  <ul>
    {#each items as item}
      <li>{item}</li>
    {/each}
  </ul>
</main>
