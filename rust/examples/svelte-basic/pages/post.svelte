<script>
  let { slug = "", title = "", body = "" } = $props();
</script>

<svelte:head>
  <title>{title}</title>
</svelte:head>

<article>
  <h1>{title}</h1>
  <p>Slug: <code>{slug}</code></p>
  <p>{body}</p>
  <a href="/">Back home</a>
</article>
