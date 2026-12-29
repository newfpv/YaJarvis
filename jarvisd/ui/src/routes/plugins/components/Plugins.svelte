<script>
  // «Плагины»: каталог (без id) или страница установленного плагина (с id).
  import { onMount } from "svelte";
  import { goto } from "$app/navigation";
  import { bindConnections, connShowInline, getService } from "#state/connections.js";
  import { speaker } from "#state/panelState.js";
  import Catalog from "./Catalog.svelte";
  import PluginPage from "./PluginPage.svelte";

  let { id = "" } = $props();
  let catalog = $state.raw(null);
  let inline = $state.raw(null);

  onMount(() => bindConnections(null,
    (next) => {
      catalog = next;
      if (id && inline?.item?.x?.inst?.id !== id) connShowInline(id);
    },
    (next) => { if (next?.item) inline = next; },
    () => {},
    "",
    {
      pageOnly: true,
      onUploaded: (uploaded) => goto("/plugins/" + encodeURIComponent(uploaded.id)),
    },
  ));

  let plugin = $derived(id && inline?.item?.x?.inst?.id === id ? inline : null);
  let services = $derived(($speaker && plugin?.services || []).map((service) => getService(service.id)).filter(Boolean));
</script>

{#if id}
  {#if plugin}
    <PluginPage {plugin} {services} panel={$speaker} />
  {:else if catalog}
    <header class="ph"><h1>{id}</h1></header>
    <p class="muted">Плагин не найден. Возможно, его удалили — загляните в <a class="lnk" href="/plugins">каталог</a>.</p>
  {:else}
    <header class="ph"><h1>{id}</h1></header>
    <p class="muted">Загружаю…</p>
  {/if}
{:else}
  <Catalog {catalog} />
{/if}
