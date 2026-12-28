<script module>
  import { api } from "#helpers/core.js";
  import { pullDown } from "#helpers/pullDown.js";

  let shared = null;
  let lastFetch = 0;
  let inflight = null;
  const listeners = new Set();

  function publish(next) {
    shared = next;
    for (const fn of listeners) fn(shared);
  }

  export async function refreshOutputs(force = false) {
    const now = Date.now();
    if (!force && now - lastFetch < 3500) return shared;
    if (inflight) return inflight;
    lastFetch = now;
    inflight = api("GET", "/api/audio-bridge/outputs")
      .then((res) => {
        if (res && typeof res === "object") publish(res);
        return shared;
      })
      .catch(() => shared)
      .finally(() => {
        inflight = null;
      });
    return inflight;
  }

  export function setSharedOutputs(next) {
    if (next && typeof next === "object") {
      lastFetch = Date.now();
      publish(next);
    }
  }

  export function subscribeOutputs(fn) {
    fn(shared);
    listeners.add(fn);
    return () => listeners.delete(fn);
  }
</script>

<script>
  import { onMount } from "svelte";
  import { toast } from "#helpers/core.js";
  import { subscribeMusic } from "#state/player.js";

  let { compact = false } = $props();
  let data = $state.raw(shared);
  let open = $state(false);
  let busyId = $state("");
  let stereoView = $state(false);
  let selectedPartnerId = $state("");
  let checkingAudio = $state(false);

  let outputs = $derived(Array.isArray(data?.outputs) ? data.outputs : []);
  let physicalOutputs = $derived(outputs.filter((o) => o.group !== "virtual"));
  let virtualOutputs = $derived(outputs.filter((o) => o.group === "virtual" && o.online));
  let physicalPeers = $derived(physicalOutputs.filter((o) => o.kind === "house"));
  let onlinePeers = $derived(physicalPeers.filter((o) => o.online));
  let activePhysicalStation = $derived(physicalOutputs.some((o) => o.kind === "station" && o.active));
  let activePhysicalPeers = $derived(physicalPeers.filter((o) => o.online && o.active));
  let showGroupHeaders = $derived(physicalOutputs.length > 0 && virtualOutputs.length > 0);
  let visible = $derived(Boolean(data?.available && (data?.online_count || 0) >= 2));
  let activeLabel = $derived(data?.active_label || data?.local_name || "Колонка");
  let localName = $derived(data?.local_name || "Колонка");
  let canAll = $derived((data?.online_count || 0) >= 2);
  let isFollower = $derived(Boolean(data?.is_follower));
  let leadName = $derived(data?.lead_name || "Ведущая колонка");
  let stereoSide = $derived(data?.stereo_side || "off");
  let activePartnerId = $derived(data?.stereo_partner_id || "");
  let stereoActive = $derived(stereoSide === "left" || stereoSide === "right");
  let stereoPartnerItem = $derived(
    stereoActive && activePartnerId
      ? physicalPeers.find((p) => p.house_id === activePartnerId) || null
      : null
  );
  let otherPhysicalOutputs = $derived(
    stereoPartnerItem
      ? physicalOutputs.filter((o) => o.kind !== "station" && o.house_id !== stereoPartnerItem.house_id)
      : physicalOutputs
  );
  let canMergeSelectedPair = $derived(
    !isFollower && !stereoActive && activePhysicalStation && activePhysicalPeers.length === 1
  );
  let mergeTargetPeer = $derived(canMergeSelectedPair ? activePhysicalPeers[0] : null);
  let syncVolume = $derived(Boolean(data?.sync_volume));
  let canStereo = $derived(Boolean(data?.can_stereo ?? (!isFollower && onlinePeers.length > 0)));
  let partnerId = $derived(
    onlinePeers.some((p) => p.house_id === selectedPartnerId)
      ? selectedPartnerId
      : activePartnerId && onlinePeers.some((p) => p.house_id === activePartnerId)
        ? activePartnerId
        : onlinePeers[0]?.house_id || ""
  );
  let partnerName = $derived(onlinePeers.find((p) => p.house_id === partnerId)?.label || "Вторая колонка");

  $effect(() => {
    if (!visible && open) {
      open = false;
      stereoView = false;
    }
  });
  $effect(() => {
    if (!canStereo && stereoView) stereoView = false;
  });

  onMount(() => {
    const unsub = subscribeOutputs((next) => { data = next; });
    const unsubMusic = subscribeMusic(() => { void refreshOutputs(false); });
    void refreshOutputs(true);
    return () => {
      unsub();
      unsubMusic();
    };
  });

  function portal(node) {
    document.body.appendChild(node);
    return {
      destroy() {
        node.remove();
      },
    };
  }

  function openSheet() {
    open = true;
    void refreshOutputs(true);
  }

  function closeSheet() {
    if (busyId || checkingAudio) return;
    open = false;
    stereoView = false;
  }

  function onKeydown(event) {
    if (open && event.key === "Escape") {
      event.preventDefault();
      closeSheet();
    }
  }

  async function sendPayload(payload, busyKey) {
    if (busyId) return;
    busyId = busyKey;
    try {
      const next = await api("POST", "/api/audio-bridge/output", payload);
      setSharedOutputs(next);
    } catch (err) {
      toast(err?.message || "Не удалось переключить устройство", true);
    } finally {
      busyId = "";
    }
  }

  async function toggleItem(item) {
    if (!item?.online || isFollower || busyId) return;
    await sendPayload({ toggle: item.id }, item.id);
  }

  async function setStereo(side, targetId = partnerId) {
    if (busyId || checkingAudio) return;
    if (side !== "off" && !targetId) {
      toast("Выберите вторую колонку для стереопары", true);
      return;
    }
    await sendPayload({ stereo: { partner_id: side === "off" ? "" : targetId, side } }, "__stereo_" + side);
  }

  async function mergeSelectedPair() {
    if (!mergeTargetPeer || busyId || checkingAudio) return;
    selectedPartnerId = mergeTargetPeer.house_id;
    await setStereo("left", mergeTargetPeer.house_id);
  }

  async function swapStereoSides() {
    if (!stereoPartnerItem || busyId || checkingAudio) return;
    const nextSide = stereoSide === "left" ? "right" : "left";
    await setStereo(nextSide, stereoPartnerItem.house_id);
  }

  async function toggleSyncVolume() {
    if (busyId || checkingAudio) return;
    await sendPayload({ sync_volume: !syncVolume }, "__sync_vol");
  }

  async function checkChannels() {
    const id = activePartnerId || partnerId;
    if (!id || busyId || checkingAudio) return;
    checkingAudio = true;
    try {
      const res = await api("POST", "/api/speaker/house", { op: "check_audio", id });
      toast(res?.answer || "Проверка каналов выполнена");
    } catch (err) {
      toast(err?.message || "Не удалось проверить каналы", true);
    } finally {
      checkingAudio = false;
    }
  }
