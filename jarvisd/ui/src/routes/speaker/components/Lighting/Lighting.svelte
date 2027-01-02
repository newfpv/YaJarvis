<script module>
  const styleOptions = [
    ["builtin", "Джарвис"],
    ["native", "Алиса"],
  ];
  // На кольце остались «Капли»; цвет капель — по обложке, свой или радуга RGB по кругу.
  const musicModes = [
    ["cover_one", "Один цвет"],
    ["gradient", "Градиент"],
    ["cover_two", "2 цвета"],
    ["cover_three", "3 цвета"],
    ["custom", "Свой"],
    ["rgb", "RGB"],
    ["alice", "Как у Алисы"],
  ];
  // Пресеты анимации спектра из прошивки Алисы.
  const alicePresets = [
    ["ball", "Шар"],
    ["disco", "Диско"],
    ["polar", "Сияние"],
    ["blink", "Вспышки"],
  ];
  const displayStyles = [
    ["bars", "Столбики"],
    ["eyes", "Глаза в такт музыке"],
    ["title", "Название трека"],
    ["elapsed", "От начала трека"],
    ["remaining", "До конца трека"],
    ["off", "Часы"],
  ];
  const orionStyles = [
    ["orion_spectrum", "Спектр · 21 столбик"],
    ["orion_columns", "Столбики · 11 с зазорами"],
    ["orion_mirror", "Зеркало · бас в центре"],
    ["orion_pulse", "Пульс · от середины"],
    ["orion_wave", "Волна · с отражением"],
  ];
  const clockDisplayStyles = [
    ["off", "Часы"],
    ["elapsed", "От начала трека"],
    ["remaining", "До конца трека"],
  ];
  const eyeStyles = [
    ["small", "Человечек с ручками"],
    ["big", "Большие глаза"],
    ["wave", "Волна из тирешек"],
  ];
  // Мини 2: что показывают часы, пока Джарвис слушает, думает и говорит.
  const mini2Talk = [
    ["alice", "Как у Алисы"],
    ["eyes", "Глазки Джарвиса"],
  ];
  const lamps = [["night", "Ночник"], ["lava", "Лава-лампа"], ["candle", "Свеча"]];
  const percent = (value) => value + "%";
</script>

