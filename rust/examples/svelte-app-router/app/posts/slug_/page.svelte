<script module>
  export function generateMetadata(props) {
    return { title: props.title || "Post" };
  }
</script>
<script>
  let { slug = "", title = "" } = $props();
</script>

<article>
  <h1>{title}</h1>
  <p>Slug: <code>{slug}</code></p>
</article>
