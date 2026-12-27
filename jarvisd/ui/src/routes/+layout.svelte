<script>
  import App from "#components/App.svelte";
  import "../app.css";
  import "../interface.css";
  import "../preferences.css";
  import "../meow.css";

  let { children } = $props();
</script>

<App {children} />