<script>
  import SettingSelect from "#components/SettingSelect.svelte";
  import SettingRange from "#components/SettingRange.svelte";
  import { onMount } from "svelte";
  import { api, toast } from "#helpers/core.js";
  import { S, reload, speaker } from "#state/panelState.js";
  import DisplayAnimation from "./DisplayAnimation.svelte";
  import OrionAmbilight from "./OrionAmbilight.svelte";
  import styles from "./Lighting.module.css";

  let ambilightRetry = $state(0);

  let { clockFields, clockOn, brightness } = $props();
  let available = $derived(($speaker?.speaker || S.speaker).leds);
  let midi = $derived(($speaker?.speaker || S.speaker).model_id === "midi");
  let station2 = $derived(($speaker?.speaker || S.speaker).model_id === "station2");
  let brightnessLabel = $derived(station2 ? "Яркость панели" : "Яркость кольца");
  let musicLabel = $derived(station2 ? "Подсветка панели при воспроизведении" : "Кольцо в такт музыке");
  let availableMusicModes = $derived(station2 ? musicModes.filter(([id]) => id !== "alice") : musicModes);
  const controller = new AbortController();
  const { signal } = controller;
  const led = S.settings.led || {};
  let enabled = $state(!!led.enabled);
  let style = $state(led.style === "native" ? "native" : "builtin");
  let musicLighting = $state(led.music !== false);
  let savedMusicMode = $state(led.music_mode || "cover_two");
  let musicMode = $derived(station2 && savedMusicMode === "alice" ? "custom" : savedMusicMode);
  let usesCover = $derived(["cover_one", "cover_two", "cover_three", "gradient"].includes(musicMode));
  let musicColorLabel = $derived(usesCover ? "Цвет без обложки" : station2 ? "Цвет панели" : "Цвет капель");
  let musicColor = $state(led.music_color || "#8d5cff");
  let musicBrightness = $state(led.music_brightness || 100);
  let musicSensitivity = $state(led.music_sensitivity ?? 100);
  let musicSmoothness = $state(led.music_smoothness ?? 0);
  let ringBrightness = $state(led.brightness || 45);
  let clockOptions = $derived(S.speaker.model_id === "station3"
    ? [clockDisplayStyles[0], ...orionStyles, ...clockDisplayStyles.slice(1)] : clockDisplayStyles);
  let musicDisplay = $state([...displayStyles, ...orionStyles].some(([id]) => id === led.music_display) ? led.music_display : "bars");
  let clockMusicDisplay = $derived(clockOptions.some(([id]) => id === musicDisplay) ? musicDisplay : "off");
  let alicePreset = $state(led.alice_preset || "ball");
  let eyes = $state(led.eyes !== false);
  let eyeStyle = $state(eyeStyles.some(([id]) => id === led.eye_style) ? led.eye_style : "small");
  let moodsOn = $state(led.moods !== false);
  let mini2Eyes = $state(led.mini2_eyes === true);
  let mini2 = $derived(($speaker?.speaker || S.speaker).model_id === "mini2");
  let autoBrightness = $state(led.auto_brightness !== false);
  let calibration = $state(led.brightness_calibration || {});
  let calibrating = $state("");
  let aliceAnimations = $state(led.alice_animations !== false);
  let withAlice = $derived(!S.settings.standalone_no_alice);
  let lamp = $state(null);
  const plan = S.settings.lamp_schedule || {};
  let lampPlan = $state({ enabled: !!plan.enabled, lamp: plan.lamp || "night", from: plan.from || "22:00", to: plan.to || "07:00" });
  let ownLamps = $state([]);
  let lampsKnown = false;
  let lightSensor = $state(null);
  let ambient = $state(null);
  let lampVersion = 0;
  let saving = $state("");
  let supportsMusic = $derived(($speaker?.speaker || S.speaker)?.music_lighting);
  let supportsDisplay = $derived(($speaker?.speaker || S.speaker)?.display_animation);
  let supportsClockDisplay = $derived(($speaker?.speaker || S.speaker)?.clock_display);
  let ledPatterns = $derived($speaker?.speaker?.led_patterns || S.speaker?.led_patterns || { available: false, names: [] });

  onMount(() => {
    let timer;
    async function refresh() {
      if (!document.hidden) {
        const version = lampVersion;
        try {
          const state = await api("GET", "/api/leds/lamp", undefined, { signal });
          if (version === lampVersion && saving !== "lamp") lamp = state?.lamp || null;
          ownLamps = lamps.filter(([id]) => state?.lamps?.includes(id));
          lampsKnown = true;
          lightSensor = !!state?.light_sensor;
          ambient = state?.ambient;
        } catch {
          lightSensor ??= false;
          ambient = null;
        }
      }
      if (!signal.aborted && (!lampsKnown || lightSensor || ownLamps.length)) timer = setTimeout(refresh, autoBrightness ? 1000 : 3000);
    }
    if (available) void refresh();
    return () => { clearTimeout(timer); controller.abort(); };
  });

  /** Сохранить часть настроек подсветки; apply — обновить локальное состояние после успеха. */
  async function change(key, patch, apply, message = "") {
    if (saving) return;
    saving = key;
    try {
      await api("PUT", "/api/settings", { led: patch }, { signal });
      if (signal.aborted) return;
      apply();
      await reload();
      if (message && !signal.aborted) toast(message);
    } catch (error) {
      if (!signal.aborted) toast(error.message, true);
    } finally {
      saving = "";
    }
  }

  function toggle(next, key, apply, onMessage = "", offMessage = "") {
    void change(key, { [key]: next }, () => apply(next), next ? onMessage : offMessage);
  }

  async function setLamp(next) {
    if (saving) return;
    saving = "lamp";
    try {
      const state = await api("POST", "/api/leds/lamp", { lamp: next || "off" }, { signal });
      lampVersion++;
      lamp = state?.lamp || null;
    } catch (error) {
      if (!signal.aborted) toast(error.message, true);
    } finally {
      saving = "";
    }
  }

  /** Расписание ночника: шлём только изменённое, остальное ядро оставит как было. */
  async function changePlan(patch) {
    if (saving) return;
    saving = "lamp_schedule";
    try {
      await api("PUT", "/api/settings", { lamp_schedule: patch }, { signal });
      if (signal.aborted) return;
      lampPlan = { ...lampPlan, ...patch };
      await reload();
    } catch (error) {
      if (!signal.aborted) toast(error.message, true);
    } finally {
      saving = "";
    }
  }

  function enablePlan(enabled) {
    // На Мини есть только лава-лампа: ночника по умолчанию там нет.
    const own = ownLamps.some(([id]) => id === lampPlan.lamp);
    void changePlan(enabled && !own ? { enabled, lamp: ownLamps[0][0] } : { enabled });
  }

  function changePlanTime(event, key) {
    const input = event.currentTarget;
    const value = input.value;
    input.value = lampPlan[key];
    if (value) void changePlan({ [key]: value });
  }

  const rawText = (value) => value == null ? "не задана" : Number(value).toLocaleString("ru-RU", { maximumFractionDigits: 2 });

  /** Замер точки калибровки: медиана показаний датчика за 5 секунд. */
  async function captureCalibration(kind) {
    if (saving || calibrating) return;
    calibrating = kind;
    try {
      const samples = [];
      for (let i = 0; i < 10; i++) {
        const state = await api("GET", "/api/leds/lamp", undefined, { signal });
        if (signal.aborted) return;
        if (Number.isFinite(state?.ambient?.lux)) samples.push(state.ambient.lux);
        ambient = state?.ambient;
        if (i < 9) await new Promise((resolve) => setTimeout(resolve, 500));
      }
      if (samples.length < 5) throw new Error("Датчик не дал показаний, попробуйте ещё раз");
      samples.sort((a, b) => a - b);
      const mid = Math.floor(samples.length / 2);
      const median = samples.length % 2 ? samples[mid] : (samples[mid - 1] + samples[mid]) / 2;
      const next = { ...calibration, [kind]: median };
      await api("PUT", "/api/settings", { led: { brightness_calibration: next } }, { signal });
      calibration = next;
      await reload();
      toast(kind === "dark" ? "Тёмная точка сохранена для 1%" : "Светлая точка сохранена для 100%");
    } catch (error) {
      if (!signal.aborted) toast(error.message, true);
    } finally {
      calibrating = "";
    }
  }

  async function resetCalibration() {
    if (saving || calibrating) return;
    calibrating = "reset";
    try {
      await api("PUT", "/api/settings", { led: { brightness_calibration: null } }, { signal });
      calibration = {};
      await reload();
      toast("Калибровка сброшена, действует стандартная шкала");
    } catch (error) {
      if (!signal.aborted) toast(error.message, true);
    } finally {
      calibrating = "";
    }
  }

  async function preview(mode) {
    if (saving) return;
    saving = "preview";
    try {
      await api("POST", "/api/leds/preview", { mode }, { signal });
    } catch (error) {
      if (!signal.aborted) toast(error.message, true);
    } finally {
      saving = "";
    }
  }
