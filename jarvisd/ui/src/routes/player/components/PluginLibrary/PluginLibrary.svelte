<script>
  import { onMount } from "svelte";
  import FolderBrowser from "./FolderBrowser.svelte";
  import { icon, toast } from "#helpers/core.js";
  import { providerLikes, subscribeMusic, music, musicLibrary, musicPlaylistItems, playMusicAction } from "#state/player.js";
  import qStyles from "../PlayerQueue/PlayerQueue.module.css";
  import styles from "../YouTubeLibrary/YouTubeLibrary.module.css";

  /** Медиатека музыкального плагина: у Яндекс Музыки — волна, «Мне нравится», плейлисты, альбомы, исполнители. */
  let {
    source,
    name = "",
    footer = null,
    embed = false,
    externalTab = undefined,
    externalPlaylist = undefined,
    onlibrary = undefined,
    onwave = undefined,
    onselectplaylist = undefined,
  } = $props();

  const LIKED = { ID: "liked", Title: "Мне нравится" };
  const yandexTabs = [
    ["liked", "Мне нравится"],
    ["wave", "Моя волна"],
    ["playlists", "Плейлисты"],
    ["albums", "Альбомы"],
    ["artists", "Исполнители"],
  ];
  const yandex = $derived(source === "yandex-music");
  let failedArt = $state({});
  let picked = $state("");
  let musicState = $state.raw(null);
  let likes = $derived(providerLikes(musicState, source));
  onMount(() => {
    if ((yandex || externalTab === "liked") && (!externalTab || externalTab === "liked") && !externalPlaylist?.playlist) void openPlaylist(LIKED);
    if (embed && yandex && !loaded) {
      loaded = true;
      void fetchLibrary(false);
    }
    const off = subscribeMusic(snapshot => musicState = snapshot);
    return () => { playlistSeq++; off(); };
  });
  let likeChanges = $state.raw({});
  let tab = $derived(externalTab || picked || (yandex ? "wave" : "playlists"));
  let library = $state.raw(null);
  let loading = $state(false);
  let loadError = $state("");
  let filterText = $state("");
  let selectedPlaylist = $state.raw(null);
  let playlistTracks = $state.raw([]);
  // сколько треков будет всего, пока плагин догружает большой список
  let playlistTotal = $state(0);
  let playlistLoading = $state(false);
  let playlistError = $state("");
  let busy = $state(false);
  let loaded = false;
  let librarySeq = 0;
  let playlistSeq = 0;
  let lastExtPlaylistKey = "";
  let lastExtTab = "";

  let playlists = $derived((library?.playlists || library?.items || []).filter((pl) => !pl.Liked));
  let albums = $derived(library?.albums || []);
  let artists = $derived(library?.artists || []);
  let needle = $derived(filterText.trim().toLowerCase());
  const matches = (pl) => !needle || (pl.Title || "").toLowerCase().includes(needle) || (pl.Author || "").toLowerCase().includes(needle);
  let mine = $derived(playlists.filter((pl) => !pl.Generated && matches(pl)));
  let forYou = $derived(playlists.filter((pl) => pl.Generated && matches(pl)));
  let folderRefresh = $state(0);
  let shownAlbums = $derived(albums.filter(matches));
  let shownArtists = $derived(artists.filter(matches));
  let collectionTab = $derived(tab === "playlists" || tab === "albums" || tab === "artists" || tab === "folders");
  let filteredTracks = $derived(
    playlistTracks
      .map((track, index) => ({ track, index }))
      .filter(({ track }) =>
        !needle
        || (track.Title || "").toLowerCase().includes(needle)
        || (track.Author || "").toLowerCase().includes(needle),
      ),
  );

  $effect(() => {
    if (collectionTab && !loaded) {
      loaded = true;
      void fetchLibrary(false);
    }
  });

  $effect(() => {
    const extKey = externalPlaylist?.key || "";
    const extTab = externalTab || "";
    if (extKey !== lastExtPlaylistKey) {
      lastExtPlaylistKey = extKey;
      filterText = "";
      if (externalPlaylist?.playlist) {
        void openPlaylist(externalPlaylist.playlist);
        return;
      }
      if (extTab !== "liked") closePlaylist();
    }
    if (extTab && extTab !== lastExtTab) {
      lastExtTab = extTab;
      filterText = "";
      if (!externalPlaylist?.playlist) {
        if (extTab === "liked") void openPlaylist(LIKED);
        else closePlaylist();
      }
    }
  });

  function pickTab(next) {
    if (next === tab) return;
    picked = next;
    filterText = "";
    closePlaylist();
    if (next === "liked") void openPlaylist(LIKED);
  }

  function closePlaylist() {
    playlistSeq++;
    selectedPlaylist = null;
    playlistTracks = [];
    playlistTotal = 0;
    playlistError = "";
    playlistLoading = false;
  }

  /** Трек из списка: у Яндекса играет список с этого места, у других плагинов — один трек. */
  function playFrom(track, index) {
    if (yandex && selectedPlaylist?.ID) {
      void playAction({ action: "playlist", id: selectedPlaylist.ID, index });
    } else {
      void playAction({ action: "id", query: track.ID, title: track.Title || "", author: track.Author || "" });
    }
  }

  function countLabel(pl, fallback) {
    const c = String(pl.Count || "").trim();
    if (!c) return fallback;
    return /^\d+$/.test(c) ? `${c} треков` : c;
  }

  function toggleLike(track) {
    if (!track?.ID || busy) return;
    const wasLiked = isLiked(track);
    const key = JSON.stringify([source, track.ID]);
    busy = true;
    void (async () => {
      try {
        const ok = await music({ action: wasLiked ? "unlike" : "like", source, id: track.ID, title: track.Title || "", author: track.Author || "" });
        if (!ok) return;
        likeChanges = { ...likeChanges, [key]: !wasLiked };
        toast(wasLiked ? "Убрано из «Мне нравится»" : "Добавлено в «Мне нравится»");
      } finally {
        busy = false;
      }
    })();
  }

  function isLiked(track) {
    return likeChanges[JSON.stringify([source, track.ID])] ?? (likes?.includes(String(track.ID)) ?? (selectedPlaylist?.ID === "liked" || !!track.Liked));
  }

  async function fetchLibrary(refresh = false) {
    const seq = ++librarySeq;
    loading = true;
    loadError = "";
    try {
      const data = await musicLibrary(source, refresh);
      if (seq !== librarySeq) return;
      library = data;
      loadError = data?.error || "";
      const rawPlaylists = data?.playlists || data?.items || [];
      const likedCount = Array.isArray(data?.liked)
        ? data.liked.length
        : typeof data?.liked_count === "number"
          ? data.liked_count
          : 0;
      const hasLiked = Boolean(
        data?.liked === true
          || (Array.isArray(data?.liked) && data.liked.length > 0)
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
      onlibrary?.({
        source,
        playlists: rawPlaylists.filter((pl) => !pl.Liked),
        hasLiked,
        likedCount,
        albums: data?.albums || [],
        artists: data?.artists || [],
        folderTree: data?.folder_tree?.version === 1 && data.folder_tree.root?.ID ? data.folder_tree : null,
        sections,
      });
      if (refresh && selectedPlaylist) void openPlaylist(selectedPlaylist, true);
      if (refresh && tab === "folders") folderRefresh += 1;
    } catch (error) {
      if (seq === librarySeq) loadError = error?.message || "Не удалось загрузить медиатеку";
    } finally {
      if (seq === librarySeq) loading = false;
    }
  }

  async function openPlaylist(pl, refresh = false) {
    if (!pl?.ID) return;
    const seq = ++playlistSeq;
    selectedPlaylist = pl;
    playlistTracks = [];
    playlistTotal = 0;
    playlistError = "";
    if (pl.query && (pl.kind === "wave" || pl.kind === "mix")) {
      playlistLoading = false;
      return;
    }
    playlistLoading = true;
    try {
      let data = await musicPlaylistItems(source, pl.ID, refresh);
      if (seq !== playlistSeq) return;
      playlistTracks = data?.tracks || data?.items || [];
      playlistLoading = false;
      // Большой список приходит частями: дочитываем, пока он открыт и растёт.
      for (let still = 0; data?.partial && still < 5;) {
        playlistTotal = data.total || 0;
        await new Promise((done) => setTimeout(done, 1500));
        if (seq !== playlistSeq) return;
        data = await musicPlaylistItems(source, pl.ID);
        if (seq !== playlistSeq) return;
        const tracks = data?.tracks || [];
        still = tracks.length > playlistTracks.length ? 0 : still + 1;
        playlistTracks = tracks;
      }
      playlistTotal = 0;
    } catch (error) {
      if (seq === playlistSeq && !playlistTracks.length) playlistError = error?.message || "Не удалось загрузить плейлист";
    } finally {
      if (seq === playlistSeq) playlistLoading = false;
    }
  }

  async function playAction(body) {
    if (busy) return;
    busy = true;
    try {
      const ok = await playMusicAction({ source, ...body });
      if (ok && body.query === "Моя волна") onwave?.();
    } finally {
      busy = false;
    }
  }

  function queueTrack(track) {
    if (!track?.ID || busy) return;
    busy = true;
    void (async () => {
      try {
        const ok = await music({ action: "queue", source, id: track.ID, query: track.ID, title: track.Title || "", author: track.Author || "" });
        if (ok) toast("Добавлено в очередь");
      } finally {
        busy = false;
      }
    })();
  }

  function art(track) {
    return track?.Art || track?.Thumb || "";
  }
</script>

{#snippet playlistRows(list)}
  <ul class={[qStyles.list, styles.scrollList]}>
    {#each list as pl (pl.ID)}
      <li class={qStyles.row}>
        <button class={qStyles.track} type="button" aria-label={`Открыть плейлист «${pl.Title}»`} onclick={() => { void openPlaylist(pl); onselectplaylist?.(pl); }}>
          {#if (pl.Thumb || pl.Art) && !failedArt[pl.Thumb || pl.Art]}
            <img class={qStyles.image} src={pl.Thumb || pl.Art} onerror={() => failedArt[pl.Thumb || pl.Art] = true} alt="" loading="lazy" />
          {:else}
            <span class={[qStyles.image, styles.thumbFallback]}>{@html icon("music")}</span>
          {/if}
          <span class={qStyles.description}>
            <b>{pl.Title}</b>
            <span>{pl.Author ? `${pl.Author} · ` : ""}{countLabel(pl, pl.kind === "artist" ? "Исполнитель" : pl.kind === "album" ? "Альбом" : "Плейлист")}</span>
          </span>
        </button>
        <button
          class={["cbtn", styles.playlistPlay]}
          type="button"
          disabled={busy}
          aria-label={`Включить «${pl.Title}»`}
          data-tip="Включить"
          onclick={() => playAction({ action: "playlist", id: pl.ID })}
        >
          {@html icon("play", "solid")}
        </button>
      </li>
    {/each}
  </ul>
{/snippet}

<section class={["card", styles.section, { [styles.embed]: embed }]} aria-labelledby="plugin-library-title">
  {#if !embed}
  <div class="card-head library-head">
    <div>
      <h2 id="plugin-library-title">{name || source}</h2>

    </div>
    <div class={styles.headRight}>
      {#if yandex}
        <div class="section-pills" role="tablist" aria-label="Разделы медиатеки">
          {#each yandexTabs as [id, label] (id)}
            <button type="button" role="tab" class={{ on: tab === id }} aria-selected={tab === id} onclick={() => pickTab(id)}>
              {label}
              {#if id === "playlists" && playlists.length}<small>{playlists.length}</small>{/if}
              {#if id === "albums" && albums.length}<small>{albums.length}</small>{/if}
              {#if id === "artists" && artists.length}<small>{artists.length}</small>{/if}
            </button>
          {/each}
        </div>
      {/if}
      {#if tab !== "wave"}
        <button
          class={["cbtn", styles.refreshBtn]}
          type="button"
          disabled={loading || playlistLoading}
          data-tip="Обновить медиатеку"
          aria-label="Обновить медиатеку"
          onclick={() => (tab === "liked" ? openPlaylist(LIKED, true) : fetchLibrary(true))}
        >
          {@html icon("refresh")}
        </button>
      {/if}
    </div>
  </div>
  {:else if tab !== "wave" && !(selectedPlaylist?.query && (selectedPlaylist.kind === "wave" || selectedPlaylist.kind === "mix"))}
    <div class={styles.embedHead}>
      <h2 id="plugin-library-title">{selectedPlaylist ? selectedPlaylist.Title : tab === "albums" ? "Альбомы" : tab === "artists" ? "Исполнители" : tab === "folders" ? "Папки" : "Плейлисты"}</h2>
      {#if tab !== "wave"}
        <button
          class={["cbtn", styles.refreshBtn]}
          type="button"
          disabled={loading || playlistLoading}
          data-tip="Обновить медиатеку"
          aria-label="Обновить медиатеку"
          onclick={() => (selectedPlaylist ? openPlaylist(selectedPlaylist, true) : fetchLibrary(true))}
        >
          {@html icon("refresh")}
        </button>
      {/if}
    </div>
  {/if}

  {#if tab === "folders"}
    {#if library?.folder_tree?.version === 1 && library.folder_tree.root?.ID}
      {#key `${source}:${folderRefresh}:${externalPlaylist?.key || library.folder_tree.root.ID}`}
        <FolderBrowser {source} root={library.folder_tree.root} />
      {/key}
    {:else if loading}
      <p class="empty">Загружаю папки…</p>
    {:else}
      <p class="empty">{loadError || "Источник пока не поддерживает дерево папок."}</p>
    {/if}
  {:else if tab === "wave"}
    <div class="wave-stage">
      <svg class="wave-mark" viewBox="0 0 300 110" aria-hidden="true">
        {#each Array(49) as _, i}
          {@const h = (9 + 38 * Math.pow(Math.sin(i * Math.PI / 16), 2)) * Math.sin(i * Math.PI / 48)}
          <path d={'M' + (6 + i * 6) + ' ' + (55 - h) + 'v' + (2 * h)} stroke-opacity={0.3 + 0.7 * Math.sin(i * Math.PI / 48)} />
        {/each}
      </svg>
      {#if embed}<h2 id="plugin-library-title">Моя волна</h2>{/if}
      <button class={[styles.actionBtn, styles.actionPrimary]} type="button" disabled={busy} onclick={() => playAction({ action: "play", query: "Моя волна" })}>
        {@html icon("play", "solid")}<span>{busy ? "Запускаю…" : "Слушать Мою волну"}</span>
      </button>
    </div>
  {:else}
    {#if loadError}
      <p class={styles.errorNote}>{loadError}</p>
    {/if}
    {#if playlists.length || albums.length || artists.length || playlistTracks.length}
      <div class={styles.filterRow}>
        <label class={styles.filterField}>
          {@html icon("search")}
          <input
            type="text"
            placeholder={selectedPlaylist ? "Найти трек или исполнителя…" : "Фильтр…"}
            autocomplete="off"
            aria-label="Фильтр в медиатеке"
            bind:value={filterText}
          />
          {#if filterText}
            <button class={["ib", styles.filterClear]} type="button" aria-label="Сбросить фильтр" onclick={() => (filterText = "")}>
              {@html icon("x")}
            </button>
          {/if}
        </label>
      </div>
    {/if}
    {#if selectedPlaylist && selectedPlaylist.query && (selectedPlaylist.kind === "wave" || selectedPlaylist.kind === "mix")}
      <div class="wave-stage">
        <svg class="wave-mark" viewBox="0 0 300 110" aria-hidden="true">
          {#each Array(49) as _, i}
            {@const h = (9 + 38 * Math.pow(Math.sin(i * Math.PI / 16), 2)) * Math.sin(i * Math.PI / 48)}
            <path d={'M' + (6 + i * 6) + ' ' + (55 - h) + 'v' + (2 * h)} stroke-opacity={0.3 + 0.7 * Math.sin(i * Math.PI / 48)} />
          {/each}
        </svg>
        <h2 id="plugin-library-title">{selectedPlaylist.Title}</h2>
        <button class={[styles.actionBtn, styles.actionPrimary]} type="button" disabled={busy} onclick={() => playAction({ action: "play", query: selectedPlaylist.query })}>
          {@html icon("play", "solid")}<span>{busy ? "Запускаю…" : `Слушать «${selectedPlaylist.Title}»`}</span>
        </button>
      </div>
    {:else if selectedPlaylist}
      <div class={styles.toolbar}>
        {#if tab !== "liked" && !tab.startsWith("section:")}
          <button class={styles.actionBtn} type="button" onclick={() => { closePlaylist(); filterText = ""; }}>
            {@html icon("left")}<span>Назад</span>
          </button>
        {/if}
        <span class={styles.playlistTitle} title={selectedPlaylist.Title}>
          {selectedPlaylist.Title}{#if playlistTracks.length}<small data-playlist-count> · {playlistTracks.length}{playlistTotal > playlistTracks.length ? ` из ${playlistTotal}` : ""}</small>{/if}
        </span>
        <button class={[styles.actionBtn, styles.actionPrimary]} type="button" disabled={busy} onclick={() => playAction({ action: "playlist", id: selectedPlaylist.ID })}>
          {@html icon("play", "solid")}<span>Слушать всё</span>
        </button>
        <button class={styles.actionBtn} type="button" disabled={busy} onclick={() => playAction({ action: "playlist", id: selectedPlaylist.ID, shuffle: true })}>
          {@html icon("shuffle")}<span>Вперемешку</span>
        </button>
      </div>
      {#if playlistLoading}
        <p class="empty">Загружаю треки плейлиста…</p>
      {:else if playlistError}
        <p class={styles.errorNote}>{playlistError}</p>
      {:else if filteredTracks.length}
        <ul class={[qStyles.list, styles.scrollList]}>
          {#each filteredTracks as { track, index } (track.ID + ":" + index)}
            <li class={qStyles.row}>
              <button
                class={qStyles.track}
                type="button"
                aria-label={`Включить «${track.Title || "…"}»`}
                disabled={busy || !track.ID}
                onclick={() => playFrom(track, index)}
              >
                {#if art(track)}
                  <img class={qStyles.image} src={art(track)} alt="" loading="lazy" />
                {:else}
                  <span class={[qStyles.image, styles.thumbFallback]}>{@html icon("music")}</span>
                {/if}
                <span class={qStyles.description}>
                  <b>{track.Title || track.ID}</b>
                  <span>{track.Author || ""}</span>
                </span>
              </button>
              {#if yandex || likes !== null}
                {@const liked = isLiked(track)}
                <button
                  class={["ib", qStyles.remove, { [qStyles.keepVisible]: liked, liked }]}
                  type="button"
                  disabled={busy || !track.ID}
                  aria-pressed={liked}
                  aria-label={liked ? `Убрать из «Мне нравится» «${track.Title || "…"}»` : `В «Мне нравится» «${track.Title || "…"}»`}
                  data-tip={liked ? "Убрать лайк" : "Лайк"}
                  onclick={() => toggleLike(track)}
                >
                  {@html icon("heart")}
                </button>
              {/if}
              <button
                class={["ib", qStyles.remove]}
                type="button"
                disabled={busy || !track.ID}
                aria-label={`Добавить в очередь «${track.Title || "…"}»`}
                data-tip="В очередь"
                onclick={() => queueTrack(track)}
              >
                {@html icon("plus")}
              </button>
            </li>
          {/each}
        </ul>
      {:else if playlistTracks.length}
        <p class="empty">По фильтру «{filterText}» ничего не найдено</p>
      {:else}
        <p class="empty">Здесь нет доступных треков</p>
      {/if}
    {:else if tab === "liked"}
      <p class="empty">Загружаю «Мне нравится»…</p>
    {:else if loading && !library}
      <p class="empty">Загружаю медиатеку…</p>
    {:else if tab === "albums"}
      {#if shownAlbums.length}
        {@render playlistRows(shownAlbums)}
      {:else}
        <p class="empty">{albums.length ? `По фильтру «${filterText}» альбомы не найдены` : "Лайкнутых альбомов пока нет"}</p>
      {/if}
    {:else if tab === "artists"}
      {#if shownArtists.length}
        {@render playlistRows(shownArtists)}
      {:else}
        <p class="empty">{artists.length ? `По фильтру «${filterText}» исполнители не найдены` : "Лайкнутых исполнителей пока нет"}</p>
      {/if}
    {:else if mine.length || forYou.length}
      {#if mine.length}
        {@render playlistRows(mine)}
      {/if}
      {#if forYou.length}
        <p class="meta">Собрано для вас</p>
        {@render playlistRows(forYou)}
      {/if}
    {:else if playlists.length}
      <p class="empty">По фильтру «{filterText}» плейлисты не найдены</p>
    {:else if !loadError}
      <p class="empty">Плейлистов пока нет</p>
    {/if}
  {/if}
  {@render footer?.()}
</section>


<style>
  section:has(.wave-stage) { height: 100%; display: grid; align-content: center; }
  .wave-stage {
    display: flex;
    align-items: center;
    justify-content: center;
    flex-direction: column;
    min-height: 260px;
    background: radial-gradient(ellipse closest-side, var(--acc-soft), transparent);
  }
  .wave-stage h2 { margin: 4px 0 20px; letter-spacing: -.04em; font-size: clamp(24px, 3vw, 36px); }
  .wave-mark { width: min(80%, 300px); stroke: var(--acc); stroke-linecap: round; stroke-width: 3.5; }
  .wave-stage button { min-height: 48px; padding: 0 24px; font-size: 15px; border-radius: 24px; }
</style>
