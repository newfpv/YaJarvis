<script>
  import { onMount, tick } from "svelte";
  import { icon } from "#helpers/core.js";
  import { speaker } from "#state/panelState.js";
  import {
    music,
    musicData,
    musicLibrary,
    isStation,
    subscribeMusic,
    youtubeLibrary,
  } from "#state/player.js";
  import PlayerQueue from "./PlayerQueue/PlayerQueue.svelte";
  import NowPlaying from "./NowPlaying/NowPlaying.svelte";
  import YouTubeSearch from "./YouTubeSearch/YouTubeSearch.svelte";
  import YouTubeLibrary from "./YouTubeLibrary/YouTubeLibrary.svelte";
  import PluginLibrary from "./PluginLibrary/PluginLibrary.svelte";

  const storageKey = "yajarvis-media-library-source";

  let mode = $state("queue");
  let libraryMounted = $state(false);
  let query = $state("");
  let treeFilter = $state("");
  let sources = $state.raw([]);
  let picked = $state("");
  let userPicked = false;
  let searchPicked = $state("");
  let lastConfigured = "";
  let musicState = $state.raw(null);
  let libraries = $state({});
  let libTabs = $state({});
  let libPlaylists = $state({});
  let navSeq = 0;
  let detail = $state();

  async function revealMobileDetail(targetMode) {
    if (!matchMedia("(max-width: 860px)").matches) return;
    await tick();
    if (mode === targetMode) detail?.scrollIntoView({
      block: targetMode === "queue" ? "start" : "center",
      behavior: "instant",
    });
  }
  let qbarBusy = $state(false);
  const preloaded = new Set();

  let configuredSource = $derived(($speaker?.settings?.music_source || "").trim());
  let current = $derived(
    (!userPicked && configuredSource && sources.find((s) => s.id === configuredSource))
      || (!userPicked && musicState?.preferred && sources.find((s) => s.id === musicState.preferred))
      || sources.find((s) => s.id === picked)
      || (musicState?.preferred && sources.find((s) => s.id === musicState.preferred))
      || sources.find((s) => s.id === "yandex-music")
      || sources[0],
  );
  let ytSignedIn = $derived(
    Boolean(
      $speaker?.youtube?.plugin
        && ($speaker?.youtube?.account?.signed_in || $speaker?.youtube?.set),
    ),
  );
  let yandexActive = $derived(musicState?.source === "yandex");
  let station = $derived((musicState?.playing || musicState?.paused) && isStation(musicState));
  let queueName = $derived(station ? "Станции" : "Очередь");
  let queueNext = $derived(yandexActive ? [] : musicState?.next || []);
  let queueCount = $derived(yandexActive ? 0 : Math.max(musicState?.queue || 0, queueNext.length));
  let searchAll = $state(false);
  let all = $derived(searchAll && sources.length > 1);
  // Просмотр чужой медиатеки не меняет сервис поиска: он остаётся основным, пока его не сменили в самом поиске.
  let searchCurrent = $derived(
    sources.find((s) => s.id === searchPicked)
      || sources.find((s) => s.id === configuredSource)
      || sources.find((s) => s.id === musicState?.preferred)
      || current,
  );
  let searchSource = $derived(all ? { id: "all", name: "Все" } : searchCurrent);
  let needle = $derived(treeFilter.trim().toLowerCase());

  onMount(() => {
    try {
      picked = localStorage.getItem(storageKey) || "";
    } catch {}
    void musicData();
    return subscribeMusic((snapshot) => {
      musicState = snapshot;
      if (!snapshot) return;
      const list = snapshot.sources?.length
        ? snapshot.sources
        : $speaker?.youtube?.plugin
          ? [{ id: "youtube", name: "YouTube" }]
          : [];
      if (JSON.stringify(list) !== JSON.stringify(sources)) sources = list;
    });
  });

  $effect(() => {
    if (!ytSignedIn) preloaded.delete("youtube");
    for (const src of sources) {
      if (src.id === "youtube") {
        if (ytSignedIn && !preloaded.has("youtube")) {
          preloaded.add("youtube");
          void youtubeLibrary(false)
            .then((data) => {
              if (data && !data.error) {
                recordLibrary("youtube", {
                  playlists: data.playlists || [],
                  likedCount: data.liked_total ?? (data.liked || []).length,
                });
              }
            })
            .catch(() => {});
        }
      } else if (!preloaded.has(src.id)) {
        preloaded.add(src.id);
        void musicLibrary(src.id, false)
          .then((data) => {
            if (data && !data.error) {
              recordLibrary(src.id, normalizeLibrary(data));
            }
          })
          .catch(() => {});
      }
    }
  });

  function normalizeLibrary(data) {
    const rawPlaylists = data?.playlists || data?.items || [];
    const likedCount = typeof data?.liked_total === "number"
      ? data.liked_total
      : Array.isArray(data?.liked)
        ? data.liked.length
      : typeof data?.liked_count === "number"
        ? data.liked_count
        : 0;
    const hasLiked = Boolean(
      data?.liked === true
        || (Array.isArray(data?.liked) && data.liked.length > 0)
        || typeof data?.liked_total === "number"
        || typeof data?.liked_count === "number"
        || rawPlaylists.some((pl) => pl.Liked),
    );
    const sections = (data?.sections || data?.mixes || [])
      .map((s) => ({
        id: String(s?.id ?? s?.ID ?? "").trim(),
        label: String(s?.label ?? s?.title ?? s?.Title ?? s?.id ?? "").trim(),
        icon: s?.icon || "",
        kind: s?.kind || (s?.query ? "mix" : "playlist"),
        count: s?.count ?? s?.Count ?? null,
        query: s?.query || "",
      }))
      .filter((s) => s.id && s.label);
    return {
      playlists: rawPlaylists.filter((pl) => !pl.Liked),
      hasLiked,
      likedCount,
      albums: data?.albums || [],
      artists: data?.artists || [],
      folderTree: data?.folder_tree?.version === 1 && data.folder_tree.root?.ID ? data.folder_tree : null,
      sections,
    };
  }

  $effect(() => {
    const configured = configuredSource;
    if (configured !== lastConfigured) {
      lastConfigured = configured;
      userPicked = false;
      picked = configured;
      searchPicked = "";
    }
  });

  function pick(id) {
    userPicked = true;
    picked = id;
    try {
      localStorage.setItem(storageKey, id);
    } catch {}
  }

  function pickSearch(id) {
    searchAll = false;
    searchPicked = id;
    if (!configuredSource) pick(id);
  }

  function recordLibrary(sourceId, info) {
    libraries = { ...libraries, [sourceId]: info };
  }

  function openLibrary(sourceId, tab, playlist = null) {
    pick(sourceId);
    mode = "library";
    libraryMounted = true;
    libTabs = { ...libTabs, [sourceId]: tab };
    libPlaylists = {
      ...libPlaylists,
      [sourceId]: { key: `${sourceId}:${tab}:${playlist?.ID || ""}:${++navSeq}`, playlist },
    };
    if (tab === "wave") void revealMobileDetail("library");
  }

  function openMobileLibrary() {
    mode = "library";
    libraryMounted = true;
  }

  function selectTreePlaylist(sourceId, playlist) {
    libPlaylists = {
      ...libPlaylists,
      [sourceId]: { key: `${sourceId}:pl:${playlist?.ID || ""}:${++navSeq}`, playlist },
    };
  }

  function isLibActive(sourceId, tab) {
    if (mode !== "library" || current?.id !== sourceId) return false;
    const defaultTab = sourceId === "yandex-music" ? "wave" : sourceId === "youtube" ? "liked" : "playlists";
    const activeTab = libTabs[sourceId] || defaultTab;
    const pl = libPlaylists[sourceId]?.playlist;
    return activeTab === tab
      && (!pl || (tab === "liked" && pl.ID === "liked") || (tab.startsWith("section:") && pl.ID === tab.slice(8)));
  }

  function isPlaylistActive(sourceId, playlistId) {
    return (
      mode === "library"
      && current?.id === sourceId
      && libPlaylists[sourceId]?.playlist?.ID === playlistId
    );
  }

  function matchesTree(label) {
    return !needle || String(label || "").toLowerCase().includes(needle);
  }

  function playQueued(track, index) {
    if (!track?.ID || qbarBusy) return;
    qbarBusy = true;
    const explicitSource = track?.source && track.source !== "yandex"
      ? track.source
      : musicState?.source && musicState.source !== "yandex"
        ? musicState.source
        : undefined;
    const via = explicitSource ? { source: explicitSource } : {};
    void (async () => {
      try {
        if (musicState?.can_reorder || explicitSource === "yandex-music") {
          await music({ action: "queue_play", index, expected: track.ID, ...via });
          return;
        }
        const removeAfterPlay = !station;
        const ok = await music({
          action: "id",
          ...via,
          query: track.ID,
          title: track.Title || "",
          author: track.Author || "",
        });
        if (ok && removeAfterPlay && !station && musicState?.next?.[index]?.ID === track.ID) {
          await music({ action: "unqueue", index, ...via });
        }
      } finally {
        qbarBusy = false;
      }
    })();
  }
