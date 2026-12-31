<script>
  import { onMount } from "svelte";
  import { api, icon, ICONS, packShape, toast } from "#helpers/core.js";

  let { pluginId, widgetId, title = "Виджет", refreshS = 60, iconName = "" } = $props();
  let view = $state.raw(null);
  let loading = $state(false);
  let error = $state("");
  let busyKeys = $state({});

  function hasIcon(name) {
    return typeof name === "string" && name.length > 0 && (Boolean(packShape(name)) || Object.hasOwn(ICONS, name));
  }

  function validRelPath(raw) {
    if (typeof raw !== "string") return "";
    const s = raw.trim();
    if (
      !s ||
      !s.startsWith("/") ||
      s.startsWith("//") ||
      s.length > 120 ||
      s.includes("\\") ||
      /[\s\x00-\x1f\x7f]/.test(s)
    ) {
      return "";
    }
    return s;
  }

  function resolveLink(link) {
    if (!link || typeof link !== "object" || typeof link.label !== "string" || !link.label) return null;
    let path = "";
    if (link.path != null) {
      path = validRelPath(link.path);
      if (!path) return null;
    }
    const port = Number.isInteger(link.port) && link.port >= 1024 && link.port <= 65535 ? link.port : 0;
    if (port && typeof location !== "undefined") {
      const host = location.hostname.includes(":") && !location.hostname.startsWith("[")
        ? `[${location.hostname}]`
        : location.hostname;
      return {
        label: link.label,
        href: `${location.protocol}//${host}:${port}${path || "/"}`,
        external: true,
      };
    }
    if (path) {
      return { label: link.label, href: path, external: false };
    }
    return null;
  }

  let headerLink = $derived(resolveLink(view?.link));

  async function load(fresh = false) {
    if (loading) return;
    loading = true;
    try {
      const next = await api(
        "GET",
        `/api/panel/widgets/plugin/${encodeURIComponent(pluginId)}/${encodeURIComponent(widgetId)}${fresh ? "?fresh=true" : ""}`,
      );
      view = next;
      error = "";
    } catch (e) {
      error = e.message;
    } finally {
      loading = false;
    }
  }

  async function trigger(action, payload = null, key = action) {
    if (busyKeys[key]) return;
    busyKeys = { ...busyKeys, [key]: true };
    try {
      const res = await api(
        "POST",
        `/api/panel/widgets/plugin/${encodeURIComponent(pluginId)}/${encodeURIComponent(widgetId)}/action`,
        { action, payload },
      );
      if (res.message) toast(res.message);
      if (res.view) view = res.view;
      else await load(true);
    } catch (e) {
      toast(e.message, true);
    } finally {
      const next = { ...busyKeys };
      delete next[key];
      busyKeys = next;
    }
  }

  onMount(() => {
    void load(false);
    const ms = Math.max(15, Number(refreshS) || 60) * 1000;
    const id = setInterval(() => { if (!document.hidden && !Object.keys(busyKeys).length) void load(false); }, ms);
    return () => clearInterval(id);
  });
</script>

