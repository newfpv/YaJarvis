<script module>
  const bandLabels = ["63", "125", "250", "500", "1к", "2к", "4к", "8к", "16к"];
  const bandNames = ["63 герца", "125 герц", "250 герц", "500 герц", "1 килогерц", "2 килогерца", "4 килогерца", "8 килогерц", "16 килогерц"];
  const voiceBands = ["Низ", "Середина", "Верх"];
  const levels = [["", "Выключена"], ["tracks", "Между песнями"], ["close", "Между песнями и внутри них"]];
  const maxPresets = 12;
  const same = (a, b) => a.every((value, i) => value === b?.[i]);
  const decibels = (value) => (value > 0 ? "+" : value < 0 ? "−" : "") + Math.abs(value) + " дБ";
</script>

<script>
  import SettingRange from "#components/SettingRange.svelte";
  import SettingSelect from "#components/SettingSelect.svelte";
  import EqualizerBands from "./EqualizerBands.svelte";
  import { toast } from "#helpers/core.js";

  let { settings, pending, save } = $props();
  let name = $state("");
  let editing = $state(false);
  let word = $derived(settings.wake_word || "Джарвис");
  let sound = $derived(settings.sound || {});
  let own = $derived(sound.presets || []);
  // Готовые пресеты знает ядро: их же включают голосом.
  let ready = $derived(settings.eq_presets || []);
  let bands = $derived(sound.bands || bandLabels.map(() => 0));
  let presets = $derived([...ready, ...own.map((preset) => [preset.name, preset.bands])]);
  let chosen = $derived(presets.findIndex(([, values]) => same(values, bands)));
  let ownChosen = $derived(chosen >= ready.length ? chosen - ready.length : -1);
  let voice = $derived(sound.voice || [0, 0, 0]);

  function put(key, value, message) {
    return save("sound." + key, () => ({ sound: { [key]: value } }), message);
  }

  async function keep(event) {
    event.preventDefault();
    const title = name.trim();
    if (!title) return;
    if (presets.some(([known]) => known.toLowerCase() === title.toLowerCase())) {
      toast("Пресет с таким названием уже есть", true);
      return;
    }
    await put("presets", [...own, { name: title, bands: [...bands] }], `Пресет «${title}» сохранён`);
    name = "";
  }

  function forget(index) {
    void put("presets", own.filter((_, i) => i !== index), `Пресет «${own[index].name}» удалён`);
  }
</script>