</script>

<header class="ph">
  <h1>Плеер</h1>
</header>

<div class="player-workspace">
  <aside class="player-current"><NowPlaying /></aside>

  <nav class="section-pills dj-mtabs" aria-label="Разделы плеера">
    <button type="button" class:on={mode === "queue"} aria-pressed={mode === "queue"} aria-label={queueName} onclick={() => (mode = "queue")}>
      {queueName}{#if queueCount} <small>{queueCount}</small>{/if}
    </button>
    <button type="button" class:on={mode === "search"} aria-pressed={mode === "search"} onclick={() => (mode = "search")}>Поиск</button>
    <button type="button" class:on={mode === "library"} aria-pressed={mode === "library"} onclick={openMobileLibrary}>Мои треки</button>
  </nav>

  <div class="dj-split">
    <aside class={["dj-tree", { "mobile-hide": mode !== "library" }]} aria-label="Источники и медиатека">
      <label class="dj-filter">
        <span class="dj-filter-ic" aria-hidden="true">{@html icon("search")}</span>
        <input type="search" bind:value={treeFilter} placeholder="Быстрый фильтр...">
        {#if treeFilter}
          <button type="button" class="dj-clear" aria-label="Очистить фильтр" onclick={() => (treeFilter = "")}>
            {@html icon("x")}
          </button>
        {/if}
      </label>

      <button type="button" class={["dj-item", { on: mode === "queue" }]} aria-label={queueName} onclick={() => (mode = "queue")}>
        <span class="dj-ico" aria-hidden="true">{@html icon("list")}</span>
        <span class="dj-name">{queueName}</span>
        {#if queueCount}<small>{queueCount}</small>{/if}
      </button>

      <button type="button" class={["dj-item", { on: mode === "search" }]} onclick={() => (mode = "search")}>
        <span class="dj-ico" aria-hidden="true">{@html icon("search")}</span>
        <span class="dj-name">Поиск музыки</span>
        {#if searchSource}<small>{searchSource.name || searchSource.id}</small>{/if}
      </button>

      {#if needle}
        <button
          type="button"
          class="dj-item dj-find-btn"
          onclick={() => {
            query = treeFilter.trim();
            mode = "search";
          }}
        >
          <span class="dj-ico" aria-hidden="true">{@html icon("play", "solid")}</span>
          <span class="dj-name">Найти «{treeFilter.trim()}»</span>
        </button>
      {/if}

      {#each sources as src (src.id)}
        {@const lib = libraries[src.id]}
        {@const playlists = (lib?.playlists || []).filter((pl) => matchesTree(pl.Title))}
        <div class="dj-group">
          <div class="dj-lbl">{src.name || src.id}</div>

          {#if src.id === "yandex-music"}
            {#if matchesTree("Мне нравится")}
              <button type="button" class={["dj-item", { on: isLibActive(src.id, "liked") }]} data-tree-item="liked"
                onclick={() => openLibrary(src.id, "liked", { ID: "liked", Title: "Мне нравится" })}>
                <span class="dj-ico" aria-hidden="true">{@html icon("heart")}</span>
                <span class="dj-name">Мне нравится</span>
              </button>
            {/if}
            {#if matchesTree("Моя волна")}
              <button type="button" class={["dj-item", { on: isLibActive(src.id, "wave") }]} data-tree-item="wave"
                onclick={() => openLibrary(src.id, "wave")}>
                <span class="dj-ico" aria-hidden="true">{@html icon("radio")}</span>
                <span class="dj-name">Моя волна</span>
              </button>
            {/if}
            {#if matchesTree("Плейлисты") || playlists.length}
              <button type="button" class={["dj-item", { on: isLibActive(src.id, "playlists") }]} data-tree-item="playlists"
                onclick={() => openLibrary(src.id, "playlists")}>
                <span class="dj-ico" aria-hidden="true">{@html icon("music")}</span>
                <span class="dj-name">Плейлисты</span>
                {#if lib?.playlists?.length}<small>{lib.playlists.length}</small>{/if}
              </button>
            {/if}
            {#if needle}
              {#each playlists.slice(0, 24) as pl (pl.ID)}
                <button type="button" class={["dj-item", "dj-sub", { on: isPlaylistActive(src.id, pl.ID) }]}
                  onclick={() => openLibrary(src.id, "playlists", pl)}>
                  <span class="dj-dot" aria-hidden="true"></span>
                  <span class="dj-name">{pl.Title}</span>
                  {#if pl.Count}<small>{pl.Count}</small>{/if}
                </button>
              {/each}
            {/if}
            {#if matchesTree("Альбомы")}
              <button type="button" class={["dj-item", { on: isLibActive(src.id, "albums") }]} data-tree-item="albums"
                onclick={() => openLibrary(src.id, "albums")}>
                <span class="dj-ico" aria-hidden="true">{@html icon("music")}</span>
                <span class="dj-name">Альбомы</span>
                {#if lib?.albums?.length}<small>{lib.albums.length}</small>{/if}
              </button>
            {/if}
            {#if matchesTree("Исполнители")}
              <button type="button" class={["dj-item", { on: isLibActive(src.id, "artists") }]} data-tree-item="artists"
                onclick={() => openLibrary(src.id, "artists")}>
                <span class="dj-ico" aria-hidden="true">{@html icon("mic")}</span>
                <span class="dj-name">Исполнители</span>
                {#if lib?.artists?.length}<small>{lib.artists.length}</small>{/if}
              </button>
            {/if}
          {:else if src.id === "youtube"}
            {#if matchesTree("Мне нравится")}
              <button type="button" class={["dj-item", { on: isLibActive(src.id, "liked") }]} data-tree-item="yt-liked"
                onclick={() => openLibrary(src.id, "liked")}>
                <span class="dj-ico" aria-hidden="true">{@html icon("heart")}</span>
                <span class="dj-name">Мне нравится</span>
                {#if lib?.likedCount}<small>{lib.likedCount}</small>{/if}
              </button>
            {/if}
            {#if matchesTree("Плейлисты") || playlists.length}
              <button type="button" class={["dj-item", { on: isLibActive(src.id, "playlists") }]} data-tree-item="yt-playlists"
                onclick={() => openLibrary(src.id, "playlists")}>
                <span class="dj-ico" aria-hidden="true">{@html icon("music")}</span>
                <span class="dj-name">Плейлисты</span>
                {#if lib?.playlists?.length}<small>{lib.playlists.length}</small>{/if}
              </button>
            {/if}
            {#if needle}
              {#each playlists.slice(0, 24) as pl (pl.ID)}
                <button type="button" class={["dj-item", "dj-sub", { on: isPlaylistActive(src.id, pl.ID) }]}
                  onclick={() => openLibrary(src.id, "playlists", pl)}>
                  <span class="dj-dot" aria-hidden="true"></span>
                  <span class="dj-name">{pl.Title}</span>
                  {#if pl.Count}<small>{pl.Count}</small>{/if}
                </button>
              {/each}
            {/if}
          {:else}
            {#if lib?.hasLiked && matchesTree("Мне нравится")}
              <button type="button" class={["dj-item", { on: isLibActive(src.id, "liked") }]} data-tree-item="liked"
                onclick={() => openLibrary(src.id, "liked", { ID: "liked", Title: "Мне нравится" })}>
                <span class="dj-ico" aria-hidden="true">{@html icon("heart")}</span>
                <span class="dj-name">Мне нравится</span>
                {#if lib?.likedCount}<small>{lib.likedCount}</small>{/if}
              </button>
            {/if}
            {#if lib?.folderTree}
              <button type="button" class={["dj-item", { on: isLibActive(src.id, "folders") }]} data-tree-item="folders"
                onclick={() => openLibrary(src.id, "folders")}>
                <span class="dj-ico" aria-hidden="true"><svg class="ic" viewBox="0 0 24 24"><path d="M3 7a2 2 0 0 1 2-2h5l2 2h7a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2z"/></svg></span>
                <span class="dj-name">Папки</span>
                {#if lib.folderTree.root.Count}<small>{lib.folderTree.root.Count}</small>{/if}
              </button>
            {/if}
            {#each (lib?.sections || []).filter((sec) => matchesTree(sec.label)) as sec (sec.id)}
              <button type="button" class={["dj-item", { on: isLibActive(src.id, "section:" + sec.id) }]} data-tree-item={"sec-" + sec.id}
                onclick={() => openLibrary(src.id, "section:" + sec.id, { ID: sec.id, Title: sec.label, kind: sec.kind, query: sec.query })}>
                <span class="dj-ico" aria-hidden="true">{@html icon(sec.icon || (sec.kind === "mix" || sec.kind === "wave" ? "radio" : "music"))}</span>
                <span class="dj-name">{sec.label}</span>
                {#if sec.count}<small>{sec.count}</small>{/if}
              </button>
            {/each}
            {#if matchesTree("Плейлисты") || playlists.length}
              <button type="button" class={["dj-item", { on: isLibActive(src.id, "playlists") }]} data-tree-item="playlists"
                onclick={() => openLibrary(src.id, "playlists")}>
                <span class="dj-ico" aria-hidden="true">{@html icon("music")}</span>
                <span class="dj-name">Плейлисты</span>
                {#if lib?.playlists?.length}<small>{lib.playlists.length}</small>{/if}
              </button>
            {/if}
            {#if needle}
              {#each playlists.slice(0, 24) as pl (pl.ID)}
                <button type="button" class={["dj-item", "dj-sub", { on: isPlaylistActive(src.id, pl.ID) }]}
                  onclick={() => openLibrary(src.id, "playlists", pl)}>
                  <span class="dj-dot" aria-hidden="true"></span>
                  <span class="dj-name">{pl.Title}</span>
                  {#if pl.Count}<small>{pl.Count}</small>{/if}
                </button>
              {/each}
            {/if}
            {#if lib?.albums?.length && matchesTree("Альбомы")}
              <button type="button" class={["dj-item", { on: isLibActive(src.id, "albums") }]} data-tree-item="albums"
                onclick={() => openLibrary(src.id, "albums")}>
                <span class="dj-ico" aria-hidden="true">{@html icon("music")}</span>
                <span class="dj-name">Альбомы</span>
                <small>{lib.albums.length}</small>
              </button>
            {/if}
            {#if lib?.artists?.length && matchesTree("Исполнители")}
              <button type="button" class={["dj-item", { on: isLibActive(src.id, "artists") }]} data-tree-item="artists"
                onclick={() => openLibrary(src.id, "artists")}>
                <span class="dj-ico" aria-hidden="true">{@html icon("mic")}</span>
                <span class="dj-name">Исполнители</span>
                <small>{lib.artists.length}</small>
              </button>
            {/if}
          {/if}
        </div>
      {/each}
    </aside>

    <div bind:this={detail} class={["dj-detail", { "is-queue": mode === "queue" }]}>
      <div class="dj-pane" hidden={mode !== "search"}>
        {#if sources.length > 1}
          <div class="sources" role="group" aria-label="Музыкальный сервис">
            <button type="button" aria-pressed={all} onclick={() => searchAll = true}>Все</button>
            {#each sources as source (source.id)}
              <button type="button" aria-pressed={!all && searchCurrent?.id === source.id} onclick={() => pickSearch(source.id)}>
                {source.name || source.id}
              </button>
            {/each}
          </div>
        {/if}
        {#key searchSource?.id}
          <YouTubeSearch embed bind:query source={searchSource} {sources} />
        {/key}
      </div>

      <div class="dj-pane" hidden={mode !== "library"}>
        {#if libraryMounted}
          {#if current?.id === "youtube"}
            <YouTubeLibrary
              embed
              externalTab={libTabs["youtube"] || "liked"}
              externalPlaylist={libPlaylists["youtube"] || undefined}
              onlibrary={(info) => recordLibrary("youtube", info)}
              onselectplaylist={(pl) => selectTreePlaylist("youtube", pl)}
            />
          {:else if current?.id}
            {#key current.id}
              <PluginLibrary
                embed
                source={current.id}
                onwave={() => {
                  if (mode !== "library" || !isLibActive("yandex-music", "wave")) return;
                  mode = "queue";
                  void revealMobileDetail("queue");
                }}
                name={current.name || current.id}
                externalTab={libTabs[current.id] || (current.id === "yandex-music" ? "wave" : "playlists")}
                externalPlaylist={libPlaylists[current.id] || undefined}
                onlibrary={(info) => recordLibrary(current.id, info)}
                onselectplaylist={(pl) => selectTreePlaylist(current.id, pl)}
              />
            {/key}
          {:else}
            <p class="empty">Подключите музыкальный сервис в разделе <a href="/connections">Подключения</a>.</p>
          {/if}
        {/if}
      </div>

      <div id="player-queue" class="dj-pane" hidden={mode !== "queue"}>
        <PlayerQueue embed />
      </div>
    </div>
  </div>

  {#if mode !== "queue"}
    <div class="dj-qbar" aria-label="Полоса очереди">
      <div class="dj-qbar-chips">
        <span class="dj-qbar-lbl">
          {#if yandexActive}
            Яндекс Музыка
          {:else if station}
            {queueCount ? "Станции" : "Других станций нет"}
          {:else if queueCount}
            Далее
          {:else}
            Очередь пуста
          {/if}
        </span>
        {#each queueNext.slice(0, 3) as track, idx (track.ID + ":" + idx)}
          <button type="button" class="dj-qchip" disabled={qbarBusy || !track.ID} onclick={() => playQueued(track, idx)}>
            <b>{track.Title || "…"}</b>
            {#if track.Author}<span>· {track.Author}</span>{/if}
          </button>
        {/each}
        {#if queueCount > 3}
          <span class="dj-qmore">+{queueCount - 3}</span>
        {/if}
      </div>
      <button
        type="button"
        class={["dj-qopen", { on: mode === "queue" }]}
        aria-label={station ? "Открыть список станций" : "Открыть список очереди"}
        onclick={() => (mode = "queue")}
      >
        {`Открыть список${queueCount ? ` · ${queueCount}` : ""}`}
      </button>
    </div>
  {/if}
</div>

<style>
  .player-workspace {
    display: flex;
    flex-direction: column;
    gap: 12px;
    min-width: 0;
    min-height: 0;
    flex: 1 1 auto;
  }
  .player-current {
    min-width: 0;
    flex: none;
  }
  .dj-mtabs {
    margin: 0;
  }
  .dj-mtabs button {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    gap: 5px;
  }
  .dj-mtabs small {
    font-size: 11px;
    opacity: .72;
    font-variant-numeric: tabular-nums;
  }
  .dj-split {
    display: grid;
    grid-template-columns: minmax(220px, 260px) minmax(0, 1fr);
    gap: 12px;
    min-width: 0;
    min-height: 280px;
    flex: 1 1 auto;
    align-items: stretch;
  }
  .dj-tree,
  .dj-detail {
    background: var(--card);
    border: 1px solid var(--soft-line);
    border-radius: 18px;
    min-width: 0;
    min-height: 0;
    overflow-x: hidden;
    overflow-y: auto;
    scrollbar-width: none;
    overscroll-behavior: contain;
  }
  .dj-tree {
    padding: 10px;
    display: flex;
    flex-direction: column;
    gap: 2px;
  }
  .dj-detail {
    padding: 16px 18px;
  }
  .dj-pane {
    min-width: 0;
  }
  .dj-pane:has(:global(.wave-stage)) { height: 100%; }
  .dj-filter {
    display: flex;
    align-items: center;
    gap: 7px;
    height: 34px;
    min-width: 0;
    max-width: 100%;
    overflow: hidden;
    padding: 0 8px;
    margin-bottom: 6px;
    border-radius: 10px;
    background: color-mix(in srgb,var(--fg) 5%,transparent);
    border: 1px solid transparent;
    color: var(--fg3);
    cursor: text;
    flex: none;
  }
  .dj-filter:focus-within {
    border-color: var(--line);
    color: var(--fg2);
  }
  .dj-filter-ic,
  .dj-clear {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    flex: none;
  }
  .dj-filter-ic :global(.ic),
  .dj-clear :global(.ic) {
    width: 14px;
    height: 14px;
  }
  .dj-filter input {
    flex: 1 1 0%;
    width: 0;
    min-width: 0;
    height: 100%;
    border: 0;
    outline: none;
    background: transparent;
    box-shadow: none;
    color: var(--fg);
    font-size: 12.5px;
    padding: 0;
  }
  .dj-filter input::-webkit-search-cancel-button {
    display: none;
  }
  .dj-clear {
    width: 22px;
    height: 22px;
    border: 0;
    border-radius: 6px;
    background: transparent;
    color: var(--fg3);
    cursor: pointer;
    padding: 0;
  }
  .dj-clear:hover {
    color: var(--fg);
    background: var(--raise);
  }
  .dj-group {
    display: flex;
    flex-direction: column;
    gap: 1px;
    margin-top: 4px;
  }
  .dj-lbl {
    padding: 8px 8px 4px;
    font-size: 10.5px;
    font-weight: 750;
    letter-spacing: .04em;
    text-transform: uppercase;
    color: var(--fg3);
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .dj-item {
    width: 100%;
    display: flex;
    align-items: center;
    gap: 8px;
    min-height: 34px;
    padding: 6px 9px;
    border: 0;
    border-radius: 10px;
    background: transparent;
    color: var(--fg2);
    font: 600 13px/1.25 var(--sans);
    text-align: left;
    cursor: pointer;
    min-width: 0;
    transition: background .14s, color .14s;
  }
  .dj-item:hover {
    background: var(--raise);
    color: var(--fg);
  }
  .dj-item.on {
    background: color-mix(in srgb, var(--acc) 18%, transparent);
    color: var(--acc-ink);
  }
  .dj-sub {
    padding-left: 16px;
    min-height: 30px;
    font-size: 12.5px;
    font-weight: 550;
  }
  .dj-ico {
    display: inline-flex;
    flex: none;
    opacity: .85;
  }
  .dj-ico :global(.ic) {
    width: 15px;
    height: 15px;
  }
  .dj-dot {
    width: 5px;
    height: 5px;
    border-radius: 50%;
    background: currentColor;
    opacity: .45;
    flex: none;
    margin-inline: 4px;
  }
  .dj-name {
    flex: 1;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .dj-item small {
    font-size: 11px;
    font-weight: 600;
    color: var(--fg3);
    flex: none;
    font-variant-numeric: tabular-nums;
  }
  .dj-item.on small {
    color: color-mix(in srgb, var(--acc-ink) 78%, transparent);
  }
  .dj-find-btn {
    color: var(--acc-ink);
    background: color-mix(in srgb, var(--acc) 10%, transparent);
  }
  .sources {
    display: flex;
    align-items: center;
    gap: 18px;
    overflow-x: auto;
    scrollbar-width: none;
    border-bottom: 1px solid var(--soft-line);
    margin: -4px 0 12px;
  }
  .sources button {
    flex: none;
    min-height: 38px;
    background: transparent;
    font: 650 13.5px var(--sans);
    border: 0;
    border-bottom: 2px solid transparent;
    color: var(--fg2);
    cursor: pointer;
    padding: 0 2px;
  }
  .sources button[aria-pressed=true] {
    border-color: var(--acc);
    color: var(--fg);
  }
  .dj-qbar {
    background: var(--card);
    border: 1px solid var(--soft-line);
    border-radius: 14px;
    padding: 8px 12px;
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 10px;
    min-width: 0;
    flex: none;
  }
  .dj-qbar-chips {
    display: flex;
    align-items: center;
    gap: 6px;
    min-width: 0;
    flex: 1;
    overflow: hidden;
  }
  .dj-qbar-lbl {
    flex: none;
    font-size: 11.5px;
    font-weight: 700;
    color: var(--fg3);
    margin-right: 2px;
  }
  .dj-qchip {
    display: inline-flex;
    align-items: center;
    gap: 5px;
    max-width: 210px;
    height: 28px;
    padding: 0 10px;
    border-radius: 999px;
    border: 1px solid var(--soft-line);
    background: var(--raise);
    color: var(--fg);
    font: 600 12px var(--sans);
    cursor: pointer;
    min-width: 0;
    overflow: hidden;
  }
  .dj-qchip:hover:not(:disabled) {
    border-color: var(--line);
  }
  .dj-qchip b {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .dj-qchip span {
    color: var(--fg2);
    font-weight: 500;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .dj-qmore {
    flex: none;
    font-size: 11.5px;
    font-weight: 700;
    color: var(--fg3);
  }
  .dj-qopen {
    flex: none;
    height: 30px;
    padding: 0 12px;
    border-radius: 999px;
    border: 1px solid var(--soft-line);
    background: transparent;
    color: var(--fg2);
    font: 650 12px var(--sans);
    cursor: pointer;
    transition: background .14s, color .14s;
  }
  .dj-qopen:hover,
  .dj-qopen.on {
    background: var(--raise);
    color: var(--fg);
  }
  @media (min-width: 861px) {
    .dj-mtabs {
      display: none;
    }
    .dj-detail .dj-pane:not(#player-queue) {
      height: 100%;
      overflow: hidden auto;
      overscroll-behavior: contain;
    }
    .dj-detail { overflow: hidden; }
    .dj-detail.is-queue {
      overflow: hidden;
      display: flex;
      flex-direction: column;
    }
    .dj-detail.is-queue #player-queue {
      flex: 1 1 auto;
      min-height: 0;
      display: flex;
      flex-direction: column;
    }
  }
  @media (max-width: 860px) {
    .player-workspace {
      gap: 8px;
    }
    .dj-split {
      grid-template-columns: minmax(0, 1fr);
      gap: 8px;
      min-height: 0;
    }
    .dj-tree.mobile-hide {
      display: none;
    }
    .dj-tree {
      max-height: 240px;
      padding: 6px;
      border-radius: 16px;
    }
    .dj-detail {
      padding: 10px 12px;
      border-radius: 16px;
      overflow: visible;
    }
    .dj-qchip:nth-of-type(n+2),
    .dj-qchip span,
    .dj-qmore {
      display: none;
    }
    .dj-qchip {
      max-width: 100%;
    }
  }
</style>
