<script>
  import { onMount, tick } from "svelte";
  import { icon, toast } from "#helpers/core.js";
  import { musicPlaylistItems, playMusicAction, music } from "#state/player.js";

  let { source, root } = $props();
  let folder = $state.raw(null);
  let breadcrumbs = $state.raw([]);
  let folders = $state.raw([]);
  let tracks = $state.raw([]);
  let nextOffset = $state(null);
  let total = $state(0);
  let directCount = $state(0);
  let loading = $state(false);
  let error = $state("");
  let filter = $state("");
  let busy = $state(false);
  let heading = $state();
  let seq = 0;
  let retryID = null;
  let retryMore = false;
  let needle = $derived(filter.trim().normalize("NFKC").toLowerCase());
  const matches = (...values) => !needle || values.some(v => String(v || "").normalize("NFKC").toLowerCase().includes(needle));
  let shownFolders = $derived(folders.filter(f => matches(f.Title)));
  let shownTracks = $derived(tracks.filter(t => matches(t.FileName, t.Title, t.Author, t.Album)));
  let back = $derived(breadcrumbs.length > 1 ? breadcrumbs[breadcrumbs.length - 2] : null);

  onMount(() => {
    void openFolder(root.ID);
    return () => { seq++; };
  });

  async function load(id, offset, append, focus = false) {
    const generation = ++seq;
    loading = true;
    error = "";
    retryID = id;
    retryMore = append;
    try {
      const data = await musicPlaylistItems(source, id, false, { offset, limit: 50 });
      if (generation !== seq) return;
      if (data?.folder?.ID !== id || !Array.isArray(data.folders) || !Array.isArray(data.tracks)
        || !Array.isArray(data.breadcrumbs) || data.breadcrumbs.at(-1)?.ID !== id
        || data.offset !== offset || (data.next_offset !== null && (!Number.isSafeInteger(data.next_offset) || data.next_offset <= offset))) {
        throw new Error("Не удалось прочитать папку.");
      }
      folder = data.folder;
      breadcrumbs = data.breadcrumbs;
      folders = append ? [...folders, ...data.folders] : data.folders;
      tracks = append ? [...tracks, ...data.tracks] : data.tracks;
      nextOffset = data.next_offset;
      total = Number(data.total) || 0;
      directCount = Number(data.direct_count) || 0;
      if (!append) filter = "";
      if (focus) { await tick(); if (generation === seq) heading?.focus({ preventScroll: true }); }
    } catch (e) {
      if (generation === seq) error = e?.message || "Не удалось прочитать папку.";
    } finally {
      if (generation === seq) loading = false;
    }
  }

  function openFolder(id, event) {
    void load(id, 0, false, event?.detail === 0);
  }
  function more() {
    if (!loading && folder && nextOffset !== null) void load(folder.ID, nextOffset, true);
  }
  function retry() {
    if (retryMore) more();
    else if (retryID) openFolder(retryID);
  }
  async function playFolder() {
    if (busy || !folder?.Count) return;
    busy = true;
    try { await playMusicAction({ source, action: "playlist", id: folder.ID }); }
    finally { busy = false; }
  }
  async function playTrack(t) {
    if (busy || !t.ID) return;
    busy = true;
    try { await playMusicAction({ source, action: "id", query: t.ID, title: t.Title, author: t.Author }); }
    finally { busy = false; }
  }
  async function queueTrack(t) {
    if (busy || !t.ID) return;
    busy = true;
    try {
      if (await music({ action: "queue", source, id: t.ID, query: t.ID, title: t.Title, author: t.Author })) toast("Добавлено в очередь");
    } finally { busy = false; }
  }
</script>