</script>

{#snippet autoBrightnessField()}
  {#if lightSensor}
    <div class="f">
      <label for="led-auto-brightness">Автояркость</label>
      <SettingSelect id="led-auto-brightness" label="Автояркость" value={autoBrightness} disabled={!!saving}
        onchange={(next) => toggle(next, "auto_brightness", (v) => autoBrightness = v)} />
      <small>{#if ambient}{`${rawText(ambient.lux)} лк`}{#if autoBrightness && ambient.percent != null}{ambient.percent < 1 ? " · минимальная яркость" : ` · яркость ${ambient.percent}%`}{/if}{". "}{:else}Нет показаний датчика. {/if}{station2 ? "Подсветка подстраивается под освещение." : "Часы и подсветка подстраиваются под освещение."}</small>
    </div>
    <div class="f">
      <label for="led-calibration-dark">Калибровка автояркости</label>
      <span class={["ctl", styles.calibration]}>
        <button id="led-calibration-dark" type="button" class="btn" disabled={!!saving || !!calibrating}
          onclick={() => captureCalibration("dark")}>{calibrating === "dark" ? "Замеряю…" : "Темнота — 1%"}</button>
        <button type="button" class="btn" disabled={!!saving || !!calibrating}
          onclick={() => captureCalibration("bright")}>{calibrating === "bright" ? "Замеряю…" : "Свет — 100%"}</button>
        {#if calibration.dark != null || calibration.bright != null}
          <button type="button" class="btn" disabled={!!saving || !!calibrating} onclick={resetCalibration}>Сброс</button>
        {/if}
      </span>
      <small>Темнота — {rawText(calibration.dark)} · Свет — {rawText(calibration.bright)}.
        Замер идёт 5 секунд. Тёмную точку снимайте в самой тёмной обычной обстановке, светлую — при самом ярком обычном освещении комнаты, не фонариком в датчик.
        Пока заданы не обе точки, действует стандартная шкала.</small>
    </div>
  {/if}
{/snippet}

{#snippet lampField()}
  {#if ownLamps.length === 1}
    {@const [id, title] = ownLamps[0]}
    <div class="f">
      <label for="led-lamp">{title}</label>
      <SettingSelect id="led-lamp" label={title} value={lamp === id} disabled={!!saving} onchange={(on) => setLamp(on ? id : null)} />
      <small>Светит сверху, на индикаторе Алисы, пока не выключите. Во время разговора уступает ему место. Можно и голосом: «включи лава-лампу».</small>
    </div>
  {:else if ownLamps.length}
    <div class="f">
      <label for="led-lamp">Ночник</label>
      <SettingSelect id="led-lamp" label="Ночник и лампы" value={lamp || ""} options={[["", "Выключен"], ...ownLamps]}
        disabled={!!saving} onchange={(id) => setLamp(id || null)} />
      {#if midi}
        <small>Пока включён ночник, лава-лампа или свеча, кольцо сохраняет свет и во время разговора. Чтобы видеть на кольце цвет ассистента, выключите лампу и включите «Подсветку во время разговора».</small>
      {/if}
    </div>
  {/if}
  {#if ownLamps.length}
    <div class="f">
      <label for="led-lamp-plan">Лампа по расписанию</label>
      <SettingSelect id="led-lamp-plan" label="Лампа по расписанию" value={lampPlan.enabled} disabled={!!saving} onchange={enablePlan} />
      <small>Загорается вечером и гаснет утром, в течение минуты после заданного времени. Если ночью выключить лампу или сменить её, до утра расписание её не трогает. Но после перезапуска Джарвиса она загорится снова.</small>
    </div>
    {#if lampPlan.enabled}
      {#if ownLamps.length > 1}
        <div class="f">
          <label for="led-lamp-plan-lamp">Какую лампу</label>
          <SettingSelect id="led-lamp-plan-lamp" label="Лампа по расписанию" options={ownLamps} value={lampPlan.lamp}
            disabled={!!saving} onchange={(id) => changePlan({ lamp: id })} />
        </div>
      {/if}
      <div class="f">
        <label for="led-lamp-plan-from">Время</label>
        <span class="ctl">
          <input type="time" id="led-lamp-plan-from" aria-label="Включать в" value={lampPlan.from} disabled={!!saving}
            onchange={(event) => changePlanTime(event, "from")}>
          <span>–</span>
          <input type="time" aria-label="Выключать в" value={lampPlan.to} disabled={!!saving}
            onchange={(event) => changePlanTime(event, "to")}>
        </span>
      </div>
    {/if}
  {/if}
{/snippet}

<div class={styles.lighting}>
  {#if !station2}
    <section class="sec">
      <div class="sec-h"><h2>Часы</h2></div>
      <div class="sec-b">
        {@render clockFields(!autoBrightness || lightSensor === false)}
        {@render autoBrightnessField()}
        {#if supportsClockDisplay && !supportsDisplay}
          {#if S.speaker.model_id === "station3"}
            <div class="f">
              <label for="orion-eyes">Мимика Джарвиса во время разговора</label>
              <SettingSelect id="orion-eyes" label="Мимика Джарвиса во время разговора" value={eyes} disabled={!!saving}
                onchange={(next) => toggle(next, "eyes", (v) => eyes = v)} />
              <small>Глаза появляются вместо часов, когда экраном управляет Джарвис. Громкость и таймер остаются поверх мимики.</small>
            </div>
          {/if}
          {#if ($speaker?.speaker || S.speaker).model_id === "lite2"}
            <div class="f">
              <label for="lite2-eyes">Глазки на часах во время разговора</label>
              <SettingSelect id="lite2-eyes" label="Глазки на часах во время разговора" value={eyes} disabled={!!saving}
                onchange={(next) => toggle(next, "eyes", (v) => eyes = v)} />
            </div>
            {#if eyes}
              <div class="f">
                <label for="lite2-eye-style">Вид глазок</label>
                <SettingSelect id="lite2-eye-style" label="Вид глазок" options={eyeStyles} value={eyeStyle} disabled={!!saving}
                  onchange={(id) => change("eye_style", { eye_style: id }, () => eyeStyle = id)} />
                <small>Громкость и таймер видны поверх глазок. После разговора вернётся время.</small>
              </div>
            {/if}
          {/if}
          {#if mini2 && enabled}
            <div class="f">
              <label for="mini2-eyes">Анимация во время разговора</label>
              <SettingSelect id="mini2-eyes" label="Анимация во время разговора" options={mini2Talk} value={mini2Eyes ? "eyes" : "alice"} disabled={!!saving}
                onchange={(id) => change("mini2_eyes", { mini2_eyes: id === "eyes" }, () => mini2Eyes = id === "eyes")} />
              <small>{#if mini2Eyes}Пока Джарвис слушает, думает и говорит, на часах его глазки: моргают, смотрят по сторонам, щурятся, когда он думает. Будильник звенит как обычно. После разговора снова видно время.{:else}На часах те же анимации, что и у Алисы.{/if}</small>
            </div>
            {#if mini2Eyes}
              <div class="f">
                <label for="mini2-eye-style">Вид глазок</label>
                <span class="ctl">
                  <SettingSelect id="mini2-eye-style" label="Вид глазок" options={eyeStyles} value={eyeStyle} disabled={!!saving}
                    onchange={(id) => change("eye_style", { eye_style: id }, () => eyeStyle = id)} />
                  <button type="button" class="btn" disabled={!!saving} title="Показать на колонке" aria-label="Показать на колонке" onclick={() => preview("eyes")}>Показать</button>
                </span>
                <small>Глазки появятся на часах на 3 секунды, яркость — как у часов.</small>
              </div>
              <div class="f">
                <label for="mini2-moods">Настроение на часах</label>
                <SettingSelect id="mini2-moods" label="Настроение на часах" value={moodsOn} disabled={!!saving}
                  onchange={(next) => toggle(next, "moods", (v) => moodsOn = v)} />
                <small>{eyeStyle === "wave" ? "У волны из тирешек настроений нет: выберите глазки или человечка." : "Джарвис может на несколько секунд показать глазками радость, удивление, грусть и другие настроения, потом вернётся время."}</small>
              </div>
            {/if}
          {/if}
          <div class="f">
            <label for="led-clock-music-display">Во время воспроизведения</label>
            <SettingSelect id="led-clock-music-display" label="Во время воспроизведения" options={clockOptions} value={clockMusicDisplay} disabled={!!saving}
              onchange={(id) => change("music_display", { music_display: id }, () => musicDisplay = id)} />
            {#if S.speaker.model_id === "station3"}
              <small>Эквалайзер реагирует на звук колонки. При паузе возвращаются часы. Громкость, таймер и мимика имеют приоритет.</small>
            {:else}
              <small>Показывает время от начала или до конца трека вместо часов. Плагины (например, аудиокниги) могут задавать свой режим.</small>
            {/if}
          </div>
        {/if}
      </div>
    </section>
  {/if}
  {#if !available && (station2 || S.speaker.model_id === "mini3pro")}
    <p class="note">Прошивка не предоставила доступ к подсветке. Для проверки откройте «Логи» и скачайте отчёт об оборудовании.</p>
  {/if}
  {#if ($speaker?.speaker || S.speaker).model_id === "station3"}
    <section class="sec">
      <div class="sec-h"><h2>Фоновая подсветка</h2></div>
      <div class="sec-b">
        {#key ambilightRetry}
          {#await api("GET", "/api/ambilight", undefined, { signal })}
            <p class="note">Загружаем настройки подсветки…</p>
          {:then result}
            <OrionAmbilight values={result.values} />
          {:catch error}
            <p role="alert">Не удалось загрузить подсветку: {error.message}</p>
            <button type="button" class="btn" onclick={() => ambilightRetry++}>Повторить</button>
          {/await}
        {/key}
      </div>
    </section>
  {/if}
  {#if available}
    {#if withAlice && !station2}
      <section class="sec">
        <div class="sec-h"><h2>Алиса</h2></div>
        <div class="sec-b">
          <div class="f">
            <label for="led-alice-animations">Стандартные анимации</label>
            <SettingSelect id="led-alice-animations" label="Стандартные анимации" value={aliceAnimations} disabled={!!saving}
              onchange={(next) => toggle(next, "alice_animations", (v) => aliceAnimations = v)} />
            <small>
              {#if aliceAnimations}Кольцо под свою музыку, громкость и смену трека показывает Алиса. Джарвис показывает разговор, таймеры, будильники, музыку из плагинов{#if supportsDisplay}, а на экране ещё часы и эквалайзер{/if}.
              {:else}Джарвис рисует всё сам. Пока играет музыка Алисы, его подсветка может накладываться на её анимацию.{/if}
            </small>
          </div>
        </div>
      </section>
    {/if}
    <section class="sec">
      <div class="sec-h"><h2>{station2 ? "Световая панель" : "Кольцо"}</h2></div>
      <div class="sec-b">
        <div class="f">
          <label for="led-enabled">Подсветка во время разговора</label>
          <SettingSelect id="led-enabled" label="Подсветка во время разговора" value={enabled} disabled={!!saving}
            onchange={(next) => toggle(next, "enabled", (v) => enabled = v, "Подсветка включена", "Подсветка выключена")} />
          <small>Цвета из профилей ассистентов применяются, только когда подсветка включена.</small>
        </div>
        {#if enabled}
          {#if station2}
            <div class="f">
              <label for="led-listen-preview">Проверить подсветку</label>
              <button id="led-listen-preview" type="button" class="btn" disabled={!!saving} onclick={() => preview("listening")}>Показать</button>
              <small>Панель покажет штатную анимацию «Слушаю» на 3 секунды. Цвет можно изменить в профиле ассистента.</small>
            </div>
          {:else}
            <div class="f">
              <label for="led-style">Стиль анимаций</label>
              <SettingSelect id="led-style" label="Стиль анимаций" options={styleOptions.map(([key, title]) => [key, title, (key === "system" || key === "native") && !ledPatterns.available])} value={style} disabled={!!saving}
                onchange={(id) => change("style", { style: id }, () => style = id)} />
              <small>
                {#if style === "native"}Оригинальные анимации и цвета Алисы из прошивки.
                {:else}Собственная анимация Джарвиса в цвете выбранного ассистента.{/if}
              </small>
            </div>
          {/if}
          <div class="f">
            <label for="led-ring-brightness">{brightnessLabel}</label>
            <SettingRange id="led-ring-brightness" label={brightnessLabel} min={5} max={100} step={5} value={ringBrightness} format={percent}
              onchange={(value) => change("brightness", { brightness: value }, () => ringBrightness = value)} />
          </div>
          {#if station2}
            {@render autoBrightnessField()}
          {:else if !mini2}
            <div class="f">
              <label for="led-moods">{S.speaker.model_id === "station3" ? "Эмоции на экране" : "Цвет по настроению ответа"}</label>
              <SettingSelect id="led-moods" label={S.speaker.model_id === "station3" ? "Эмоции на экране" : "Цвет по настроению ответа"} value={moodsOn} disabled={!!saving}
                onchange={(next) => toggle(next, "moods", (v) => moodsOn = v)} />
            </div>
          {/if}
        {/if}
        {#if midi || !supportsMusic}{@render lampField()}{/if}
      </div>
    </section>

    {#if supportsMusic}
      <section class="sec">
        <div class="sec-h"><h2>Музыка</h2></div>
        <div class="sec-b">
          <div class="f">
            <label for="led-music">{musicLabel}</label>
            <SettingSelect id="led-music" label={musicLabel} value={musicLighting} disabled={!!saving}
              onchange={(next) => toggle(next, "music", (v) => musicLighting = v)} />
          </div>
          {#if musicLighting}
            <div class="f">
              <label for="led-music-mode">Цвет и режим</label>
              <SettingSelect id="led-music-mode" label="Цвет и режим" options={availableMusicModes} value={musicMode} disabled={!!saving}
                onchange={(id) => change("music_mode", { music_mode: id }, () => savedMusicMode = id)} />
              <small>
                {#if station2}
                  {#if musicMode === "rgb"}По панели движется разноцветная волна.
                  {:else if musicMode === "custom"}Панель и логотип пульсируют выбранным цветом.
                  {:else if musicMode === "gradient"}Волна переливается оттенками главного цвета обложки.
                  {:else}Волна использует цвета обложки трека.{/if}
                  {#if usesCover}Если обложки нет, используется цвет ниже.{/if}
                {:else if musicMode === "alice"}Анимации спектра из прошивки Алисы: её палитра и движения.
                {:else if musicMode === "rgb"}Бас загорается красным и оранжевым, середина — зелёным, высокие частоты — синим и фиолетовым. На ударах волна ускоряется.
                {:else if musicMode === "custom"}Все капли одного выбранного цвета.
                {:else if musicMode === "gradient"}Главный цвет обложки переливается близкими оттенками. На сильных ударах баса вспыхивают белые огоньки.
                {:else}
                  {#if musicMode === "cover_one"}Всё кольцо светится главным цветом обложки.
                {:else if musicMode === "cover_two"}Первый цвет отвечает за бас, второй за середину и верха.
                {:else}Три цвета обложки для баса, середины и высоких частот.{/if}
                Если оттенков меньше, используются только те, что есть.{/if}
                {#if !station2 && usesCover} Пока обложки нет, кольцо пульсирует выбранным ниже цветом.{/if}
              </small>
            </div>
            {#if musicMode === "alice"}
              <div class="f">
                <label for="led-alice-preset">Анимация Алисы</label>
                <SettingSelect id="led-alice-preset" label="Анимация Алисы" options={alicePresets} value={alicePreset} disabled={!!saving}
                  onchange={(id) => change("alice_preset", { alice_preset: id }, () => alicePreset = id)} />
              </div>
            {/if}
            {#if musicMode === "custom" || usesCover}
              <div class="f">
                <label for="led-music-color">{musicColorLabel}</label>
                <label class={styles.colorPick}>
                  <input id="led-music-color" type="color" value={musicColor} disabled={!!saving} aria-label={musicColorLabel}
                    onchange={(event) => {
                      const next = event.currentTarget.value;
                      if (next !== musicColor) void change("music_color", { music_color: next }, () => musicColor = next);
                    }}>
                  <span>{musicColor.toUpperCase()}</span>
                </label>
              </div>
            {/if}
            <div class="f">
              <label for="led-music-brightness">Яркость</label>
              <SettingRange id="led-music-brightness" label={station2 ? "Яркость панели при воспроизведении" : "Яркость капель"} min={5} max={100} step={5} value={musicBrightness} format={percent}
                onchange={(value) => change("music_brightness", { music_brightness: value }, () => musicBrightness = value)} />
            </div>
            <div class="f">
              <label for="led-music-sensitivity">Чувствительность</label>
              <SettingRange id="led-music-sensitivity" label="Чувствительность" min={10} max={100} step={5} value={musicSensitivity} format={percent}
                onchange={(value) => change("music_sensitivity", { music_sensitivity: value }, () => musicSensitivity = value)} />
              <small>Чем ниже, тем спокойнее кольцо: вспыхивает только на сильных ударах и меньше дёргается от каждого звука.</small>
            </div>
            <div class="f">
              <label for="led-music-smoothness">Плавность</label>
              <SettingRange id="led-music-smoothness" label="Плавность" min={0} max={100} step={5} value={musicSmoothness} format={percent}
                onchange={(value) => change("music_smoothness", { music_smoothness: value }, () => musicSmoothness = value)} />
              <small>Чем выше, тем мягче нарастание и дольше затухание: свет разгорается и гаснет плавно, без резких вспышек.</small>
            </div>
          {/if}
          {#if supportsDisplay}
            <div class="f">
              <label for="led-music-display">Дисплей во время музыки</label>
              <SettingSelect id="led-music-display" label="Дисплей во время музыки" options={displayStyles} value={musicDisplay} disabled={!!saving}
                onchange={(id) => change("music_display", { music_display: id }, () => musicDisplay = id)} />
            </div>
          {/if}
          {#if !midi}{@render lampField()}{/if}
        </div>
      </section>
    {/if}

    {#if supportsDisplay}
      <section class="sec">
        <div class="sec-h"><h2>Экран</h2></div>
        <div class="sec-b">
          <div class="f">
            <label for="led-eyes">Анимация во время разговора</label>
            <SettingSelect id="led-eyes" label="Анимация во время разговора" value={eyes} disabled={!!saving}
              onchange={(next) => toggle(next, "eyes", (v) => eyes = v)} />
          </div>
          {#if eyes || musicDisplay === "eyes"}
            <div class="f">
              <label for="led-eye-style">Вид глазок</label>
              <span class="ctl">
                <SettingSelect id="led-eye-style" label="Вид глазок" options={eyeStyles} value={eyeStyle} disabled={!!saving}
                  onchange={(id) => change("eye_style", { eye_style: id }, () => eyeStyle = id)} />
                <button type="button" class="btn" disabled={!!saving} title="Показать на колонке" aria-label="Показать на колонке" onclick={() => preview("eyes")}>Показать</button>
              </span>
              <small>{eyeStyle === "wave" ? "Бегущие тирешки вместо глаз, как в версии 0.10.39. " : ""}Проверка длится 3 секунды. Во время разговора свой клип для события заменяет глаза. Во время музыки выберите «Глаза в такт музыке» выше.</small>
            </div>
          {/if}
        </div>
      </section>
      <DisplayAnimation />
    {/if}
    {/if}
</div>
