<script>
  import { onMount } from "svelte";
  import { goto } from "$app/navigation";
  import { api } from "#helpers/core.js";

  onMount(() => {
    void api("GET", "/api/people").then((data) => {
      const first = (data.voiceprints || [])[0];
      void goto(first ? "/people/" + encodeURIComponent(first.id) : "/people/new", { replaceState: true });
    }).catch(() => void goto("/people/new", { replaceState: true }));
  });
</script>

<p class="muted" role="status"><span class="spin"></span> Открываю людей…</p>