{#snippet picker()}
  <select id="music-tone" value={chosen} disabled={editing || pending.has("sound.bands")}
    onchange={(event) => { const [title, values] = presets[event.currentTarget.value]; void put("bands", [...values], title); }}>
    {#each presets as [title], i (title)}<option value={i}>{title}</option>{/each}
    {#if chosen === -1}<option value={-1} disabled>Свой</option>{/if}
  </select>
{/snippet}

<section class="sec">
  <div class="sec-h"><h2>Эквалайзер</h2><p>Для музыки, которую включает {word}. Музыку Алисы не меняет. Пресет можно переключить голосом: «Включи пресет рок».</p></div>
  <div class="sec-b">
    <div class="f">
      <label for="music-tone">Пресет</label>
      {#if ownChosen >= 0}
        <span class="ctl">
          <button class="btn ghost" type="button" disabled={pending.has("sound.presets")} aria-label={"Удалить пресет — " + own[ownChosen].name}
            onclick={() => forget(ownChosen)}>Удалить</button>
          {@render picker()}
        </span>
      {:else}{@render picker()}{/if}
    </div>
    <div>
      <EqualizerBands {bands} onediting={(active) => editing = active} labels={bandLabels} names={bandNames} onchange={(values) => put("bands", values, "Эквалайзер сохранён")} />
    </div>
    {#if chosen === -1}
      <form class="f" onsubmit={keep}>
        <label for="preset-name">Сохранить как пресет</label>
        {#if own.length < maxPresets}
          <span class="ctl">
            <input id="preset-name" type="text" maxlength="24" autocomplete="off" placeholder="Название" bind:value={name}>
            <button class="btn" type="submit" disabled={!name.trim() || editing || pending.has("sound.presets")}>Сохранить</button>
          </span>
        {:else}
          <small>Своих пресетов уже {maxPresets}. Выберите ненужный и удалите его.</small>
        {/if}
      </form>
    {/if}
  </div>
</section>

<section class="sec">
  <div class="sec-h"><h2>Обработка музыки</h2></div>
  <div class="sec-b">
    <div class="f">
      <label for="sound-level">Ровная громкость</label>
      <SettingSelect id="sound-level" label="Ровная громкость" options={levels} value={sound.level || ""} disabled={pending.has("sound.level")}
        onchange={(value) => put("level", value, value ? "Громкость будет ровнее" : "Ровная громкость выключена")} />
      <small>Громкие песни станут тише, тихие — громче. Второй вариант подходит для позднего вечера: тихие места слышно, громкие не пугают. Если музыка играет на двух колонках сразу, не действует.</small>
    </div>
    <div class="f">
      <label for="sound-quiet-bass">Бас на тихой громкости</label>
      <SettingSelect id="sound-quiet-bass" label="Бас на тихой громкости" value={!!sound.quiet_bass} disabled={pending.has("sound.quiet_bass")}
        onchange={(value) => put("quiet_bass", value, value ? "На тихой громкости баса будет больше" : "Бас больше не зависит от громкости")} />
      <small>Когда колонка играет тише 50%, добавляет бас: на малой громкости его почти не слышно.</small>
    </div>
    <div class="f">
      <label for="sound-night-bass">Меньше баса ночью</label>
      <SettingRange id="sound-night-bass" label="Меньше баса ночью" min={0} max={12} step={2} value={sound.night_bass ?? 0}
        format={(value) => value ? decibels(-value) : "Выкл."} disabled={pending.has("sound.night_bass")}
        onchange={(value) => put("night_bass", value, value ? "Ночью баса будет меньше" : "Ночью бас не меняется")} />
      <small>{#if settings.night?.enabled}Действует с {settings.night.from} до {settings.night.to}, как <a href="/speaker#modes">ночной режим</a>.{:else}Действует только в <a href="/speaker#modes">ночном режиме</a>, сейчас он выключен.{/if}</small>
    </div>
    <div class="f">
      <label for="sound-bluetooth">Обработка для Bluetooth-колонки</label>
      <SettingSelect id="sound-bluetooth" label="Обработка для Bluetooth-колонки" value={sound.bluetooth !== false} disabled={pending.has("sound.bluetooth")}
        onchange={(value) => put("bluetooth", value, value ? "Звук для Bluetooth-колонки обрабатывается" : "Звук для Bluetooth-колонки идёт как есть")} />
      <small>Выключите, если подключённая колонка или наушники лучше звучат без эквалайзера.</small>
    </div>
  </div>
</section>

<section class="sec">
  <div class="sec-h"><h2>Тембр голоса</h2><p>Для ответов ассистентов. Сигналы и музыку не меняет.</p></div>
  <div class="sec-b">
    {#each voiceBands as label, i (label)}
      <div class="f">
        <label for={"voice-tone-" + i}>{label}</label>
        <SettingRange id={"voice-tone-" + i} label={"Голос: " + label.toLowerCase()} min={-8} max={8} step={1} value={voice[i] ?? 0} format={decibels} disabled={pending.has("sound.voice")}
          onchange={(value) => put("voice", voice.map((old, n) => n === i ? value : old), "Тембр голоса сохранён")} />
      </div>
    {/each}
    {#if voice.some(Boolean)}
      <div class="f">
        <span class="lbl">Вернуть обычный голос</span>
        <span class="ctl"><button class="btn ghost" type="button" disabled={pending.has("sound.voice")} onclick={() => put("voice", [0, 0, 0], "Голос снова обычный")}>Сбросить</button></span>
      </div>
    {/if}
  </div>
</section>
