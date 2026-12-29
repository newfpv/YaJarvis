<script module>
  const DAYS = ["Пн","Вт","Ср","Чт","Пт","Сб","Вс"];
  const PRESETS = [["Один раз", []], ["Будни", [0,1,2,3,4]], ["Выходные", [5,6]], ["Каждый день", [0,1,2,3,4,5,6], "Ежедневно"]];
  const FADES = [[61, "Как у Алисы"], [0, "Сразу"], [15, "За 15 с"], [30, "За 30 с"], [60, "За минуту"], [120, "За 2 минуты"]];
  const DISMISS = [["both", "Кнопкой и голосом"], ["button", "Только кнопкой"], ["voice", "Только голосом"]];
  const SHIFTS = [5, 10, 15, 30];

  function repeatText(days) {
    const key = [...days].sort().join(",");
    return PRESETS.find(([, d]) => d.join(",") === key)?.[0] || days.length + " дн. в неделю";
  }

  function provider(id) {
    return id === "youtube" ? "YouTube" : id === "yandex-music" ? "Яндекс Музыка" : id || "";
  }

  function soundName(sound) {
    if (sound?.stream_url) return provider(sound.stream_provider) || "Ссылка";
    return sound?.custom ? sound.name : "Общая для всех будильников";
  }
</script>

<script>
  // Будильник целиком: время, повтор, название, мелодия, громкость, нарастание и как выключать.
  import SettingSelect from "#components/SettingSelect.svelte";
  import { onMount, untrack } from "svelte";
  import { api, icon, upload } from "#helpers/core.js";
  import { household } from "#state/house.js";
  import { S } from "#state/panelState.js";

  let { item, busy, change, providers = [], defaultSound = null, onClose } = $props();
  const original = untrack(() => item);
  const id = original.id;
  const path = id ? "/" + encodeURIComponent(id) : "";
  const savedMode = original.stream_url ? "link" : original.sound?.custom ? "file" : "default";

  let dialog;
  let picker = $state();
  let time = $state(original.time || "07:30");
  let repeat = $state([...(original.repeat_days || [])]);
  let label = $state(original.label || "");
  let volume = $state(Math.min(10, Math.max(1, Math.round(Number(original.volume) || 7))));
  let fade = $state(Number.isFinite(original.fade_in_s) ? original.fade_in_s : 61);
  let dismiss = $state(original.dismiss_mode || (S.settings?.alarm_button_only ? "button" : "both"));
  let mode = $state(savedMode);
  let url = $state(original.stream_url || "");
  let file = $state.raw(null);
  let testing = $state(false);
  let working = $state(false);
  let error = $state("");
  let deleting = $state(false);
  let testTimer;

  let locked = $derived(busy || working);
  let sources = $derived([
    ["default", "Стандартная"], ["file", "Свой файл"],
    ...(providers.length || mode === "link" ? [["link", "Ссылка на музыку"]] : []),
  ]);
  let volumeText = $derived(fade === 61 && volume > 1 ? `10% → ${volume * 10}%` : fade > 0 && fade !== 61 ? `0 → ${volume * 10}%` : `${volume * 10}%`);
  let canTest = $derived(mode === "link" ? !!url.trim() : mode === "file" ? !file && savedMode === "file" : true);
  let ready = $derived(!!time && (mode !== "link" || !!url.trim()) && (mode !== "file" || !!file || savedMode === "file"));

  onMount(() => {
    dialog.showModal();
    return () => { clearTimeout(testTimer); dialog.close(); };
  });

  function shift(minutes) {
    const [h, m] = (time || "07:30").split(":").map(Number);
    const total = ((h * 60 + m + minutes) % 1440 + 1440) % 1440;
    time = String(Math.floor(total / 60)).padStart(2, "0") + ":" + String(total % 60).padStart(2, "0");
  }

  function toggleDay(n) {
    repeat = repeat.includes(n) ? repeat.filter(d => d !== n) : [...repeat, n].sort();
  }

  function pick(event) {
    const chosen = event.currentTarget.files?.[0];
    event.currentTarget.value = "";
    if (!chosen) return;
    if (chosen.size > 8 * 1024 * 1024) { error = "Файл больше 8 МБ: выберите покороче или сожмите в MP3"; return; }
    error = "";
    file = chosen;
    mode = "file";
  }

  function payload() {
    const data = { kind: "alarm", time, label: label.trim(), repeat_days: repeat, volume, fade_in_s: fade, dismiss_mode: dismiss };
    if (mode === "link") data.stream_url = url.trim();
    else if (id && savedMode === "link") data.stream_url = "";
    return data;
  }

  async function test() {
    if (locked) return;
    working = true;
    error = "";
    try {
      const endpoint = id ? "/api/timers" + path + "/sound/test" : "/api/timers/alarm-sound/test";
      const body = testing ? { stream_url: "" } : mode === "link" ? { stream_url: url.trim() } : id && mode === "default" ? { use_default: true } : id ? { stream_url: "" } : undefined;
      const res = await api("POST", endpoint, body);
      testing = !!res?.playing;
      clearTimeout(testTimer);
      if (testing) testTimer = setTimeout(() => testing = false, 10500);
    } catch (e) { error = e.message; }
    finally { working = false; }
  }

  async function save() {
    if (locked) return;
    error = "";
    try {
      if (deleting) {
        if (await change("DELETE", path)) dialog.close();
        return;
      }
      const res = await change(id ? "PUT" : "POST", path, payload());
      if (!res) return;
      const target = id || res.item?.id;
      working = true;
      if (target && mode === "file" && file) {
        await upload("POST", "/api/timers/" + encodeURIComponent(target) + "/sound?name=" + encodeURIComponent(file.name), file);
      } else if (id && mode === "default" && savedMode === "file") {
        await api("DELETE", "/api/timers" + path + "/sound");
      }
      dialog.close();
    } catch (e) { error = e.message; }
    finally { working = false; }
  }
