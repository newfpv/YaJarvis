<script>
  // Иконки панели: как в теме, стандартные или свой набор; загрузка и образец с именами.
  import { onMount } from "svelte";
  import { ICONS, icon, plural, toast } from "#helpers/core.js";
  import { ICON_NAMES, LINE_ATTRS, SHAPE_ATTRS, packFile, readPack } from "#helpers/iconPack.js";
  import { STANDARD, addIconPack, chooseIconPack, loadIconPack, loadIconPacks, removeIconPack } from "#state/iconPack.js";
  import { SHAPES } from "../../home-assistant/components/model.js";

  const PREVIEW = ["home", "music", "grid", "tune", "mic", "speaker", "sun", "cloud", "clock", "heart", "shield", "bolt"];
  // Меняется, когда сменили тему или её набор: тогда перечитываем список.
  let { themeKey = "" } = $props();
  let data = $state.raw({ active: "", packs: [] });
  let busy = $state("");
  let confirmId = $state("");
  let confirmTimer;
  let fileInput = $state();
  let choice = $derived(data.active || "");
  let fromTheme = $derived(data.packs.find((pack) => pack.id === data.theme?.icon_pack));
  let own = $derived(data.packs.find((pack) => pack.id === choice));
  let shown = $derived(own || (choice ? undefined : fromTheme)); // чей рисунок сейчас в панели
  let preview = $derived(shown?.preview || ICONS);
  let note = $derived(shown
    ? [shown.author, `${shown.count} ${plural(shown.count, "иконка", "иконки", "иконок")}`].filter(Boolean).join(" · ")
    : "Рисунки YaJarvis");

  let sample = $state("");
  onMount(() => {
    sample = sampleUrl();
    return () => { clearTimeout(confirmTimer); URL.revokeObjectURL(sample); };
  });
  $effect(() => {
    void themeKey;
    void refresh().catch((e) => toast(e.message, true));
  });

  async function refresh() { data = await loadIconPacks(); }

  async function run(name, work) {
    if (busy) return;
    busy = name;
    try {
      await work();
      await refresh();
    } catch (e) { toast(e.message, true); }
    finally { busy = ""; }
  }

  function onFiles(event) {
    const files = [...event.currentTarget.files];
    event.currentTarget.value = "";
    if (!files.length) return;
    void run("add", async () => {
      const res = await addIconPack(await readPack(files));
      const count = res.pack.count;
      toast(`Набор «${res.pack.name}» включён: ${count} ${plural(count, "иконка", "иконки", "иконок")}`
        + (res.skipped.length ? `, не прочитано ${res.skipped.length}` : ""));
    });
  }

  function remove(pack) {
    clearTimeout(confirmTimer);
    if (confirmId !== pack.id) {
      confirmId = pack.id;
      confirmTimer = setTimeout(() => { confirmId = ""; }, 4000);
      return;
    }
    confirmId = "";
    void run(pack.id, async () => { await removeIconPack(pack.id); toast("Набор удалён"); });
  }

  const fileUrl = (text) => URL.createObjectURL(new Blob([text], { type: "application/json" }));

  function download(pack) {
    void run(pack.id, async () => {
      const full = await loadIconPack(pack.id);
      const link = document.createElement("a");
      link.href = fileUrl(packFile(full.name, full.icons, full.author || "", SHAPE_ATTRS));
      link.download = pack.id + ".json";
      link.click();
      setTimeout(() => URL.revokeObjectURL(link.href), 10_000);
    });
  }

  // Образец — стандартные значки под всеми именами, которые понимает панель.
  function sampleUrl() {
    const names = Object.keys(ICON_NAMES).filter((name) => ICONS[name] || SHAPES[name]);
    return fileUrl(packFile("Мои иконки", Object.fromEntries(names.map((name) => [name, ICONS[name] || SHAPES[name]])), "", LINE_ATTRS));
  }
</script>

<section class="sec" id="icons">
  <div class="sec-h">
    <h2>Иконки</h2>
    <p>Свой выбор здесь важнее темы. Чего в наборе нет, остаётся стандартным.</p>
  </div>
  <div class="sec-b">
    <div class="f">
      <label for="icons-pick">Иконки панели</label>
      <select id="icons-pick" class="fit" value={choice} disabled={!!busy} onchange={(e) => { const id = e.currentTarget.value; void run("pick", () => chooseIconPack(id)); }}>
        <option value="">Как в теме: {fromTheme?.name || "стандартные"}</option>
        <option value={STANDARD}>Стандартные</option>
        {#each data.packs as pack (pack.id)}<option value={pack.id}>{pack.name} (свои)</option>{/each}
      </select>
      <small>{note}</small>
    </div>
    <div class="now">
      <div class="now-i" aria-hidden="true">
        {#each PREVIEW as name (name)}
          <svg class={["ic", !preview[name] && "none"]} viewBox="0 0 24 24">{@html preview[name] || ICONS[name]}</svg>
        {/each}
      </div>
      {#if own}
        <div class="now-a">
          <button type="button" class="btn save" disabled={!!busy} onclick={() => download(own)}>Скачать</button>
          <button type="button" class={["btn", "danger", "del", confirmId !== own.id && "ghost"]} disabled={!!busy} aria-label={"Удалить набор " + own.name} onclick={() => remove(own)}>
            {#if confirmId === own.id}Удалить?{:else}{@html icon("trash")}{/if}
          </button>
        </div>
      {/if}
    </div>
    <div class="f">
      <label for="icons-file">Добавить набор</label>
      <span class="ctl">
        <input type="file" bind:this={fileInput} accept=".zip,.json,.svg" multiple hidden onchange={onFiles}>
        <button id="icons-file" type="button" class="btn even" disabled={!!busy} onclick={() => fileInput.click()}>
          {busy === "add" ? "Читаю…" : "Выбрать файлы"}
        </button>
      </span>
      <small>ZIP с SVG, набор Iconify в JSON или несколько SVG. Подходят Lucide, Tabler, Phosphor, Material, Remix и другие: нужное найдётся по именам файлов. <a href={sample} download="yajarvis-icons.json">Скачать образец</a></small>
    </div>
  </div>
</section>

<style>
  .now { display: flex; align-items: center; justify-content: space-between; gap: 8px 16px; flex-wrap: wrap; }
  .now-i { display: flex; flex-wrap: wrap; gap: 6px 11px; color: var(--fg); }
  .now-i .ic { width: 20px; height: 20px; }
  /* Этих значков в наборе нет: остаются стандартные. */
  .now-i .none { opacity: .3; }
  .now-a { display: flex; gap: 8px; }
  small a { color: var(--acc-ink); white-space: nowrap; }
  /* «Скачать» с корзиной занимают столько же, сколько кнопка в соседней строке. */
  .now-a .save { min-width: 104px; }
  .now-a .del:has(:global(.ic)) { width: 40px; padding: 0; }
  @media (max-width: 560px) {
    .now-i { flex: 1 0 100%; flex-wrap: nowrap; justify-content: space-between; gap: 4px; }
    .now-a { flex: 1; }
    .now-a .btn { min-height: 42px; }
    .now-a .save { flex: 1; }
    .now-a .del:has(:global(.ic)) { width: 48px; }
    .f .ctl .btn { flex: 1; }
  }
</style>
