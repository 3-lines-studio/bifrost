<script>
  let clicks = $state(0);
</script>

<main>
  <h1>Client-only Svelte App</h1>
  <button onclick={() => clicks++}>Mounted clicks: {clicks}</button>
  <a href="/">Back home</a>
</main>