</script>

<dialog class="schedule-dialog alarm-editor" bind:this={dialog} aria-labelledby="alarm-title"
  closedby={locked ? "none" : "any"} oncancel={e => { if (locked) e.preventDefault(); }} onclose={onClose}>
  <form onsubmit={e => { e.preventDefault(); void save(); }}>
    <header>
      <div>
        <h2 id="alarm-title">{deleting ? "Удалить будильник?" : id ? "Будильник" : "Новый будильник"}</h2>
        {#if $household?.name}<span>{$household.name}</span>{/if}
      </div>
      <button type="button" class="close" disabled={locked} aria-label="Закрыть" onclick={() => dialog.close()}>{@html icon("x")}</button>
    </header>

    {#if deleting}
      <p class="gone">{original.time} · {original.label || "Будильник"}</p>
    {:else}
      <div class="clock">
        <input id="quick-alarm" type="time" required aria-label="Время" bind:value={time}>
        <span>{repeatText(repeat)}</span>
      </div>
      {#if id}
        <div class="shifts" role="group" aria-label="Перенести">
          {#each SHIFTS as minutes}
            <button type="button" onclick={() => shift(minutes)}>+{minutes} мин</button>
          {/each}
        </div>
      {/if}

      <div class="days" role="group" aria-label="Дни повтора">
        {#each DAYS as day, n}
          <button type="button" aria-pressed={repeat.includes(n)} class:weekend={n > 4} onclick={() => toggleDay(n)}>{day}</button>
        {/each}
      </div>
      <div class="presets">
        {#each PRESETS as [name, days, short]}
          <button type="button" aria-pressed={repeatText(repeat) === name} onclick={() => repeat = [...days]}>{short || name}</button>
        {/each}
      </div>

      <input class="name" type="text" maxlength="80" placeholder="Название — например, Работа" aria-label="Название" bind:value={label}>

      <div class="rows">
        <div class="row">
          <span class="ic-wrap">{@html icon("music")}</span>
          <span class="what">Мелодия<small>{mode === "default" ? soundName(defaultSound) : mode === "file" ? (file?.name || (savedMode === "file" ? original.sound?.name : "Файл не выбран")) : "YouTube или Яндекс Музыка"}</small></span>
          <SettingSelect label="Мелодия" value={mode} options={sources}
            onchange={next => { mode = next; if (next === "file" && !file && savedMode !== "file") picker.click(); }} />
        </div>
        {#if mode === "file"}
          <div class="row sub">
            <button type="button" class="link" disabled={locked} onclick={() => picker.click()}>
              {@html icon("upload")}{file || savedMode === "file" ? "Выбрать другой файл" : "Выбрать файл"}
            </button>
            <small>MP3, WAV или Ogg до 8 МБ</small>
          </div>
        {:else if mode === "link"}
          <div class="row sub">
            <input class="url" type="url" required placeholder="https://music.yandex.ru/… или youtube.com/…" aria-label="Ссылка на трек или плейлист" bind:value={url}>
          </div>
        {/if}

        <div class="row volume">
          <span class="ic-wrap">{@html icon("speaker")}</span>
          <span class="what">Громкость<small>{volumeText}</small></span>
          <input type="range" min="1" max="10" step="1" aria-label="Громкость будильника" bind:value={volume}>
        </div>
        <div class="row">
          <span class="ic-wrap">{@html icon("sun")}</span>
          <span class="what">Нарастание<small>{fade === 61 ? "С 10% за минуту" : fade ? "Плавно с тишины" : "Сразу на всю громкость"}</small></span>
          <SettingSelect label="Нарастание громкости" value={fade} options={FADES} onchange={next => fade = next} />
        </div>
        <div class="row">
          <span class="ic-wrap">{@html icon("mic")}</span>
          <span class="what">Выключать<small>{dismiss === "button" ? "Голос не остановит" : dismiss === "voice" ? "Кнопка паузы не остановит" : "«Стоп» или кнопка паузы"}</small></span>
          <SettingSelect label="Как выключать будильник" value={dismiss} options={DISMISS} onchange={next => dismiss = next} />
        </div>
      </div>

      <input type="file" hidden bind:this={picker} accept=".mp3,.wav,.ogg,.opus,audio/mpeg,audio/wav,audio/x-wav,audio/ogg,audio/opus" onchange={pick}>
      {#if canTest}
        <button type="button" class="test" disabled={locked} onclick={test}>
          {@html icon(testing ? "pause" : "play")}{testing ? "Остановить" : "Послушать мелодию"}
        </button>
      {/if}
    {/if}

    {#if error}<p class="err" role="alert">{error}</p>{/if}
    <footer>
      {#if id && !deleting}
        <button type="button" disabled={locked} class="btn ghost danger" aria-label="Удалить"
          onclick={() => { deleting = true; error = ""; }}>{@html icon("trash")}</button>
      {/if}
      <button type="button" class="btn ghost" disabled={locked}
        onclick={() => { if (deleting) { deleting = false; error = ""; } else dialog.close(); }}>Отмена</button>
      <button type="submit" class="btn primary save" disabled={locked || (!deleting && !ready)}>
        {deleting ? "Удалить" : id ? "Сохранить" : "Поставить"}
      </button>
    </footer>
  </form>
</dialog>

<style>
  :global(body:has(dialog.alarm-editor[open])) {overflow:hidden}
  dialog.alarm-editor {
    position:fixed;inset:0;margin:auto;padding:0;width:min(430px,calc(100vw - 24px));
    max-width:none;max-height:calc(100dvh - 24px);overflow:auto;overscroll-behavior:contain;
    color:var(--fg);background:var(--card);border:1px solid color-mix(in srgb,var(--fg) 11%,transparent);border-radius:24px;
    box-shadow:0 20px 85px #0008;scrollbar-width:none;
  }
  dialog::backdrop {background:#08080d99;backdrop-filter:blur(8px)}
  form {display:grid;grid-template-columns:minmax(0,1fr);gap:16px;padding:clamp(16px,5vw,24px);margin:0}
  header,footer {display:flex;align-items:center;gap:8px;justify-content:space-between}
  header h2 {margin:0;font:650 19px/1.35 var(--sans)}
  header span {color:var(--fg2);font-size:13px;font-weight:500}
  .close {
    align-self:flex-start;display:inline-flex;align-items:center;justify-content:center;width:40px;height:40px;
    border:0;border-radius:12px;color:var(--fg2);background:none;cursor:pointer;
  }
  .close:hover {color:var(--fg);background:color-mix(in srgb,var(--fg) 6%,transparent)}
  .close :global(.ic) {width:18px;height:18px}
  p {margin:0;overflow-wrap:anywhere}
  .gone {color:var(--ink2);font-weight:600}

  .clock {display:grid;justify-items:center;gap:2px}
  .clock input {
    width:auto;min-width:0;max-width:100%;height:auto;min-height:0;padding:2px 8px;border:0;background:none;color:var(--fg);text-align:center;
    font:750 clamp(52px,17vw,68px)/1.2 var(--sans);letter-spacing:-.03em;font-variant-numeric:tabular-nums;
    border-radius:16px;color-scheme:inherit;
  }
  .clock input::-webkit-calendar-picker-indicator {display:none}
  .clock input:hover {background:color-mix(in srgb,var(--fg) 4%,transparent)}
  .clock span {color:var(--acc-ink);font:600 13px/1.4 var(--sans)}
  .shifts,.presets {display:grid;grid-template-columns:repeat(4,minmax(0,1fr));gap:6px;margin-top:-6px}
  .shifts button,.presets button {
    min-height:32px;padding:0 4px;border:0;border-radius:99px;white-space:nowrap;background:none;color:var(--fg2);
    font:600 12.5px var(--sans);cursor:pointer;box-shadow:inset 0 0 0 1px var(--line2);
  }
  .shifts button:hover,.presets button:hover {color:var(--fg);background:color-mix(in srgb,var(--fg) 4%,transparent)}
  .presets button[aria-pressed=true] {color:var(--acc-ink);box-shadow:inset 0 0 0 1px #ff8c4366;background:var(--acc-soft)}
  .days {display:grid;grid-template-columns:repeat(7,minmax(0,1fr));gap:6px}
  .days button {
    aspect-ratio:1;max-height:46px;min-height:38px;border:0;border-radius:50%;background:var(--raise);color:var(--ink2);
    font:650 13px var(--sans);cursor:pointer;transition:background .15s,color .15s;
  }
  .days button.weekend {color:var(--fg2)}
  .days button:hover {background:var(--raise2)}
  .days button[aria-pressed=true] {background:var(--acc);color:var(--on-acc)}
  .name,.url {
    width:100%;min-width:0;min-height:46px;padding-inline:14px;background:var(--bg);color:var(--fg);
    font:600 15px/1.3 var(--sans);border:1px solid var(--line2);border-radius:14px;outline-offset:-1px;box-shadow:none;
  }

  .rows {display:grid;border-radius:18px;background:var(--bg);box-shadow:inset 0 0 0 1px var(--line)}
  .row {display:flex;align-items:center;gap:12px;min-height:58px;padding:8px 12px 8px 14px;min-width:0}
  .row + .row:not(.sub) {border-top:1px solid var(--soft-line, var(--line))}
  .row.sub {min-height:0;padding-top:0;padding-left:52px;gap:10px;flex-wrap:wrap}
  .row.sub small {color:var(--fg3);font-size:12px}
  .ic-wrap {display:grid;place-items:center;flex:none;width:28px;height:28px;border-radius:9px;background:var(--acc-soft);color:var(--acc-ink)}
  .ic-wrap :global(.ic) {width:15px;height:15px}
  .what {flex:1;min-width:0;display:grid;font:600 14px/1.35 var(--sans)}
  .what small {color:var(--fg2);font:500 12px/1.4 var(--sans);overflow:hidden;text-overflow:ellipsis;white-space:nowrap}
  .row :global(select) {flex:none;max-width:48%;min-height:38px;font-size:13px}
  .volume input {flex:0 1 46%;min-width:96px;margin:0;height:28px;accent-color:var(--acc)}
  .link {
    display:inline-flex;align-items:center;gap:6px;min-height:34px;padding:0 12px;border:0;border-radius:10px;
    background:var(--raise);color:var(--ink2);font:600 13px var(--sans);cursor:pointer;
  }
  .link:hover {background:var(--raise2)}
  .link :global(.ic) {width:14px;height:14px}
  .url {min-height:40px;font-size:13px;flex:1;background:var(--card)}
  .test {
    justify-self:center;display:inline-flex;align-items:center;gap:7px;min-height:36px;padding:0 14px;border:0;
    border-radius:99px;background:none;color:var(--acc-ink);font:650 13px var(--sans);cursor:pointer;margin-top:-4px;
  }
  .test:hover {background:var(--acc-soft)}
  .test :global(.ic) {width:13px;height:13px}
  .err {color:var(--bad);font-size:13px}
  .btn {min-height:44px}
  .btn.ghost {border:0;padding:0 12px}
  footer {justify-content:flex-end;border-top:1px solid var(--soft-line, var(--line));padding-top:16px}
  footer .danger {margin-right:auto}
  button:disabled {opacity:.55;cursor:default}
  @media(max-width:390px) {
    .row {gap:10px;padding-inline:10px 8px}
    .row.sub {padding-left:48px}
    footer {gap:4px}
    footer .btn {padding:0 10px;font-size:13px}
  }
  @media(max-width:359px) {
    .ic-wrap {display:none}
    .row.sub {padding-left:10px}
    .row :global(select) {max-width:52%}
  }
</style>