</script>

<svelte:window onkeydown={onKeydown} />

{#snippet deviceRow(item)}
  <button
    class="op-row"
    class:op-offline={!item.online}
    class:active={item.active}
    type="button"
    role="checkbox"
    aria-checked={Boolean(item.active)}
    disabled={!item.online || isFollower || busyId === item.id}
    onclick={() => toggleItem(item)}>
    <span class="op-row-ic" aria-hidden="true">
      {#if item.kind === "station" || item.kind === "house"}
        <svg viewBox="0 0 24 24" fill="currentColor">
          <ellipse cx="12" cy="8.5" rx="8" ry="3.2" opacity="0.9"></ellipse>
          <path d="M4 8.5V15c0 1.9 3.6 3.5 8 3.5s8-1.6 8-3.5V8.5c-1.5 1.8-4.5 2.7-8 2.7s-6.5-.9-8-2.7z" opacity="0.72"></path>
        </svg>
      {:else}
        <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round">
          <rect x="3" y="4" width="18" height="12" rx="2.5"></rect>
          <path d="M8 20h8M12 16v4"></path>
        </svg>
      {/if}
    </span>
    <span class="op-row-text">
      <span class="op-row-label-line">
        <span class="op-row-label">{item.label}</span>
        {#if item.channel === "L" || item.channel === "R"}
          <span class="op-ch-badge" aria-label={item.channel === "L" ? "Левый канал" : "Правый канал"}>{item.channel}</span>
        {/if}
      </span>
      <span class="op-row-sub">
        {#if !item.online}
          не в сети
        {:else if item.sub}
          {item.sub}
        {/if}
      </span>
    </span>
    <span class="op-checkbox" class:checked={item.active} aria-hidden="true">
      {#if item.active}
        <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="3" stroke-linecap="round" stroke-linejoin="round">
          <polyline points="20 6 9 17 4 12"></polyline>
        </svg>
      {/if}
    </span>
  </button>
{/snippet}

{#if visible}
  {#if compact}
    <button class="op-pill" type="button" onclick={openSheet} aria-haspopup="dialog" aria-expanded={open}
      title="Выбрать колонки для вывода музыки">
      <svg class="op-ic" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
        <path d="M2 16.1A5 5 0 0 1 5.9 20M2 12.05A9 9 0 0 1 9.95 20M2 8V6a2 2 0 0 1 2-2h16a2 2 0 0 1 2 2v12a2 2 0 0 1-2 2h-6"></path>
        <line x1="2" y1="20" x2="2.01" y2="20"></line>
      </svg>
      <span class="op-prefix">Куда играет:</span>
      <span class="op-name">{activeLabel}</span>
      <svg class="op-chev" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
        <polyline points="6 9 12 15 18 9"></polyline>
      </svg>
    </button>
  {:else}
    <button class="cbtn" type="button" onclick={openSheet} aria-haspopup="dialog" aria-expanded={open}
      data-tip="Выбрать колонки для вывода музыки" aria-label="Выбрать колонки для вывода музыки">
      <svg class="ic" viewBox="0 0 24 24" aria-hidden="true">
        <path d="M2 16.1A5 5 0 0 1 5.9 20M2 12.05A9 9 0 0 1 9.95 20M2 8V6a2 2 0 0 1 2-2h16a2 2 0 0 1 2 2v12a2 2 0 0 1-2 2h-6"></path>
        <line x1="2" y1="20" x2="2.01" y2="20"></line>
      </svg>
      <span>{activeLabel}</span>
    </button>
  {/if}
{/if}

{#if open}
  <div class="op-backdrop" use:portal role="presentation" onclick={(e) => { if (e.target === e.currentTarget) closeSheet(); }}>
    <div class="op-sheet" role="dialog" aria-modal="true" aria-labelledby="op-sheet-title">
      <div class="op-top" use:pullDown={{ tab: ".op-handle", close: closeSheet }}>
        <div class="op-handle" aria-hidden="true"></div>
        <h3 class="op-title" id="op-sheet-title">Выберите устройство</h3>
      </div>

      <div class="op-presets" class:single={!canStereo}>
        <button
          class="op-preset"
          class:active={data?.all_active && !stereoView}
          type="button"
          disabled={!canAll || isFollower || Boolean(busyId)}
          onclick={() => { stereoView = false; void sendPayload({ target: "all" }, "__all"); }}>
          Все колонки
        </button>
        {#if canStereo}
          <button
            class="op-preset"
            class:active={stereoActive || stereoView}
            type="button"
            disabled={Boolean(busyId) || checkingAudio}
            onclick={() => { stereoView = !stereoView; }}>
            {stereoActive ? "Стереопара · L/R" : "Стереопара"}
          </button>
        {/if}
      </div>

      {#if isFollower}
        <div class="op-follower-banner">
          <span class="op-follower-text">Ведомая колонка в паре с «{leadName}»</span>
          <button
            class="op-follower-btn"
            type="button"
            disabled={Boolean(busyId)}
            onclick={() => sendPayload({ leave_follower: true }, "__leave")}>
            Отключиться от пары
          </button>
        </div>
      {/if}

      {#if stereoView}
        <div class="op-stereo-panel">
          <div class="op-stereo-head">Стереопара (2 колонки · L/R)</div>
          <p class="op-stereo-hint">Одна колонка играет левый канал, другая правый. Если выбрать три колонки и больше, все играют одинаково.</p>

          {#if onlinePeers.length > 1}
            <div class="op-group-label">Вторая колонка</div>
            <div class="op-partner-chips" role="radiogroup" aria-label="Вторая колонка для стереопары">
              {#each onlinePeers as p (p.house_id)}
                <button
                  class="op-chip"
                  class:active={partnerId === p.house_id}
                  type="button"
                  role="radio"
                  aria-checked={partnerId === p.house_id}
                  disabled={Boolean(busyId)}
                  onclick={() => { selectedPartnerId = p.house_id; }}>
                  {p.label}
                </button>
              {/each}
            </div>
          {/if}

          <div class="op-list" role="group" aria-label="Режим стереопары">
            <button
              class="op-stereo-row"
              class:active={stereoSide === "left" && activePartnerId === partnerId}
              type="button"
              disabled={!partnerId || Boolean(busyId)}
              onclick={() => setStereo("left")}>
              <span class="op-stereo-pair">
                <span class="op-ch-badge">L</span>
                <span class="op-stereo-name">{localName}</span>
                <span class="op-stereo-plus">+</span>
                <span class="op-ch-badge">R</span>
                <span class="op-stereo-name">{partnerName}</span>
              </span>
              <span class="op-radio" class:checked={stereoSide === "left" && activePartnerId === partnerId} aria-hidden="true"></span>
            </button>
            <button
              class="op-stereo-row"
              class:active={stereoSide === "right" && activePartnerId === partnerId}
              type="button"
              disabled={!partnerId || Boolean(busyId)}
              onclick={() => setStereo("right")}>
              <span class="op-stereo-pair">
                <span class="op-ch-badge">R</span>
                <span class="op-stereo-name">{localName}</span>
                <span class="op-stereo-plus">+</span>
                <span class="op-ch-badge">L</span>
                <span class="op-stereo-name">{partnerName}</span>
              </span>
              <span class="op-radio" class:checked={stereoSide === "right" && activePartnerId === partnerId} aria-hidden="true"></span>
            </button>
            <button
              class="op-stereo-row"
              class:active={stereoSide === "both" && activePartnerId === partnerId}
              type="button"
              disabled={!partnerId || Boolean(busyId)}
              onclick={() => setStereo("both")}>
              <span class="op-stereo-name">Обе колонки (обычное стерео)</span>
              <span class="op-radio" class:checked={stereoSide === "both" && activePartnerId === partnerId} aria-hidden="true"></span>
            </button>
          </div>

          <div class="op-list">
            <button
              class="op-row"
              type="button"
              role="switch"
              aria-checked={syncVolume}
              disabled={Boolean(busyId) || checkingAudio}
              onclick={toggleSyncVolume}>
              <span class="op-row-text">
                <span class="op-row-label">Синхронизация громкости</span>
                <span class="op-row-sub">Общая громкость с кнопок, голоса и панели</span>
              </span>
              <span class="op-checkbox" class:checked={syncVolume} aria-hidden="true">
                {#if syncVolume}
                  <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="3" stroke-linecap="round" stroke-linejoin="round">
                    <polyline points="20 6 9 17 4 12"></polyline>
                  </svg>
                {/if}
              </span>
            </button>
          </div>

          {#if stereoSide !== "off"}
            <div class="op-stereo-actions">
              <button
                class="op-action-btn"
                type="button"
                disabled={Boolean(busyId) || checkingAudio}
                onclick={checkChannels}>
                {checkingAudio ? "Проверяю…" : "Проверить каналы"}
              </button>
              <button
                class="op-action-btn danger"
                type="button"
                disabled={Boolean(busyId) || checkingAudio}
                onclick={() => setStereo("off")}>
                Отключить пару
              </button>
            </div>
          {/if}
        </div>
      {:else}
        <div class="op-groups">
          {#if physicalOutputs.length > 0}
            {#if showGroupHeaders}
              <div class="op-group-label">Колонки в доме</div>
            {/if}

            {#if stereoPartnerItem}
              <div class="op-merged-card" role="group" aria-label="Стереопара">
                <div class="op-merged-top">
                  <span class="op-row-ic" aria-hidden="true">
                    <svg viewBox="0 0 24 24" fill="currentColor">
                      <ellipse cx="8" cy="9" rx="4.5" ry="2" opacity="0.9"></ellipse>
                      <path d="M3.5 9v5.5c0 1.2 2 2.2 4.5 2.2s4.5-1 4.5-2.2V9c-.9 1-2.6 1.6-4.5 1.6S4.4 10 3.5 9z" opacity="0.7"></path>
                      <ellipse cx="16" cy="9" rx="4.5" ry="2" opacity="0.9"></ellipse>
                      <path d="M11.5 9v5.5c0 1.2 2 2.2 4.5 2.2s4.5-1 4.5-2.2V9c-.9 1-2.6 1.6-4.5 1.6s-3.6-.6-4.5-1.6z" opacity="0.7"></path>
                    </svg>
                  </span>
                  <div class="op-row-text">
                    <div class="op-merged-title">
                      <span class="op-ch-badge">{stereoSide === "left" ? "L" : "R"}</span>
                      <span class="op-merged-name">{localName}</span>
                      <span class="op-stereo-plus">+</span>
                      <span class="op-ch-badge">{stereoSide === "left" ? "R" : "L"}</span>
                      <span class="op-merged-name">{stereoPartnerItem.label}</span>
                    </div>
                    <span class="op-row-sub">стереопара · синхронно</span>
                  </div>
                </div>
                <div class="op-merged-actions">
                  <button
                    class="op-action-btn"
                    type="button"
                    disabled={Boolean(busyId) || checkingAudio}
                    onclick={swapStereoSides}>
                    Поменять L ↔ R
                  </button>
                  <button
                    class="op-action-btn danger"
                    type="button"
                    disabled={Boolean(busyId) || checkingAudio}
                    onclick={() => setStereo("off", stereoPartnerItem.house_id)}>
                    Разъединить стереопару
                  </button>
                </div>
              </div>
            {/if}

            {#if otherPhysicalOutputs.length > 0}
              <div class="op-list" role="group" aria-label="Физические колонки в доме">
                {#each otherPhysicalOutputs as item (item.id)}
                  {@render deviceRow(item)}
                {/each}
              </div>
            {/if}

            {#if mergeTargetPeer}
              <button
                class="op-merge-btn"
                type="button"
                disabled={Boolean(busyId) || checkingAudio}
                onclick={mergeSelectedPair}>
                <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
                  <circle cx="8" cy="12" r="4"></circle>
                  <circle cx="16" cy="12" r="4"></circle>
                </svg>
                <span>Объединить в стереопару ({localName} + {mergeTargetPeer.label})</span>
              </button>
            {/if}
          {/if}

          {#if virtualOutputs.length > 0}
            {#if showGroupHeaders}
              <div class="op-group-label">Виртуальные колонки</div>
            {/if}
            <div class="op-list" role="group" aria-label="Виртуальные колонки">
              {#each virtualOutputs as item (item.id)}
                {@render deviceRow(item)}
              {/each}
            </div>
          {/if}
        </div>
      {/if}

      {#if stereoView}
        <div class="op-footer-row">
          <button class="op-done secondary" type="button" disabled={Boolean(busyId) || checkingAudio} onclick={() => { stereoView = false; }}>Назад к колонкам</button>
          <button class="op-done" type="button" onclick={closeSheet}>Готово</button>
        </div>
      {:else}
        <button class="op-done" type="button" onclick={closeSheet}>Готово</button>
      {/if}
    </div>
  </div>
{/if}

<style>
  .op-pill {
    display: inline-flex;
    align-items: center;
    gap: 7px;
    width: 100%;
    min-width: 0;
    padding: 8px 12px;
    border-radius: 12px;
    border: 1px solid var(--soft-line);
    background: var(--raise);
    color: var(--fg);
    font: inherit;
    font-size: 12.5px;
    font-weight: 550;
    cursor: pointer;
    transition: background 0.14s, border-color 0.14s;
  }
  .op-pill:hover {
    background: var(--raise2);
    border-color: var(--line2);
  }
  :global(.np:has(img.ok)) .op-pill {
    border-color: #ffffff24;
    background: #0f101480;
    color: #ffffffdf;
  }
  :global(.np:has(img.ok)) .op-pill:hover {
    background: #1b1d24a8;
    border-color: #ffffff38;
  }
  :global(.np:has(img.ok)) .op-prefix {
    color: #ffffff96;
  }
  .op-ic {
    width: 15px;
    height: 15px;
    flex-shrink: 0;
    opacity: 0.85;
  }
  .op-prefix {
    color: var(--fg2);
    flex-shrink: 0;
  }
  .op-name {
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    font-weight: 650;
  }
  .op-chev {
    width: 15px;
    height: 15px;
    margin-left: auto;
    flex-shrink: 0;
    opacity: 0.7;
  }

  .op-backdrop {
    position: fixed;
    inset: 0;
    z-index: 9999;
    background: rgba(0, 0, 0, 0.62);
    backdrop-filter: blur(5px);
    display: flex;
    align-items: flex-end;
    justify-content: center;
    padding: 16px;
  }
  @media (min-width: 640px) {
    .op-backdrop {
      align-items: center;
    }
  }

  .op-sheet {
    width: 100%;
    max-width: 420px;
    max-height: 85vh;
    overflow-y: auto;
    background: var(--card);
    border: 1px solid var(--soft-line);
    border-radius: 26px;
    padding: 12px 16px 16px;
    box-shadow: 0 24px 64px rgba(0, 0, 0, 0.38);
    color: var(--fg);
    font-family: inherit;
    display: flex;
    flex-direction: column;
    gap: 12px;
  }
  /* Язычок с названием: за него шторку тянут вниз. */
  .op-top {
    flex: none;
    margin: -12px -16px 0;
    padding-top: 18px;
  }
  .op-handle { display: none; }
  @media (pointer: coarse) and (max-width: 639px), (pointer: coarse) and (max-height: 500px) {
    .op-top { padding-top: 0; touch-action: none; user-select: none; }
    .op-handle { display: grid; place-items: center; height: 28px; }
    .op-handle::before { content: ""; width: 40px; height: 5px; border-radius: 999px; background: var(--line3); transition: background 0.15s; }
    .op-top:active .op-handle::before { background: var(--fg3); }
  }
  .op-title {
    margin: 0;
    text-align: center;
    font-size: 20px;
    font-weight: 700;
    letter-spacing: -0.01em;
    color: var(--fg);
  }
  .op-presets {
    display: grid;
    grid-template-columns: 1fr 1fr;
    gap: 8px;
  }
  .op-presets.single {
    grid-template-columns: 1fr;
  }
  .op-follower-banner {
    display: flex;
    flex-direction: column;
    gap: 8px;
    padding: 11px 13px;
    border-radius: 14px;
    background: var(--raise);
    border: 1px solid var(--soft-line);
  }
  .op-follower-text {
    font-size: 13px;
    color: var(--fg);
    font-weight: 550;
  }
  .op-follower-btn {
    align-self: flex-start;
    padding: 7px 12px;
    border-radius: 10px;
    border: 1px solid color-mix(in srgb, var(--bad) 45%, transparent);
    background: var(--bad-soft);
    color: var(--bad);
    font: inherit;
    font-size: 12.5px;
    font-weight: 600;
    cursor: pointer;
  }
  .op-follower-btn:disabled {
    opacity: 0.45;
    cursor: not-allowed;
  }
  .op-stereo-panel {
    display: flex;
    flex-direction: column;
    gap: 10px;
  }
  .op-stereo-head {
    font-size: 14.5px;
    font-weight: 650;
    color: var(--fg);
  }
  .op-stereo-hint {
    margin: -4px 0 0;
    font-size: 12px;
    line-height: 1.4;
    color: var(--fg2);
  }
  .op-partner-chips {
    display: flex;
    flex-wrap: wrap;
    gap: 6px;
  }
  .op-chip {
    padding: 6px 11px;
    border-radius: 999px;
    border: 1px solid var(--soft-line);
    background: var(--raise);
    color: var(--fg);
    font: inherit;
    font-size: 12.5px;
    font-weight: 550;
    cursor: pointer;
  }
  .op-chip.active {
    background: var(--acc);
    color: var(--on-acc);
    border-color: var(--acc);
  }
  .op-stereo-row {
    width: 100%;
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 10px;
    padding: 13px 15px;
    border: 0;
    background: transparent;
    color: var(--fg);
    font: inherit;
    text-align: left;
    cursor: pointer;
  }
  .op-stereo-row + .op-stereo-row {
    border-top: 1px solid var(--soft-line);
  }
  .op-stereo-row:hover:not(:disabled) {
    background: color-mix(in srgb, var(--fg) 6%, transparent);
  }
  .op-stereo-row:disabled {
    opacity: 0.45;
    cursor: not-allowed;
  }
  .op-stereo-pair {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    min-width: 0;
    flex-wrap: wrap;
  }
  .op-stereo-name {
    font-size: 14px;
    font-weight: 600;
  }
  .op-stereo-plus {
    font-size: 13px;
    color: var(--fg3);
  }
  .op-ch-badge {
    display: inline-grid;
    place-items: center;
    min-width: 19px;
    height: 19px;
    padding: 0 5px;
    border-radius: 6px;
    background: var(--raise2);
    color: var(--fg);
    font-size: 11px;
    font-weight: 700;
    line-height: 1;
    flex-shrink: 0;
  }
  .op-radio {
    width: 18px;
    height: 18px;
    border-radius: 999px;
    border: 2px solid var(--line3);
    flex-shrink: 0;
    position: relative;
  }
  .op-radio.checked {
    border-color: var(--acc);
  }
  .op-radio.checked::after {
    content: "";
    position: absolute;
    inset: 3px;
    border-radius: 999px;
    background: var(--acc);
  }
  .op-stereo-actions {
    display: grid;
    grid-template-columns: 1fr 1fr;
    gap: 8px;
  }
  .op-action-btn {
    padding: 9px 10px;
    border-radius: 12px;
    border: 1px solid var(--soft-line);
    background: var(--raise);
    color: var(--fg);
    font: inherit;
    font-size: 13px;
    font-weight: 600;
    cursor: pointer;
  }
  .op-action-btn.danger {
    border-color: color-mix(in srgb, var(--bad) 40%, transparent);
    background: var(--bad-soft);
    color: var(--bad);
  }
  .op-action-btn:disabled {
    opacity: 0.45;
    cursor: not-allowed;
  }
  .op-row-label-line {
    display: flex;
    align-items: center;
    gap: 6px;
    min-width: 0;
  }
  .op-footer-row {
    display: grid;
    grid-template-columns: 1fr 1fr;
    gap: 8px;
  }
  .op-done.secondary {
    background: var(--raise);
    color: var(--fg);
  }
  .op-merged-card {
    background: var(--raise);
    border: 1px solid var(--soft-line);
    border-radius: 18px;
    padding: 13px 14px;
    display: flex;
    flex-direction: column;
    gap: 11px;
  }
  .op-merged-top {
    display: flex;
    align-items: center;
    gap: 12px;
  }
  .op-merged-title {
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    gap: 6px;
  }
  .op-merged-name {
    font-size: 14.5px;
    font-weight: 650;
    color: var(--fg);
  }
  .op-merged-actions {
    display: grid;
    grid-template-columns: 1fr 1.35fr;
    gap: 8px;
  }
  .op-merge-btn {
    width: 100%;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    gap: 8px;
    padding: 10px 12px;
    border-radius: 14px;
    border: 1px solid var(--soft-line);
    background: var(--raise);
    color: var(--fg);
    font: inherit;
    font-size: 13px;
    font-weight: 600;
    cursor: pointer;
    transition: background 0.12s, border-color 0.12s;
  }
  .op-merge-btn:hover:not(:disabled) {
    background: var(--raise2);
    border-color: var(--line2);
  }
  .op-merge-btn:disabled {
    opacity: 0.45;
    cursor: not-allowed;
  }
  .op-merge-btn svg {
    width: 18px;
    height: 18px;
    flex-shrink: 0;
  }
  .op-preset {
    padding: 9px 10px;
    border-radius: 12px;
    border: 1px solid var(--soft-line);
    background: var(--raise);
    color: var(--fg);
    font: inherit;
    font-size: 13px;
    font-weight: 600;
    cursor: pointer;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    transition: background 0.12s, border-color 0.12s;
  }
  .op-preset:hover:not(:disabled) {
    background: var(--raise2);
  }
  .op-preset.active {
    background: var(--acc);
    color: var(--on-acc);
    border-color: var(--acc);
  }
  .op-preset:disabled {
    opacity: 0.45;
    cursor: not-allowed;
  }
  .op-groups {
    display: flex;
    flex-direction: column;
    gap: 8px;
  }
  .op-group-label {
    font-size: 11.5px;
    font-weight: 600;
    text-transform: uppercase;
    letter-spacing: 0.04em;
    color: var(--fg3);
    padding: 4px 6px 0;
  }
  .op-list {
    background: var(--raise);
    border-radius: 18px;
    overflow: hidden;
  }
  .op-row {
    width: 100%;
    display: flex;
    align-items: center;
    gap: 13px;
    padding: 13px 15px;
    border: 0;
    background: transparent;
    color: var(--fg);
    font: inherit;
    text-align: left;
    cursor: pointer;
    transition: background 0.12s;
  }
  .op-row + .op-row {
    border-top: 1px solid var(--soft-line);
  }
  .op-row:hover:not(:disabled) {
    background: color-mix(in srgb, var(--fg) 6%, transparent);
  }
  .op-row.op-offline {
    color: var(--fg3);
    cursor: not-allowed;
  }
  .op-row-ic {
    width: 24px;
    height: 24px;
    display: grid;
    place-items: center;
    flex-shrink: 0;
    opacity: 0.9;
  }
  .op-row.op-offline .op-row-ic {
    opacity: 0.5;
  }
  .op-row-ic svg {
    width: 21px;
    height: 21px;
  }
  .op-row-text {
    display: flex;
    flex-direction: column;
    gap: 1px;
    min-width: 0;
    flex: 1;
  }
  .op-row-label {
    font-size: 15.5px;
    font-weight: 600;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .op-row-sub {
    font-size: 12px;
    color: var(--fg2);
  }
  .op-checkbox {
    width: 22px;
    height: 22px;
    border-radius: 7px;
    border: 2px solid var(--line3);
    display: grid;
    place-items: center;
    flex-shrink: 0;
    transition: background 0.12s, border-color 0.12s;
  }
  .op-checkbox.checked {
    background: var(--acc);
    border-color: var(--acc);
    color: var(--on-acc);
  }
  .op-checkbox svg {
    width: 14px;
    height: 14px;
  }
  .op-done {
    width: 100%;
    padding: 12px;
    border-radius: 14px;
    border: 0;
    background: var(--raise2);
    color: var(--fg);
    font: inherit;
    font-size: 15px;
    font-weight: 650;
    cursor: pointer;
  }
  .op-done:hover {
    background: color-mix(in srgb, var(--fg) 14%, var(--raise));
  }
</style>
