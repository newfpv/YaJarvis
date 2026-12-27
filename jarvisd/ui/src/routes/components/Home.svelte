<script>
  import { onMount } from "svelte";
  import { api, icon, TELEGRAM_URL } from "#helpers/core.js";
  import { PL, plCatalog, plHasUpdate } from "#state/plugins.js";
  import { getPanel } from "#state/panelContext.js";
  import { household } from "#state/house.js";
  import { S } from "#state/panelState.js";
  import { appearance } from "#state/appearance.js";
  import { widgets } from "#helpers/appearance.js";
  import { packDashboard } from "#helpers/packDashboard.js";
  import HomeChat from "./HomeChat/HomeChat.svelte";
  import HomeLogs from "./HomeLogs/HomeLogs.svelte";
  import HomeMetrics from "./HomeMetrics/HomeMetrics.svelte";
  import { readOverview } from "./HomeOverview/overview.js";
  import HomePlayer from "./HomePlayer/HomePlayer.svelte";
  import HomeSchedule from "./HomeSchedule.svelte";

  const star = "yajarvis.star.dismissed";
  const telegram = "yajarvis.telegram.dismissed";
  let invitation = $state("");
  function readInvitation() {
    try {
      if (!localStorage.getItem(star)) return "github";
      if (!localStorage.getItem(telegram) && Date.now() - Number(localStorage.getItem(star+"_at")) >= 86400000) return "telegram";
    } catch {}
    return "";
  }
  function dismiss() {
    try {
      if (invitation === "github") localStorage.setItem(star+"_at",String(Date.now()));
      localStorage.setItem(invitation === "github" ? star : telegram, "1");
    } catch {}
    invitation = "";
  }
  onMount(() => {
    invitation = readInvitation();
    const id = setInterval(() => { if (!invitation && readInvitation() === "telegram") invitation="telegram"; },60000);
    return () => clearInterval(id);
  });
  // Вышли новые версии ядра или плагинов — карточкой на главной (закрыли — до следующих версий).
  const seenUpdates = "yajarvis.updates.dismissed";
  let updates = $state.raw(null);
  let updateKey = $derived(updates ? [updates.core, ...updates.official, ...updates.community].map(u => u?.key || u).filter(Boolean).join(",") : "");
  let dismissedUpdates = $state("");
  let showUpdates = $derived(!!updateKey && updateKey !== dismissedUpdates);
  async function loadUpdates() {
    try { dismissedUpdates = localStorage.getItem(seenUpdates) || ""; } catch {}
    try {
      const core = await api("GET", "/api/update");
      if (!core?.check) return;
      PL.data = await api("GET", "/api/plugins");
      await Promise.all([plCatalog(false, "official"), plCatalog(false, "community")]);
      const fresh = (PL.data?.installed || []).filter(p => plHasUpdate(p)).map(p => ({
        name: p.name || p.id, official: !!p.official, key: `${p.id}@${p.version}`,
      }));
      updates = {
        core: core.available && core.latest ? { key: "core@" + core.latest, version: core.latest } : null,
        official: fresh.filter(p => p.official),
        community: fresh.filter(p => !p.official),
      };
    } catch { /* нет связи — просто без карточки */ }
  }
  function dismissUpdates() {
    try { localStorage.setItem(seenUpdates, updateKey); } catch {}
    dismissedUpdates = updateKey;
  }
  function names(list) {
    return list.length > 2 ? `${list[0].name}, ${list[1].name} и ещё ${list.length - 2}` : list.map(p => p.name).join(", ");
  }
  onMount(() => { void loadUpdates(); });

  const { poll, onPoll } = getPanel();
  let overview = $state.raw(readOverview(S));
  let chat = $state();
  let metrics = $state();
  let logs = $state();
  let schedule = $state();
  let desktop = $state(false);
  let meow = $derived($appearance.theme === "meow");
  let order = $derived(meow ? $appearance[desktop ? "desktop" : "phone"].order : widgets.map(([id]) => id));
  onMount(() => {
    const query = matchMedia("(min-width:861px)");
    const sync = () => desktop = query.matches;
    sync();
    query.addEventListener("change", sync);
    return () => query.removeEventListener("change", sync);
  });

  onMount(() => onPoll(() => {
    overview = readOverview(S);
    chat?.refresh();
    metrics?.refresh();
    logs?.refresh();
    schedule?.refresh();
  }));
