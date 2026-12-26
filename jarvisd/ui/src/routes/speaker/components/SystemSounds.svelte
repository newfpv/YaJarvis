<script>
  import { androidPanel } from "#helpers/platform.js";
  import { onMount } from "svelte";
  import { api, upload, toast } from "#helpers/core.js";
  import SettingSelect from "#components/SettingSelect.svelte";

  let { settings, pending, save } = $props();
  const url = "/api/sounds";
  const controller = new AbortController();
  const { signal } = controller;
  let catalog = $state(null);
  let busy = $state("");
  let error = $state("");
  let resetId = $state("");
  let mode = $derived(settings.wake_reply_enabled === false ? "off" : settings.wake_reply_sound || "voice");
  const groups = [
    ["Разговор", ["spotter_start", "spotter_cancel", "error"]],
    ["Колонка", ["volume_up", "volume_down", "volume", "timer", "notification"]],
    ...androidPanel ? [] : [["Устройства", ["on", "off", "bluetooth_on", "bluetooth_off"]]],
  ];
  function setMode(value) {
    return save("wake_reply_sound", () => ({
      wake_reply_enabled: value !== "off",
      ...(value === "off" ? {} : { wake_reply_sound: value }),
    }), "Отклик сохранён");
  }
  async function load() {
    error = "";
    try { catalog = await api("GET", url, undefined, { signal }); }
    catch (e) { if (!signal.aborted) error = e.message; }
  }
  onMount(() => { void load(); return () => controller.abort(); });

  async function action(item, op, file) {
    if (busy) return;
    resetId = "";
    const path = url + "/" + encodeURIComponent(item.id);
    busy = op + item.id;
    try {
      if (op === "play") {
        await api("POST", path + "/play", {}, { signal });
      } else if (op === "reset") {
        catalog = await api("DELETE", path, undefined, { signal });
        toast("Стандартный звук восстановлен");
      } else {
        if (!file?.size || file.size > catalog.max_bytes) throw new Error("Выберите непустой файл до 512 КиБ.");
        catalog = await upload("PUT", path, file, { signal });
        toast("Звук сохранён на колонке");
      }
    } catch (e) {
      if (!signal.aborted) toast(e.message, true);
    } finally { busy = ""; }
  }
</script>

<section class="sec">
  <div class="sec-h"><h2>Отклик на слово</h2></div>
  <div class="sec-b">
    <div class="f">
      <label for="cue-mode">Чем откликаться</label>
      <SettingSelect id="cue-mode" label="Чем откликаться" value={mode}
        options={[["alice", "Системным звуком"], ["voice", "Голосом"], ["off", "Без отклика"]]}
        disabled={pending.has("wake_reply_sound")} onchange={setMode} />
      <small>{mode === "alice" ? "Сигнал отмены прозвучит при остановке разговора или если после активации ничего не сказать." : "Для звуков активации и отмены выберите «Системным звуком»."}</small>
    </div>
  </div>