<section class="card hw-w pw-card" aria-label={view?.title || title}>
  <div class="card-head">
    <div class="pw-head">
      <h2 title={view?.title || title}>{@html icon(hasIcon(iconName) ? iconName : "puzzle")}<span class="hw-tl">{view?.title || title}</span></h2>
      {#if view?.subtitle}<small>{view.subtitle}</small>{/if}
    </div>
    <div class="pw-head-r">
      {#if view?.badge}<span class={["badge", view.accent]}>{view.badge}</span>{/if}
      <button type="button" class="ib hw-refresh" disabled={loading} onclick={() => load(true)} aria-label="Обновить виджет">
        {@html icon("refresh")}
      </button>
      {#if headerLink}
        <a
          class="btn sm ghost pw-link"
          href={headerLink.href}
          target={headerLink.external ? "_blank" : undefined}
          rel={headerLink.external ? "noopener noreferrer" : undefined}
        >{headerLink.label}</a>
      {/if}
    </div>
  </div>

  {#if !view && !error}
    <p class="muted">Загружаю виджет…</p>
  {:else if error && !view}
    <p class="err">{error}</p>
  {:else if view?.blocks?.length}
    <div class="pw-blocks">
      {#each view.blocks as b, idx (idx)}
        {#if b.type === "stat"}
          <div class={["pw-stat", b.tone]}>
            <b>{b.value}</b>
            {#if b.label}<span>{b.label}</span>{/if}
            {#if b.hint}<small>{b.hint}</small>{/if}
          </div>
        {:else if b.type === "list"}
          <div class="pw-list">
            {#each b.items as it, j (j)}
              <div class="pw-row">
                <span>{it.label}{#if it.hint}<small>{it.hint}</small>{/if}</span>
                {#if it.value}<b class={it.tone}>{it.value}</b>{/if}
              </div>
            {/each}
          </div>
        {:else if b.type === "progress"}
          <div class="pw-prog">
            <div class="pw-prog-h"><span>{b.label}</span><small>{b.hint || `${Math.round((b.value / b.max) * 100)}%`}</small></div>
            <progress class="bar" value={b.value} max={b.max}></progress>
          </div>
        {:else if b.type === "toggle"}
          <label class="sw pw-sw">
            <span>{b.label}{#if b.hint}<small>{b.hint}</small>{/if}</span>
            <input type="checkbox" role="switch" checked={b.checked} disabled={Boolean(busyKeys[b.action])}
              onchange={() => trigger(b.action, { checked: !b.checked })}>
            <span class="tr"></span>
          </label>
        {:else if b.type === "actions"}
          <div class="pw-acts">
            {#each b.items as actItem, j (j)}
              <button
                type="button"
                class={["btn sm", actItem.primary && "primary", actItem.danger && "ghost danger"]}
                disabled={Boolean(busyKeys[actItem.action])}
                onclick={() => trigger(actItem.action, actItem.payload)}
              >{actItem.label}</button>
            {/each}
          </div>
        {:else if b.type === "tiles"}
          <div class="pw-tiles-wrap">
            {#if b.title}<div class="pw-tiles-h">{b.title}</div>{/if}
            <div class={["pw-tiles", b.compact && "compact"]}>
              {#each b.items as it, j (j)}
                {@const tileKey = `t:${idx}:${j}`}
                {@const secKey = `ts:${idx}:${j}`}
                {@const showSec = Boolean(it.secondary && (hasIcon(it.secondary.icon) || it.secondary.label))}
                <div class={["pw-tile", it.active && "on", it.offline && "lost", it.tone, !it.action && "ro", showSec && "has-sec"]}>
                  {#if it.action}
                    <button
                      type="button"
                      class="pw-tile-main"
                      disabled={it.offline || Boolean(busyKeys[tileKey])}
                      onclick={() => trigger(it.action, it.payload, tileKey)}
                    >
                      <span class="pw-tile-top">
                        {#if hasIcon(it.icon)}{@html icon(it.icon)}{:else}<span class={["pw-dot", it.active && "on"]}></span>{/if}
                        {#if it.badge}<span class="pw-tile-badge">{it.badge}</span>{/if}
                      </span>
                      <b title={it.label}>{it.label}</b>
                      {#if it.sub}<small title={it.sub}>{it.sub}</small>{/if}
                    </button>
                  {:else}
                    <div class="pw-tile-main">
                      {#if hasIcon(it.icon) || it.active || it.tone || it.badge}
                        <span class="pw-tile-top">
                          {#if hasIcon(it.icon)}{@html icon(it.icon)}{:else if it.active || it.tone}<span class={["pw-dot", it.active && "on"]}></span>{/if}
                          {#if it.badge}<span class="pw-tile-badge">{it.badge}</span>{/if}
                        </span>
                      {/if}
                      <b title={it.label}>{it.label}</b>
                      {#if it.sub}<small title={it.sub}>{it.sub}</small>{/if}
                    </div>
                  {/if}
                  {#if showSec}
                    <button
                      type="button"
                      class={["pw-tile-sec", it.secondary.active && "on"]}
                      disabled={it.offline || Boolean(busyKeys[secKey])}
                      title={it.secondary.label || undefined}
                      aria-label={it.secondary.label || it.secondary.action}
                      onclick={() => trigger(it.secondary.action, it.secondary.payload, secKey)}
                    >
                      {#if hasIcon(it.secondary.icon)}{@html icon(it.secondary.icon)}{:else}{it.secondary.label}{/if}
                    </button>
                  {/if}
                </div>
              {/each}
            </div>
          </div>
        {:else if b.type === "text"}
          <p class:muted={b.muted} class="pw-text">{b.text}</p>
        {/if}
      {/each}
    </div>
  {:else}
    <p class="muted">Нет данных от плагина.</p>
  {/if}
</section>

<style>
  .pw-card { container-type: size; }
  .pw-head { display: grid; gap: 1px; flex: 1; min-width: 0; }
  .pw-head small { font-size: 12px; line-height: 1.3; color: var(--fg2); white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
  .pw-head-r { display: flex; align-items: center; gap: 6px; flex: 0 1 auto; min-width: 0; }
  .pw-head-r .badge { white-space: nowrap; overflow: hidden; text-overflow: ellipsis; min-width: 0; }
  .pw-link { min-height: 28px; padding: 0 8px; flex: none; }
  .pw-blocks {
    display: flex; flex-direction: column; gap: 10px; flex: 1; min-height: 0; padding-bottom: 12px;
    overflow-y: auto; scrollbar-width: none;
    -webkit-mask-image: linear-gradient(to bottom, #000 calc(100% - 16px), transparent);
    mask-image: linear-gradient(to bottom, #000 calc(100% - 16px), transparent);
  }
  .pw-blocks::-webkit-scrollbar { display: none; }
  .pw-blocks > :global(*) { flex: none; }
  .pw-stat { display: grid; gap: 2px; min-width: 0; }
  .pw-stat b { font-size: clamp(22px, min(12cqi, 15cqh), 48px); line-height: 1.15; font-weight: 800; overflow-wrap: anywhere; }
  .pw-stat.ok b { color: var(--ok); }
  .pw-stat.warn b { color: var(--warn); }
  .pw-stat.bad b { color: var(--bad); }
  .pw-stat.acc b { color: var(--acc-ink); }
  .pw-stat span { font-size: 13.5px; font-weight: 600; }
  .pw-stat small { font-size: 12px; color: var(--fg2); }
  .pw-list { display: grid; grid-template-columns: minmax(0, 1fr); gap: 4px; }
  .pw-row { display: flex; justify-content: space-between; align-items: baseline; gap: 10px; padding: 5px 0; border-bottom: 1px solid var(--soft-line); font-size: 13px; min-width: 0; }
  .pw-row:last-child { border-bottom: 0; }
  .pw-row span { min-width: 0; overflow-wrap: anywhere; }
  .pw-row small { display: block; font-size: 11.5px; color: var(--fg2); }
  .pw-row b { white-space: nowrap; overflow: hidden; text-overflow: ellipsis; flex: none; max-width: 60%; }
  .pw-row b.ok { color: var(--ok); }
  .pw-row b.warn { color: var(--warn); }
  .pw-row b.bad { color: var(--bad); }
  .pw-row b.acc { color: var(--acc-ink); }
  .pw-prog { display: grid; grid-template-columns: minmax(0, 1fr); gap: 4px; }
  .pw-prog-h { display: flex; justify-content: space-between; align-items: baseline; gap: 8px; font-size: 12.5px; min-width: 0; }
  .pw-prog-h span { min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .pw-prog-h small { font-size: 12px; color: var(--fg2); white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
  .pw-prog progress.bar { width: 100%; height: 7px; }
  .pw-sw { display: flex; justify-content: space-between; align-items: center; gap: 12px; width: 100%; min-height: 0; font-size: 13.5px; }
  .pw-sw small { display: block; font-size: 11.5px; color: var(--fg2); }
  .pw-acts { display: flex; flex-wrap: wrap; gap: 6px; }
  .pw-acts .btn { flex: 1 1 auto; justify-content: center; }
  .pw-tiles-wrap { display: grid; gap: 6px; min-width: 0; }
  .pw-tiles-h { font-size: 11.5px; font-weight: 600; color: var(--fg2); letter-spacing: .01em; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .pw-tiles { display: grid; grid-template-columns: repeat(auto-fill, minmax(132px, 1fr)); gap: 8px; min-width: 0; }
  .pw-tiles.compact { grid-template-columns: repeat(auto-fill, minmax(112px, 1fr)); gap: 6px; }
  .pw-tile {
    display: flex; align-items: stretch; min-width: 0; overflow: hidden;
    border-radius: 12px; border: 1px solid var(--soft-line); background: var(--raise); color: var(--fg);
    transition: border-color .15s, background-color .15s;
  }
  .pw-tile:not(.ro):not(.lost):hover { border-color: var(--line3); }
  .pw-tile.on { border-color: var(--acc); background: color-mix(in srgb, var(--acc) 14%, var(--raise)); }
  .pw-tile.lost { opacity: .55; }
  .pw-tile-main {
    display: grid; align-content: center; gap: 3px; flex: 1; min-width: 0; padding: 8px 12px;
    border: 0; background: none; color: inherit; font: inherit; text-align: left; overflow: hidden;
  }
  button.pw-tile-main { cursor: pointer; }
  button.pw-tile-main:disabled { cursor: default; }
  .pw-tiles.compact .pw-tile-main { padding: 6px 10px; gap: 2px; }
  .pw-tile.has-sec .pw-tile-main { padding-right: 6px; }
  .pw-tile-top { display: flex; align-items: center; justify-content: space-between; gap: 6px; min-width: 0; }
  .pw-tile-top :global(.ic) { width: 14px; height: 14px; flex: none; color: var(--acc-ink); }
  .pw-tile.ok .pw-tile-top :global(.ic) { color: var(--ok); }
  .pw-tile.warn .pw-tile-top :global(.ic) { color: var(--warn); }
  .pw-tile.bad .pw-tile-top :global(.ic) { color: var(--bad); }
  .pw-tile-badge {
    margin-left: auto; font-size: 10px; line-height: 1.2; padding: 1px 5px; border-radius: 999px;
    background: var(--soft-line); color: var(--fg2); white-space: nowrap; flex: none;
  }
  .pw-dot { width: 8px; height: 8px; border-radius: 50%; background: var(--fg3); flex: none; }
  .pw-dot.on, .pw-tile.ok .pw-dot { background: var(--ok); }
  .pw-tile.warn .pw-dot { background: var(--warn); }
  .pw-tile.bad .pw-dot { background: var(--bad); }
  .pw-tile.acc .pw-dot { background: var(--acc-ink); }
  .pw-tile-main b { font-size: 13px; line-height: 1.3; font-weight: 600; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .pw-tile-main small { font-size: 11.5px; line-height: 1.3; color: var(--fg2); white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
  .pw-tile.ro.ok small { color: var(--ok); }
  .pw-tile.ro.warn small { color: var(--warn); }
  .pw-tile.ro.bad small { color: var(--bad); }
  .pw-tile.ro.acc small { color: var(--acc-ink); }
  .pw-tile-sec {
    display: inline-flex; align-items: center; justify-content: center; align-self: center; flex: none;
    min-width: 28px; height: 28px; margin-right: 8px; padding: 0 6px;
    border-radius: 999px; border: 1px solid var(--soft-line); background: var(--card); color: var(--fg2);
    font-size: 11px; font-weight: 600; cursor: pointer; transition: border-color .15s, color .15s, background-color .15s;
  }
  .pw-tile-sec:hover:enabled { border-color: var(--line3); color: var(--fg); }
  .pw-tile-sec.on { border-color: var(--acc); color: var(--acc-ink); background: color-mix(in srgb, var(--acc) 16%, var(--card)); }
  .pw-tile-sec:disabled { opacity: .5; cursor: default; }
  .pw-tile-sec :global(.ic) { width: 13px; height: 13px; }
  .pw-text { margin: 0; font-size: 13px; line-height: 1.5; overflow-wrap: anywhere; }

  @container (max-width: 210px) {
    .pw-head small { display: none; }
  }
  @container (max-width: 260px) {
    .pw-tiles, .pw-tiles.compact { grid-template-columns: minmax(0, 1fr); }
  }
  /* Низкий виджет: только то, что помещается целиком, без обрезанных строк */
  @container (max-height: 160px) {
    .pw-head small { display: none; }
    .pw-blocks { gap: 6px; overflow: hidden; padding: 0; mask-image: none; -webkit-mask-image: none; }
    .pw-blocks > :global(:nth-child(n+4)) { display: none; }
    .pw-stat { display: flex; align-items: baseline; gap: 6px; }
    .pw-stat b { font-size: 20px; flex: none; max-width: 70%; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
    .pw-stat span { font-size: 12px; min-width: 0; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
    .pw-stat small, .pw-row small, .pw-sw small, .pw-tile-main small, .pw-tile-badge, .pw-tiles-h { display: none; }
    .pw-prog { gap: 3px; }
    .pw-list { gap: 0; }
    .pw-row { padding: 2px 0; font-size: 12px; border: 0; }
    .pw-row span { white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
    .pw-list:first-child .pw-row:nth-child(n+4), .pw-list:not(:first-child) .pw-row:nth-child(n+2) { display: none; }
    .pw-tiles, .pw-tiles.compact { gap: 6px; }
    .pw-tile { border-radius: 10px; }
    .pw-tile-main { display: flex; align-items: center; gap: 7px; padding: 6px 10px; }
    .pw-tile-top { display: contents; }
    .pw-tile-main b { font-size: 12.5px; flex: 1; min-width: 0; }
    .pw-tile-sec { height: 24px; min-width: 24px; margin-right: 6px; }
    .pw-text { display: -webkit-box; -webkit-box-orient: vertical; -webkit-line-clamp: 3; line-clamp: 3; overflow: hidden; font-size: 12.5px; line-height: 1.4; }
    .pw-text:not(:first-child) { -webkit-line-clamp: 1; line-clamp: 1; }
  }
  @container (max-height: 127px) {
    .pw-blocks > :global(:nth-child(n+3)) { display: none; }
  }
  @container (min-height: 340px) {
    .pw-blocks { gap: 12px; }
    .pw-stat, .pw-prog, .pw-sw { padding: 11px 14px; border-radius: 12px; background: var(--raise); border: 1px solid var(--soft-line); }
    .pw-list { gap: 8px; }
    .pw-row, .pw-row:last-child { padding: 9px 12px; border-radius: 11px; background: var(--raise); border: 1px solid var(--soft-line); }
  }
</style>
