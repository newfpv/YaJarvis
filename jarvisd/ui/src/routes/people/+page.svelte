<script>
  import { onMount } from "svelte";
  import { goto } from "$app/navigation";
  import { page } from "$app/state";
  import { api } from "#helpers/core.js";

  onMount(() => {
    const suffix = page.url.searchParams.has("pin") ? "?pin" : "";
    void api("GET", "/api/people").then((data) => {
      const first = (data.voiceprints || [])[0];
      void goto((first ? "/people/" + encodeURIComponent(first.id) : "/people/new") + suffix, { replaceState: true });
    }).catch(() => void goto("/people/new" + suffix, { replaceState: true }));
  });
</script>

<p class="muted" role="status"><span class="spin"></span> Открываю людей…</p>