</section>
{#if error}
  <p role="alert">{error}</p><button class="btn" type="button" onclick={load}>Повторить</button>
{:else if !catalog}
  <p role="status">Загружаем звуки…</p>
{:else}
  {#each groups as [title, ids]}
    <section class="sec">
      <div class="sec-h"><h2>{title}</h2>
        {#if title === "Разговор"}<p>MP3, WAV или Ogg Opus до 512 КиБ. Прослушивание на колонке.</p>{/if}
      </div>
      <div class="sec-b">
        {#each catalog.sounds.filter(item => ids.includes(item.id)) as item (item.id)}
          {@const playing = busy === "play" + item.id}
          {@const resetting = resetId === item.id}
          <div class="cue">
            <button type="button" class="listen" disabled={!!busy} aria-label={"Послушать на колонке — " + item.name}
              onclick={() => action(item, "play")}>
              {#if playing}<span class="playing" aria-hidden="true"><i></i><i></i><i></i></span>{:else}<svg width="16" height="16" viewBox="0 0 16 16" aria-hidden="true"><path fill="currentColor" d="M4 2.4a.7.7 0 0 1 1-.6l9 5.6a.7.7 0 0 1 0 1.2l-9 5.6a.7.7 0 0 1-1-.6z"/></svg>{/if}
              <span class="about">
                <strong>{item.name}</strong>
                <small class:custom={item.custom}>{item.custom ? "Свой · " + item.format.toUpperCase() : "Стандартный"} · до {(item.max_ms / 1000).toLocaleString("ru-RU")} с</small>
              </span>
            </button>
            <div class="actions">
              {#if resetting}
                <button class="btn" type="button" disabled={!!busy} onclick={() => action(item, "reset")}>Вернуть стандартный</button>
                <button class="reset" type="button" onclick={() => resetId = ""}>Отмена</button>
              {:else}
                <input hidden type="file" accept=".mp3,.ogg,.opus,.wav,audio/mpeg,audio/ogg,audio/wav"
                  aria-label={"Загрузить звук — " + item.name}
                  onchange={(event) => {
                    const input = event.currentTarget;
                    const file = input.files?.[0];
                    input.value = "";
                    if (file) void action(item, "upload", file);
                  }} />
                <button class="btn" type="button" disabled={!!busy} aria-label={"Заменить звук — " + item.name}
                  onclick={(event) => event.currentTarget.previousElementSibling.click()}>
                  {busy === "upload" + item.id ? "Загрузка…" : "Заменить"}
                </button>
                {#if item.custom}
                  <button class="reset" type="button" disabled={!!busy} aria-label={"Сбросить звук — " + item.name} onclick={() => resetId = item.id}>Сбросить</button>
                {/if}
              {/if}
            </div>
          </div>
        {/each}
      </div>
    </section>
  {/each}
  <p class="note">Здесь меняются сигналы Джарвиса. {androidPanel ? "Мелодии отдельных будильников имеют приоритет." : "Голосовые подтверждения Алисы и мелодии отдельных будильников имеют приоритет."}</p>
{/if}

<style>
  .cue { display:grid; grid-template-columns:minmax(0,1fr) auto; gap:12px; align-items:center; padding:14px 0; }
  .cue + .cue { border-top:1px solid var(--soft-line); }
  .listen { display:grid; grid-template-columns:38px minmax(0,1fr); gap:12px; align-items:center; min-height:48px; text-align:left; color:var(--acc); background:none; padding:0; border:0; border-radius:12px; cursor:pointer; font:inherit; }
  .listen svg, .playing { box-sizing:border-box; width:38px; height:38px; background:color-mix(in srgb,var(--acc) 12%,transparent); border-radius:50%; padding:11px; transition:background .15s; }
  .listen:hover :is(svg,.playing) { background:color-mix(in srgb,var(--acc) 22%,transparent); }
  /* Три полоски в кружке, пока звук играет на колонке. */
  .playing { display:flex; align-items:center; justify-content:center; gap:3px; padding:0; }
  .playing i { width:3px; height:12px; border-radius:2px; background:currentColor; animation:cue-eq .9s ease-in-out infinite; }
  .playing i:nth-child(2) { animation-delay:.15s; }
  .playing i:nth-child(3) { animation-delay:.3s; }
  @keyframes cue-eq { 0%,100% { transform:scaleY(.4); } 50% { transform:scaleY(1); } }
  @media (prefers-reduced-motion:reduce) { .playing i { animation:none; } }
  .about { display:grid; gap:4px; color:var(--fg); overflow-wrap:anywhere; }
  .about strong { font-size:14px; font-weight:550; }
  .about small, .note { font-size:12px; color:var(--fg3); line-height:1.55; }
  .about .custom { color:var(--acc); }
  .actions { display:flex; align-items:center; gap:10px; flex-wrap:wrap; }
  .actions .btn { font-size:13px; padding:8px 13px; min-height:36px; }
  .reset { border:0; background:none; padding:8px 0; color:var(--fg2); cursor:pointer; font:inherit; font-size:13px; }
  .reset:hover { color:var(--fg); }
  button:disabled { opacity:.58; cursor:wait; }
  .cue input[hidden] { display:none; }
  .sec-b { container-type:inline-size; }
  @container (max-width: 470px) {
    .cue { grid-template-columns:minmax(0,1fr); gap:8px; }
    .actions { padding-left:50px; }
  }
</style>