<section class="folder-browser" aria-label="Дерево папок" aria-busy={loading}>
  {#if folder}
    <nav class="crumbs" aria-label="Путь к папке">
      {#each breadcrumbs as crumb, i (crumb.ID)}
        {#if i}<span aria-hidden="true">/</span>{/if}
        {#if i === breadcrumbs.length - 1}<span aria-current="location">{crumb.Title}</span>
        {:else}<button type="button" onclick={e => openFolder(crumb.ID, e)}>{crumb.Title}</button>{/if}
      {/each}
    </nav>
    <div class="folder-heading">
      {#if back}<button type="button" class="cbtn" aria-label="На уровень выше" onclick={e => openFolder(back.ID, e)}>{@html icon("left")}</button>{/if}
      <div>
        <h3 bind:this={heading} tabindex="-1">{folder.Title}</h3>
        <small>{folder.Count} треков, в этой папке {directCount}</small>
      </div>
      <button type="button" class="play-folder" disabled={busy || !folder.Count || loading} onclick={playFolder}>
        {@html icon("play","solid")} Слушать папку
      </button>
    </div>
    <label class="folder-filter">
      {@html icon("search")}<input type="search" bind:value={filter} placeholder="Фильтр в этой папке…" aria-label="Фильтр папки" autocomplete="off">
    </label>
    {#if nextOffset !== null}
      <p class="folder-note">Загружено {folders.length + tracks.length} из {total}. Фильтр применяется к загруженным элементам.</p>
    {/if}
  {/if}
  {#if error}
    <div class="folder-error" role="alert">{error} <button type="button" onclick={retry} disabled={loading}>Повторить</button></div>
  {/if}
  {#if loading}<p class="folder-note" role="status">Загружаю папку…</p>{/if}
  <ul class="folder-rows">
    {#each shownFolders as child (child.ID)}
      <li><button type="button" class="folder-row" data-folder-id={child.ID} aria-label={"Открыть папку " + child.Title} onclick={e => openFolder(child.ID, e)} disabled={loading}>
        {#if child.Thumb}<img src={child.Thumb} alt="" loading="lazy">{:else}
          <svg class="folder-symbol" viewBox="0 0 24 24" aria-hidden="true"><path d="M3 7a2 2 0 0 1 2-2h5l2 2h7a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2z"/></svg>
        {/if}
        <span class="entry-text"><b>{child.Title}</b><small>{child.Count} треков</small></span>{@html icon("right")}
      </button></li>
    {/each}
    {#each shownTracks as t (t.ID)}
      <li class="file-row"><button type="button" class="folder-row" data-file-id={t.ID} aria-label={"Включить " + (t.FileName || t.Title)} onclick={() => playTrack(t)} disabled={loading || busy}>
        {#if t.Art || t.Thumb}<img src={t.Art || t.Thumb} alt="" loading="lazy">{:else}<span class="file-symbol">{@html icon("music")}</span>{/if}
        <span class="entry-text"><b>{t.FileName || t.Title}</b><small>{[t.Title,t.Author].filter(Boolean).join(" · ")}</small></span>{@html icon("play")}
      </button><button type="button" class="cbtn queue" aria-label={"Добавить в очередь " + (t.FileName || t.Title)} onclick={() => queueTrack(t)} disabled={busy || loading}>{@html icon("plus")}</button></li>
    {/each}
  </ul>
  {#if !loading && folder && !shownFolders.length && !shownTracks.length}
    <p class="folder-note">{filter ? "Нет совпадений среди загруженных элементов." : "В этой папке нет индексированных аудиофайлов."}</p>
  {/if}
  {#if nextOffset !== null}<button type="button" class="folder-more" disabled={loading} onclick={more}>Показать ещё</button>{/if}
</section>

<style>
.folder-browser{min-width:0;color:var(--fg)}
.crumbs{display:flex;align-items:center;gap:6px;flex-wrap:wrap;font-size:12px;color:var(--fg2);overflow-wrap:anywhere}
.crumbs button,.folder-error button{border:0;background:transparent;color:var(--acc);padding:4px;cursor:pointer;font:inherit}
.folder-heading{display:flex;align-items:center;gap:8px;margin:12px 0;flex-wrap:wrap;min-width:0}
.folder-heading>div{flex:1;min-width:120px;overflow-wrap:anywhere}
h3{margin:0;font-size:18px}
small,.folder-note{color:var(--fg2);font-size:12px}
.play-folder,.folder-more{display:flex;gap:6px;align-items:center;justify-content:center;min-height:36px;border:1px solid var(--soft-line);border-radius:8px;background:var(--raise);color:var(--fg);padding:6px 12px;font:inherit;cursor:pointer}
.play-folder:disabled,.folder-more:disabled,.folder-row:disabled{opacity:.55;cursor:default}
.folder-filter{display:flex;align-items:center;gap:7px;border:1px solid var(--soft-line);border-radius:9px;padding:4px 8px;min-width:0}
.folder-filter input{flex:1;min-width:0;border:0;background:transparent;color:inherit;padding:5px;font:inherit}
.folder-rows{padding:0;margin:6px 0;list-style:none}
.folder-rows li{border-bottom:1px solid var(--soft-line);min-width:0}
.folder-row{display:flex;align-items:center;width:100%;gap:10px;text-align:left;background:transparent;border:0;color:inherit;padding:7px 4px;min-width:0;cursor:pointer;font:inherit}
.folder-row:hover{background:var(--raise)}
.folder-row img,.folder-symbol,.file-symbol{width:42px;height:42px;border-radius:8px;object-fit:cover;flex:none}
.folder-symbol,.file-symbol{color:var(--fg2);background:var(--raise);padding:9px;box-sizing:border-box}
.folder-symbol{fill:none;stroke:currentColor;stroke-width:1.6;stroke-linejoin:round}
.entry-text{display:flex;flex-direction:column;gap:2px;flex:1;min-width:0}
.entry-text b,.entry-text small{overflow:hidden;text-overflow:ellipsis;white-space:nowrap}
.file-row{display:flex;align-items:center;gap:4px}
.file-row .folder-row{flex:1}
.queue{flex:none}
.folder-row :global(.ic),.folder-filter :global(.ic),.play-folder :global(.ic){width:16px;height:16px;flex:none}
.folder-error{color:var(--danger);padding:6px 0}
.folder-more{width:100%;margin-top:8px}
button:focus-visible,input:focus-visible,h3:focus-visible{outline:2px solid var(--acc);outline-offset:2px}
@media(max-width:420px){.folder-heading{gap:6px}.play-folder{min-height:42px}.folder-row{min-height:54px}.folder-heading>div{min-width:80px}}
</style>
