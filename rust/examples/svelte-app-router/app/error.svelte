<script>
  let { error = "Unknown error" } = $props();
</script>

<main data-boundary="error">
  <h1>Something went wrong</h1>
  <p>{error}</p>
</main>
