<script>
  // Шрифт панели: как в теме, стандартный, Google Fonts или свой файл.
  import { onMount } from "svelte";
  import { icon, toast } from "#helpers/core.js";
  import { DEFAULT_FONT, readFont } from "#helpers/fonts.js";
  import { addFont, chooseFont, fontLabel, fontOptions, loadFonts, removeFont } from "#state/fonts.js";

  // Меняется, когда сменили тему или её шрифт: тогда перечитываем список.
  let { themeKey = "" } = $props();
  let data = $state.raw({ active: "", fonts: [] });
  let busy = $state("");
  let confirmId = $state("");
  let confirmTimer;
  let fileInput = $state();
  let own = $derived(data.fonts.find((font) => "file:" + font.id === data.active));

  onMount(() => () => clearTimeout(confirmTimer));
  $effect(() => {
    void themeKey;
    void refresh().catch((e) => toast(e.message, true));
  });

  async function refresh() { data = await loadFonts(); }

  async function run(name, work) {
    if (busy) return;
    busy = name;
    try { await work(); } catch (e) { toast(e.message, true); }
    try { await refresh(); } catch { /* список перечитаем при следующем изменении */ }
    busy = "";
  }

  function onFiles(event) {
    const files = [...event.currentTarget.files];
    event.currentTarget.value = "";
    if (files.length) void run("add", async () => {
      const res = await addFont(await readFont(files));
      toast(`Шрифт «${res.font.name}» включён`);
    });
  }

  function remove(font) {
    clearTimeout(confirmTimer);
    if (confirmId !== font.id) {
      confirmId = font.id;
      confirmTimer = setTimeout(() => { confirmId = ""; }, 4000);
      return;
    }
    confirmId = "";
    void run(font.id, async () => { await removeFont(font.id); toast("Шрифт удалён"); });
  }

  const weights = (font) => font.weights.map((weight) => (weight.includes(" ") ? "все начертания" : weight)).join(", ");
</script>

<section class="sec" id="fonts">
  <div class="sec-h">
    <h2>Шрифт</h2>
    <p>Выбор здесь важнее темы и действует на всех устройствах.</p>
  </div>
  <div class="sec-b">
    <div class="f">
      <label for="font-pick">Шрифт панели</label>
      <select id="font-pick" class="fit" value={data.active || ""} disabled={!!busy} onchange={(e) => { const font = e.currentTarget.value; void run("pick", () => chooseFont(font)); }}>
        <option value="">Как в теме: {fontLabel(data.theme?.font, data.fonts)}</option>
        <option value="standard">Стандартный: {DEFAULT_FONT}</option>
        {#each fontOptions(data.fonts, data.active) as option (option.value)}<option value={option.value}>{option.label}</option>{/each}
      </select>
      <small>Готовые шрифты каждое устройство загружает с Google Fonts. Без интернета текст останется стандартным.</small>
    </div>
    {#if own}
      <div class="own">
        <span><b>{own.name}</b><small>Свой файл на колонке: {weights(own)}</small></span>
        <button type="button" class={["btn", "danger", confirmId !== own.id && "ghost"]} disabled={!!busy} aria-label={"Удалить шрифт " + own.name} onclick={() => remove(own)}>
          {#if confirmId === own.id}Удалить?{:else}{@html icon("trash")}{/if}
        </button>
      </div>
    {/if}
    <div class="f">
      <label for="font-file">Свой шрифт</label>
      <span class="ctl">
        <input type="file" bind:this={fileInput} accept=".woff2,.woff,.ttf,.otf" multiple hidden onchange={onFiles}>
        <button id="font-file" type="button" class="btn even" disabled={!!busy} onclick={() => fileInput.click()}>{busy === "add" ? "Загружаю…" : "Загрузить файл"}</button>
      </span>
      <small>WOFF2, WOFF, TTF или OTF до 4 МБ, хранится на колонке. Несколько начертаний одного шрифта выбирайте вместе.</small>
    </div>
  </div>
</section>

<style>
  .own { display: flex; align-items: center; justify-content: space-between; gap: 12px; }
  .own span { min-width: 0; }
  .own b { font-weight: 600; font-size: 14px; overflow-wrap: anywhere; }
  .own .btn:has(:global(.ic)) { width: 40px; padding: 0; }
  .own small { display: block; color: var(--fg2); font-size: 12.5px; }
  @media (max-width: 560px) { #font-file { flex: 1; } }
</style>