</script>

<header class="ph ph-row overview-heading">
  <div>
    <h1>Главная</h1>
    <p class="sub" id="home-sub">{[$household?.name !== "Колонка" && $household?.name, overview.summary].filter(Boolean).join(" · ")}</p>
  </div>
  <a class="device-status" href="/speaker">
    <i class:online={overview.micOnline && !overview.micMuted}></i>
    {overview.micMuted ? "Микрофон выкл." : overview.micOnline ? "На связи" : "Нет микрофона"}
    {@html icon("tune")}
  </a>
</header>
{#if meow}<a class="meow-configure" href="/appearance">{@html icon("tune")}Настроить главную</a>{/if}
<div class="dashboard" class:meow-dashboard={meow} use:packDashboard={meow && desktop}
  data-chat-width={$appearance.desktop.widths.chat}
  data-player-width={$appearance.desktop.widths.player}
  data-agenda-width={$appearance.desktop.widths.agenda}
  data-logs-width={$appearance.desktop.widths.logs}>
  {#each order as id (id)}
    {#if id === "metrics"}
      <HomeMetrics bind:this={metrics} />
    {:else if id === "chat"}
      <section class="tg" id="home-chat" aria-label="Переписка с ассистентом">
        <HomeChat {poll} {overview} bind:this={chat} />
      </section>
    {:else if id === "player"}
      <div class="music-panel"><HomePlayer /></div>
    {:else if id === "agenda"}
      <HomeSchedule bind:this={schedule} />
    {:else if id === "logs"}
      <HomeLogs bind:this={logs} />
    {/if}
  {/each}
</div>
{#if showUpdates}
  <aside class="notice update-notice" id="update-notice">
    <b>Вышли обновления</b>
    <span class="update-links">
      {#if updates.core}
        <a href="/security#updates">Ядро {updates.core.version} {@html icon("right")}</a>
      {/if}
      {#if updates.official.length}
        <a href="/plugins" title={names(updates.official)}>{updates.official.length === 1 ? updates.official[0].name : "Плагины: " + names(updates.official)} {@html icon("right")}</a>
      {/if}
      {#if updates.community.length}
        <a href="/plugins" title={names(updates.community)}>Сообщество: {names(updates.community)} {@html icon("right")}</a>
      {/if}
    </span>
    <button type="button" id="update-dismiss" onclick={dismissUpdates} aria-label="Скрыть до следующих версий">{@html icon("x")}</button>
  </aside>
{:else if invitation}
  {@const github = invitation === "github"}
  <aside class="notice" id={invitation+"-support"}>
    <b>{github ? "Нравится YaJarvis?" : "Telegram-канал YaJarvis"}</b>
    <a href={github ? "https://github.com/newfpv/YaJarvis" : TELEGRAM_URL} rel="noopener noreferrer" target="_blank">
      {github ? "Поставить звезду на GitHub" : "Подписаться на новости"} {@html icon("ext")}
    </a>
    <button type="button" id={invitation+"-dismiss"} onclick={dismiss} aria-label="Больше не показывать">{@html icon("x")}</button>
  </aside>
{:else}
<footer class="project-links">
  <a href="https://github.com/newfpv/YaJarvis" target="_blank" rel="noopener noreferrer">YaJarvis на GitHub {@html icon("ext")}</a>
  <a href={TELEGRAM_URL} target="_blank" rel="noopener noreferrer">Telegram {@html icon("ext")}</a>
</footer>

{/if}

<style>
  .update-links {display:flex;flex-wrap:wrap;column-gap:14px;min-width:0}
  .update-links a {white-space:nowrap;max-width:100%;overflow:hidden;text-overflow:ellipsis}
  @media(max-width:860px) {
    .update-links {grid-column:1;flex-direction:column}
  }
</style>
