<script>
  import { onDestroy } from "svelte";

  let active = $state(false);
  let level = $state(-96);
  let threshold = $state(-34.75);
  let elapsed = $state(0);
  let audible = $state(0);
  let result = $state(null);
  let preview = $state("");
  let error = $state("");
  let controller, expiry;
  let audio = $state();
  const db = value => value <= -96 ? "ниже −96" : value.toFixed(1).replace(".", ",");
  const percent = value => Math.max(0, Math.min(100, (value + 72) * 100 / 72));
  let prompt = $derived(elapsed === 0 ? "Подключаюсь…" : elapsed < 1000 ? "Секунду тишины…" : "Говорите обычным голосом");

  function advice(r) {
    if (r.overload) return r.gain > 0 ? "Есть перегрузка. Уменьшите общее усиление на 3 дБ и повторите." : "Есть перегрузка. Отойдите немного дальше.";
    if (r.peak <= -96) return "В речевой части нет сигнала. Проверьте микрофон и повторите.";
    if (r.background_hit) return "Фон уже пересёк порог. Повторите в тишине, чтобы шум не засчитался как речь.";
    if (r.voice - r.noise < 6) return "Голос слабо выделяется на фоне. Подойдите ближе или уберите источник шума.";
    if (!r.passed && r.peak > -6) return "Громкие пики уже близки к пределу. Говорите 2–3 секунды без длинных пауз.";
    if (!r.passed && r.gain < 42) return "Попробуйте общее усиление +" + Math.min(42,r.gain+3) + " дБ и повторите замер. Усиление для ИИ здесь не действует.";
    if (!r.passed) return "Подойдите ближе и говорите непрерывно 2–3 секунды.";
    return "Громкости достаточно для первого этапа проверки. Можно записать образец в разделе «Люди».";
  }

  function clear() {
    controller?.abort();
    controller = null;
    clearTimeout(expiry);
    audio?.pause();
    if (preview) URL.revokeObjectURL(preview);
    preview = "";
    result = null;
    error = "";
    active = false;
  }
  onDestroy(clear);

  async function start() {
    clear();
    active = true;
    elapsed = audible = 0;
    level = -96;
    const token = controller = new AbortController();
    const timeout = setTimeout(() => token.abort(), 12000);
    try {
      const response = await fetch("/api/hw/mic-test", {
        method:"POST", headers:{"X-Jarvis":"1"}, credentials:"same-origin",
        signal:token.signal, cache:"no-store"
      });
      if (!response.ok || !response.body) throw new Error("Проверка недоступна. Обновите страницу и войдите в панель.");
      const reader = response.body.getReader();
      const decoder = new TextDecoder();
      let pending = "";
      while (true) {
        const {done,value} = await reader.read();
        if (controller !== token) return;
        if (done) break;
        const lines = (pending + decoder.decode(value, {stream:true})).split("\n");
        pending = lines.pop();
        for (const line of lines) {
          if (!line) continue;
          const {wav,...event} = JSON.parse(line);
          if (event.error) throw new Error(event.error);
          if (wav) {
            const bytes = Uint8Array.from(atob(wav), c => c.charCodeAt(0));
            preview = URL.createObjectURL(new Blob([bytes], {type:"audio/wav"}));
            result = event;
            expiry = setTimeout(clear, 120000);
          } else {
            elapsed = event.ms;
            audible = event.audible;
            level = event.level;
            threshold = event.threshold;
          }
        }
      }
      if (!result) throw new Error("Проверка прервалась. Повторите запись.");
    } catch (e) {
      if (controller === token) error = e.name === "AbortError" ? "Колонка не ответила вовремя." : e.name === "TypeError" ? "Нет связи с колонкой." : e.message;
    } finally {
      clearTimeout(timeout);
      if (controller === token) active = false;
    }
  }
</script>

<div class="f">
  <div class="test-header">
    <div class="instructions">
      <label for="mic-sample">Проверка голоса</label>
      <small>Первую секунду помолчите, затем говорите 2–3 секунды. Запись доступна в этой вкладке две минуты.</small>
    </div>
  <button id="mic-sample" type="button" class="btn" onclick={active ? clear : start}>
    {active ? "Остановить" : result ? "Повторить" : "Записать 5 секунд"}
  </button>
  </div>
  {#if error}<small class="err" role="alert">{error}</small>{/if}
  {#if active || result}
    {@const value = result ? result.peak : level}
    <div class="measurement">
      {#if active}
        <div class="line"><strong role="status">{prompt}</strong><span>{(elapsed/1000).toFixed(1)} / 5 с</span></div>
      {/if}
      <div class="track" role="meter" aria-label="Пиковый уровень сигнала" aria-valuenow={Math.round(value)} aria-valuemin="-96" aria-valuemax="0">
        <div class="fill" style:width={percent(value)+"%"} style:background={value > -1 ? "#e14c54" : value > -6 ? "#eda737" : "#22ac84"}></div>
        <i style:left={percent(threshold)+"%"}></i>
      </div>
      <div class="line"><span>Пик {db(value)} дБFS</span><span>Порог {db(threshold)} дБFS</span></div>
      {#if result}
        <div class="line"><span>Фон {db(result.noise)} дБFS</span><span>Фраза {db(result.voice)} дБFS</span></div>
        <strong>«Люди» · {result.passed ? "Порог пройден" : "Слишком тихо"}</strong>
        <div>Выше порога {result.audible} мс, нужно {result.required} мс за 2,5 с. Усиление +{result.gain} дБ.</div>
        <div>{advice(result)}</div>
        <audio controls preload="metadata" bind:this={audio} src={preview}></audio>
        <button type="button" class="btn" onclick={clear}>Удалить запись</button>
      {:else}
        <div>Выше порога {audible} мс</div>
      {/if}
    </div>
  {/if}
</div>

<style>
  .test-header {display:flex;flex-wrap:wrap;gap:10px 20px;align-items:center;justify-content:space-between;min-width:0}
  .instructions {display:grid;gap:4px;flex:1 1 265px;min-width:0}
  .instructions label {font-weight:550;font-size:14px}
  .instructions small {color:var(--fg2);line-height:1.45;font-size:12.5px}
  .test-header button {flex:none;white-space:nowrap}
  .measurement {grid-template-columns:minmax(0,1fr);margin-top:8px;width:100%;min-width:0;display:grid;gap:10px;font-size:14px;line-height:1.45;font-variant-numeric:tabular-nums}
  .line {display:flex;justify-content:space-between;flex-wrap:wrap;gap:4px 10px}
  .track {position:relative;border-radius:6px;background:color-mix(in srgb,currentColor 12%,transparent);height:12px}
  .fill {height:100%;border-radius:6px;transition:width 70ms}
  i {position:absolute;top:-3px;bottom:-3px;width:2px;background:currentColor}
  audio {width:100%;max-width:100%;height:42px}
  .measurement button {justify-self:start}
  .measurement div {overflow-wrap:anywhere}
</style>
