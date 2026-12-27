<script module>
  import { androidPanel } from "#helpers/platform.js";
  const controls = [
    {
      key: "voice", title: "Голос Джарвиса не громче", name: "Голос ночью",
      min: 5, max: 100, step: 5, format: (value) => value + "%",
    },
    {
      key: "bright", title: "Кольцо не ярче", name: "Кольцо ночью",
      min: 0, max: 100, step: 5, format: (value) => value + "%",
    },
    {
      key: "speaker", title: "Колонка не громче", name: "Колонка ночью",
      hint: "Громкость самой колонки. Если ночью сделать громче, через полминуты станет обратно.",
      // колонка хранит уровень 1..10, на экране — проценты
      min: 10, max: 100, step: 10, scale: 10, format: (value) => value + "%",
    },
  ];
</script>

<script>
  import SettingSelect from "#components/SettingSelect.svelte";
  import SettingRange from "#components/SettingRange.svelte";

  let { night, now, leds, pending, save } = $props();

  function changeEnabled(enabled) {
    void save("enabled", enabled);
  }

  function changeTime(event, key) {
    const input = event.currentTarget;
    const value = input.value;
    input.value = night[key];
    if (value) void save(key, value);
  }

</script>

<section class="sec">
  <div class="sec-h"><h2>Ночной режим</h2></div>
  <div class="sec-b">
    <div class="f">
      <label for="n-enabled">Включать по расписанию</label>
      <SettingSelect id="n-enabled" label="Включать по расписанию" value={night.enabled} disabled={pending.has("night.enabled")} onchange={changeEnabled} />
      <small>{androidPanel ? "Ночью Джарвис говорит тише и короче." : "Джарвис говорит тише и короче, кольцо светит слабее, колонка не играет громче заданного."}</small>
    </div>
    <div class="f">
      <label for="n-from">Время</label>
      <span class="ctl">
        <input type="time" id="n-from" aria-label="С" value={night.from} disabled={pending.has("night.from")}
          onchange={(event) => changeTime(event, "from")}>
        <span>–</span>
        <input type="time" aria-label="До" value={night.to} disabled={pending.has("night.to")}
          onchange={(event) => changeTime(event, "to")}>
      </span>
      {#if now}<small>Сейчас ночь</small>{/if}
    </div>
    {#each controls as control (control.key)}
      {#if (control.key !== "bright" || leds) && (!androidPanel || control.key !== "speaker")}
        <div class="f">
          <label for={"n-" + control.key}>{control.title}</label>
          <SettingRange id={"n-" + control.key} label={control.name} min={control.min} max={control.max} step={control.step}
            value={night[control.key] * (control.scale || 1)} format={control.format} disabled={pending.has("night." + control.key)}
            onchange={(value) => save(control.key, Math.round(value / (control.scale || 1)))} />
          {#if control.hint}<small>{control.hint}</small>{/if}
        </div>
      {/if}
    {/each}
  </div>
</section>
