<script>
  import { onMount } from "svelte";
  import { ask } from "#helpers/ask.js";
  import { api, toast } from "#helpers/core.js";
  import { PRESETS } from "./displayPresets.js";
  import SettingRange from "#components/SettingRange.svelte";
  import SettingSelect from "#components/SettingSelect.svelte";

  const fps = 30;
  const maxFrames = 900;
  const digitCenters = [12.5, 30, 65, 82.5];
  const dotCenters = [12.5, 30, 47.5, 65, 82.5];
  const digitSegments = [
    ["a", 0, 19, 9.6, 9, "верхняя полоса"],
    ["b", 6.1, 34.5, 2.8, 24, "верхняя правая полоса"],
    ["c", 6.1, 65.5, 2.8, 24, "нижняя правая полоса"],
    ["d", 0, 81, 9.6, 9, "нижняя полоса"],
    ["e", -6.1, 65.5, 2.8, 24, "нижняя левая полоса"],
    ["f", -6.1, 34.5, 2.8, 24, "верхняя левая полоса"],
    ["g", 0, 50, 9.6, 9, "средняя полоса"],
  ];
  const segment = (id, x, y, width, height, label) => ({
    id, label, style: `left:${x}%;top:${y}%;width:${width}%;height:${height}%`,
  });
  // Match the frame format and the physical left-to-right layout of the Midi display.
  const segments = [
    ...digitCenters.flatMap((center, i) => digitSegments.map(([id, dx, y, w, h, label]) =>
      segment(id + (i + 1), center + dx, y, w, h, `Цифра ${i + 1}, ${label}`))),
    ...[["h", 19, "Верхняя"], ["l", 81, "Нижняя"], ["m", 50, "Средняя"]].flatMap(([id, y, label]) =>
      [41.3, 53.7].map((x, i) => segment(id + (i + 1), x, y, 7.4, 9,
        `${label} полоса между цифрами, ${i === 0 ? "левая" : "правая"}`))),
    ...[["p", 34.5, "Верхняя"], ["q", 65.5, "Нижняя"]].flatMap(([id, y, label]) =>
      dotCenters.map((x, i) => segment(id + (i + 1), x, y, 3.35, 10.9, `${label} точка ${i + 1}`))),
    segment("deg", 94.2, 14, 4.2, 13.65, "Знак градуса"),
  ];
  const storageKey = "yajarvis-midi-display-clip";
  const libraryKey = "yajarvis-midi-display-library";
  const blank = () => Array(segments.length).fill(0);

  let frames = $state.raw([blank()]);
  let selected = $state(0);
  let editing = $state(false);
  let brightness = $state(100);
  let repeating = $state(false);
  let smooth = $state(true);
  let between = $state(false);
  let localPlaying = $state(false);
  let devicePlaying = $state(false);
  let busy = $state(false);
  let dragSegment = null;
  let frameRequest;
  let expiry;
  let picker = $state();
  let streaming = $state(false);
  let events = $state.raw([]);
  let eventBusy = $state("");
  let streamBusy = false;
  let streamNext = null;
  let streamTimer;
  // Свои анимации: каждая хранится отдельно, готовые пресеты открываются копией.
  let clips = $state.raw([]);
  let activeId = $state("");
  let active = $derived(clips.find(clip => clip.id === activeId));
  let current = $derived(frames[selected] || frames[0]);
  let shown = $derived(between ? current.map((value, i) => {
    const next = frames[selected + 1] || (repeating ? frames[0] : current);
    return Math.floor((value + next[i]) / 2);
  }) : current);
  let seconds = $derived((frames.length / fps).toFixed(2).replace(".", ","));
  let visibleStart = $derived(Math.floor(selected / 15) * 15);
  let visibleFrames = $derived(frames.slice(visibleStart, visibleStart + 15));

  function valid(clip) {
    return clip?.fps === fps && Array.isArray(clip.frames) && clip.frames.length > 0
      && clip.frames.length <= maxFrames && clip.frames.every(frame =>
        Array.isArray(frame) && frame.length === segments.length
        && frame.every(value => Number.isInteger(value) && value >= 0 && value <= 100));
  }

  onMount(() => {
    let library = null;
    try { library = JSON.parse(localStorage.getItem(libraryKey)); } catch {}
    const kept = Array.isArray(library?.items)
      ? library.items.filter(item => item && typeof item.id === "string" && valid({ fps, frames: item.frames }))
      : [];
    if (kept.length) {
      clips = kept.map(item => ({ ...item, name: String(item.name || "Анимация").slice(0, 40) }));
      openClip(kept.some(item => item.id === library.active) ? library.active : kept[0].id);
    } else {
      // прежний одиночный черновик становится первой своей анимацией
      let draft = null;
      try { draft = JSON.parse(localStorage.getItem(storageKey)); } catch {}
      addClip("Анимация 1", valid(draft) ? draft.frames : [blank()]);
    }
    loadEvents();
    return () => {
      cancelAnimationFrame(frameRequest);
      clearTimeout(expiry);
      clearInterval(streamTimer);
      if (streaming) api("POST", "/api/leds/preview", { mode: "display_off" }).catch(() => {});
    };
  });

  function save() {
    if (activeId) {
      clips = clips.map(clip => clip.id === activeId ? { ...clip, frames, repeat: repeating, smooth } : clip);
    }
    try { localStorage.setItem(libraryKey, JSON.stringify({ active: activeId, items: clips })); } catch {}
  }

  function freeName(base) {
    const names = new Set(clips.map(clip => clip.name));
    if (!names.has(base)) return base;
    let n = 2;
    while (names.has(`${base} ${n}`)) n++;
    return `${base} ${n}`;
  }

  function addClip(name, clipFrames, repeat = false, smoothOn = true) {
    stopLocal();
    const id = `clip-${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 6)}`;
    clips = [...clips, { id, name: freeName(name), frames: clipFrames, repeat, smooth: smoothOn }];
    activeId = id;
    frames = clipFrames;
    repeating = repeat;
    smooth = smoothOn;
    selected = 0;
    save();
  }

  function newClip() {
    editing = true;
    let n = clips.length + 1;
    while (clips.some(clip => clip.name === `Анимация ${n}`)) n++;
    addClip(`Анимация ${n}`, [blank()]);
  }

  function openClip(id) {
    const clip = clips.find(item => item.id === id);
    if (!clip) return;
    stopLocal();
    activeId = id;
    frames = clip.frames;
    repeating = !!clip.repeat;
    smooth = clip.smooth !== false;
    selected = 0;
    save();
  }

  function renameClip(name) {
    clips = clips.map(clip => clip.id === activeId ? { ...clip, name: name.slice(0, 40) } : clip);
    save();
  }

  async function deleteClip() {
    if (!active || !await ask(`Удалить анимацию «${active.name}»?`)) return;
    const rest = clips.filter(clip => clip.id !== activeId);
    clips = rest;
    activeId = "";
    if (rest.length) openClip(rest[rest.length - 1].id);
    else addClip("Анимация 1", [blank()]);
  }

  function writeSegment(index, value) {
    if (localPlaying || current[index] === value) return;
    replaceFrame(current.map((old, i) => i === index ? value : old));
  }

  function replaceFrame(frame) {
    const next = [...frames];
    next[selected] = frame;
    frames = next;
    save();
  }

  function startStroke(event, index) {
    if (event.button !== 0 || localPlaying || dragSegment) return;
    const value = current[index] ? 0 : brightness;
    dragSegment = { value, last: index, pointer: event.pointerId };
    writeSegment(index, value);
  }

  function continueStroke(event) {
    if (!dragSegment || event.pointerId !== dragSegment.pointer || !(event.buttons & 1)) return;
    const hit = document.elementFromPoint(event.clientX, event.clientY)?.closest("[data-midi-segment]");
    if (!hit) return;
    const index = Number(hit.dataset.midiSegment);
    if (dragSegment.last === index) return;
    dragSegment.last = index;
    writeSegment(index, dragSegment.value);
  }

  function finishStroke(event) {
    if (event.pointerId === dragSegment?.pointer) dragSegment = null;
  }

  function clickSegment(event, index) {
    if (event.detail === 0) writeSegment(index, current[index] ? 0 : brightness);
  }

  function addFrame(copy) {
    if (frames.length >= maxFrames) return;
    const next = [...frames];
    next.splice(selected + 1, 0, copy ? [...current] : blank());
    frames = next;
    selected += 1;
    save();
  }

  function deleteFrame() {
    if (frames.length <= 1) return;
    frames = frames.filter((_, index) => index !== selected);
    selected = Math.min(selected, frames.length - 1);
    save();
  }

  function moveFrame(direction) {
    const target = selected + direction;
    if (target < 0 || target >= frames.length) return;
    const next = [...frames];
    [next[selected], next[target]] = [next[target], next[selected]];
    frames = next;
    selected = target;
    save();
  }

  function stopLocal() {
    cancelAnimationFrame(frameRequest);
    localPlaying = false;
    between = false;
  }

  function playLocal(fromStart = false) {
    stopLocal();
    const first = fromStart ? 0 : selected;
    const started = performance.now();
    localPlaying = true;
    function tick(now) {
      const step = Math.floor((now - started) * fps * 2 / 1000);
      const index = first + Math.floor(step / 2);
      if (!repeating && index >= frames.length) {
        selected = frames.length - 1;
        stopLocal();
        return;
      }
      selected = index % frames.length;
      between = smooth && step % 2 !== 0;
      frameRequest = requestAnimationFrame(tick);
    }
    selected = first;
    frameRequest = requestAnimationFrame(tick);
  }

  async function send(start, still = false) {
    if (streaming) stopStream();
    busy = true;
    try {
      await api("POST", "/api/leds/preview", start
        ? { mode: "display", frames: still ? [current] : frames, repeat: still || repeating, smooth: !still && smooth, seconds: still ? 5 : 30 }
        : { mode: "display_off" });
      clearTimeout(expiry);
      devicePlaying = start;
      if (start) {
        if (still) stopLocal(); else playLocal(true);
        expiry = setTimeout(() => {
          devicePlaying = false;
          stopLocal();
        }, still ? 5000 : repeating ? 30000 : frames.length / fps * 1000);
      } else {
        stopLocal();
      }
    } catch (error) {
      toast(error.message, true);
    } finally {
      busy = false;
    }
  }

  // Трансляция: колонка повторяет то, что сейчас на экране редактора, — каждое изменение
  // и каждый кадр предпросмотра. Запросы не копятся: в полёте один, следующий — самый свежий кадр.
  async function pumpStream() {
    if (streamBusy) return;
    streamBusy = true;
    while (streamNext && streaming) {
      const frame = streamNext;
      streamNext = null;
      try {
        await api("POST", "/api/leds/preview", { mode: "display", frames: [frame], repeat: true, smooth: false, seconds: 6 });
      } catch (error) {
        toast(error.message, true);
        stopStream();
      }
    }
    streamBusy = false;
  }

  function streamFrame(frame) {
    streamNext = [...frame];
    pumpStream();
  }

  function startStream() {
    devicePlaying = false;
    clearTimeout(expiry);
    streaming = true;
    streamFrame(shown);
    clearInterval(streamTimer);
    streamTimer = setInterval(() => streamFrame(shown), 3000);
  }

  function stopStream() {
    streaming = false;
    streamNext = null;
    clearInterval(streamTimer);
    api("POST", "/api/leds/preview", { mode: "display_off" }).catch(() => {});
  }

  $effect(() => {
    if (streaming) streamFrame(shown);
  });

  function applyPreset(preset) {
    // готовая анимация открывается копией — свои анимации она не трогает
    editing = true;
    addClip(preset.name, preset.make(), preset.repeat);
    if (streaming) playLocal(true);
  }

  async function loadEvents() {
    try {
      const data = await api("GET", "/api/leds/display/events");
      events = data.events || [];
    } catch {}
  }

  async function eventAction(id, action) {
    eventBusy = id;
    try {
      if (action === "save") {
        await api("PUT", `/api/leds/display/events/${id}`, { frames, repeat: repeating, smooth });
        toast("Анимация сохранена");
      } else if (action === "load") {
        const clip = await api("GET", `/api/leds/display/events/${id}`);
        if (!valid({ fps, frames: clip.frames })) throw new Error("Сохранённая анимация повреждена");
        editing = true;
        addClip(events.find(item => item.id === id)?.label || "Событие", clip.frames, !!clip.repeat, clip.smooth !== false);
      } else if (action === "play") {
        await api("POST", `/api/leds/display/events/${id}/play`, {});
      } else if (action === "delete") {
        await api("DELETE", `/api/leds/display/events/${id}`);
      }
      if (action === "save" || action === "delete") await loadEvents();
    } catch (error) {
      toast(error.message, true);
    } finally {
      eventBusy = "";
    }
  }

  function exportClip() {
    const blob = new Blob([JSON.stringify({ fps, frames })], { type: "application/json" });
    const url = URL.createObjectURL(blob);
    const link = document.createElement("a");
    link.href = url;
    link.download = "midi-animation.json";
    link.click();
    setTimeout(() => URL.revokeObjectURL(url), 1000);
  }

  async function importClip(event) {
    const file = event.currentTarget.files?.[0];
    event.currentTarget.value = "";
    if (!file) return;
    try {
      if (file.size > 256 * 1024) throw new Error("Слишком большой файл");
      const clip = JSON.parse(await file.text());
      if (!valid(clip)) throw new Error("Нужен клип на 30 кадрах/с с 45 сегментами в каждом кадре");
      editing = true;
      addClip(file.name.replace(/\.json$/i, "") || "Из файла", clip.frames);
    } catch (error) {
      toast(error.message, true);
    }
  }
</script>

<svelte:window onpointermove={continueStroke} onpointerup={finishStroke} onpointercancel={finishStroke} />

<section class="sec">
  <div class="sec-h"><h2>Редактор анимаций</h2><p>30 кадров/с · {seconds} с · сегментов 45</p></div>
  <div class="sec-b">
    <div class="f">
      <label for="anim-live">Трансляция на колонку</label>
      <SettingSelect id="anim-live" label="Трансляция на колонку" value={streaming}
        onchange={(next) => { if (next) { editing = true; startStream(); } else stopStream(); }} />
      <small>{streaming ? "Дисплей повторяет редактор: рисуйте, листайте кадры, жмите предпросмотр." : "Каждое изменение сразу видно на колонке."}</small>
    </div>
    <div class="f">
      <label for="anim-clip">Анимация</label>
      <span class="ctl">
        {#if clips.length}
          <select id="anim-clip" aria-label="Анимация" value={activeId} onchange={(event) => openClip(event.currentTarget.value)}>
            {#each clips as clip (clip.id)}<option value={clip.id}>{clip.name}</option>{/each}
          </select>
        {/if}
        <button class="btn" type="button" onclick={newClip}>Новая</button>
        <button class="btn" type="button" aria-expanded={editing} onclick={() => {
          editing = !editing;
          if (!editing) {
            stopLocal();
            if (streaming) stopStream();
          }
        }}>{editing ? "Свернуть" : "Изменить"}</button>
      </span>
    </div>
    {#if editing && active}
      <div class="f">
        <label for="anim-name">Название</label>
        <span class="ctl">
          <input id="anim-name" type="text" maxlength="40" value={active.name}
            onchange={(event) => renameClip(event.currentTarget.value.trim() || active.name)}>
          <button class="btn ghost danger" type="button" onclick={deleteClip}>Удалить</button>
        </span>
      </div>
    {/if}
    <div class="f">
      <label for="anim-preset">Готовые</label>
      <select id="anim-preset" aria-label="Готовые анимации" value=""
        onchange={(event) => { const preset = PRESETS.find((p) => p.id === event.currentTarget.value); event.currentTarget.value = ""; if (preset) applyPreset(preset); }}>
        <option value="" disabled>Выбрать…</option>
        {#each PRESETS as preset (preset.id)}<option value={preset.id}>{preset.name}</option>{/each}
      </select>
      <small>Откроется копией, ваши анимации не заменятся.</small>
    </div>
  </div>
</section>

{#if editing}
<section class="sec">
  <div class="sec-h"><h2>Кадр {selected + 1} из {frames.length}</h2></div>
  <div class="sec-b">
    <div class="canvas">
      <div class="surface">
        <div class="display" role="group" aria-label="Сегменты дисплея Миди">
          {#each segments as part, index (part.id)}
            <button class="segment" class:degree={part.id === "deg"} type="button"
              data-midi-segment={index} aria-label={part.label} aria-pressed={current[index] > 0}
              title={`${part.label} · ${part.id}`} disabled={localPlaying}
              style={part.style} style:--intensity={shown[index] / 100}
              onpointerdown={(event) => startStroke(event, index)}
              onclick={(event) => clickSegment(event, index)}></button>
          {/each}
        </div>
      </div>
      <div class="timeline" aria-label="Кадры анимации">
        {#each visibleFrames as frame, offset (visibleStart + offset)}
          {@const index = visibleStart + offset}
          <button type="button" class:chosen={selected === index} aria-current={selected === index ? "true" : undefined}
            aria-label={"Кадр " + (index + 1)} onclick={() => { stopLocal(); selected = index; }}>
            <span class="thumb" aria-hidden="true">
              {#each segments as part, i (part.id)}
                <span style={part.style} style:opacity={0.16 + frame[i] * 0.0084}></span>
              {/each}
            </span>
            {index + 1}
          </button>
        {/each}
      </div>
      <input class="scrub" type="range" aria-label="Позиция в клипе" min="0" max={frames.length - 1}
        value={selected} disabled={frames.length === 1}
        oninput={(event) => { stopLocal(); selected = Number(event.currentTarget.value); }}>
    </div>
    <div class="f">
      <label for="anim-brush">Яркость кисти</label>
      <SettingRange id="anim-brush" label="Яркость кисти" min={5} max={100} step={5} value={brightness}
        format={(value) => value + "%"} disabled={localPlaying}
        oninput={(value) => brightness = value} onchange={(value) => { brightness = value; }} />
    </div>
    <div class="f">
      <label for="anim-fill">Весь кадр</label>
      <span class="ctl">
        <button id="anim-fill" class="btn" type="button" disabled={localPlaying}
          onclick={() => replaceFrame(segments.map(() => brightness))}>Зажечь всё</button>
        <button class="btn" type="button" disabled={localPlaying} onclick={() => replaceFrame(blank())}>Очистить</button>
      </span>
    </div>
    <div class="f">
      <label for="anim-add">Кадры</label>
      <span class="ctl">
        <button id="anim-add" class="btn" type="button" disabled={localPlaying || frames.length >= maxFrames} onclick={() => addFrame(false)}>Новый</button>
        <button class="btn" type="button" disabled={localPlaying || frames.length >= maxFrames} onclick={() => addFrame(true)}>Копия</button>
        <button class="btn" type="button" aria-label="Переместить кадр влево" disabled={localPlaying || selected === 0} onclick={() => moveFrame(-1)}>←</button>
        <button class="btn" type="button" aria-label="Переместить кадр вправо" disabled={localPlaying || selected === frames.length - 1} onclick={() => moveFrame(1)}>→</button>
        <button class="btn ghost danger" type="button" disabled={localPlaying || frames.length <= 1} onclick={deleteFrame}>Удалить</button>
      </span>
    </div>
  </div>
</section>

<section class="sec">
  <div class="sec-h"><h2>Воспроизведение</h2></div>
  <div class="sec-b">
    <div class="f">
      <label for="anim-repeat">Повтор</label>
      <SettingSelect id="anim-repeat" label="Повтор" value={repeating} disabled={devicePlaying}
        onchange={(next) => { repeating = next; queueMicrotask(save); }} />
    </div>
    <div class="f">
      <label for="anim-smooth">Плавные переходы</label>
      <SettingSelect id="anim-smooth" label="Плавные переходы" value={smooth} disabled={devicePlaying || localPlaying}
        onchange={(next) => { smooth = next; queueMicrotask(save); }} />
    </div>
    <div class="f">
      <label for="anim-play">Проверить</label>
      <span class="ctl">
        <button class="btn" type="button" onclick={() => localPlaying ? stopLocal() : playLocal()}>{localPlaying ? "Пауза" : "Предпросмотр"}</button>
        <button class="btn" type="button" disabled={busy || devicePlaying || localPlaying} onclick={() => send(true, true)}>Кадр на 5 с</button>
        <button id="anim-play" class="btn primary" type="button" disabled={busy} onclick={() => send(!devicePlaying)}>{devicePlaying ? "Остановить" : "На колонке"}</button>
      </span>
    </div>
    <div class="f">
      <label for="anim-open">Файл JSON</label>
      <span class="ctl">
        <input type="file" accept=".json,application/json" bind:this={picker} onchange={importClip} hidden>
        <button id="anim-open" class="btn" type="button" onclick={() => picker.click()}>Открыть</button>
        <button class="btn" type="button" onclick={exportClip}>Скачать</button>
      </span>
    </div>
  </div>
</section>

{/if}

{#if events.length}
  <section class="sec">
    <div class="sec-h"><h2>Анимации событий</h2><p>Дисплей сам покажет анимацию на событие. «Слушает», «Думает» и «Говорит» с повтором крутятся, пока идёт состояние.</p></div>
    <div class="sec-b">
      {#each events as event (event.id)}
        <div class="f">
          <label for={"anim-ev-" + event.id}>{event.label}</label>
          <span class="ctl">
            {#if event.saved}
              <button class="btn" type="button" disabled={!!eventBusy} onclick={() => eventAction(event.id, "play")}>Проверить</button>
              <button class="btn" type="button" disabled={!!eventBusy} onclick={() => eventAction(event.id, "load")}>В редактор</button>
              <button class="btn ghost danger" type="button" disabled={!!eventBusy} onclick={() => eventAction(event.id, "delete")}>Удалить</button>
            {/if}
            <button id={"anim-ev-" + event.id} class="btn" type="button" disabled={!!eventBusy} onclick={() => eventAction(event.id, "save")}>Сохранить текущую</button>
          </span>
          <small>{event.saved ? `${(event.frames / fps).toFixed(1).replace(".", ",")} с${event.repeat ? " · по кругу" : ""}` : "Не задана"}</small>
        </div>
      {/each}
    </div>
  </section>
{/if}

<style>
  .canvas { display: grid; gap: 10px; padding-block: 14px; }
  .surface {
    display: grid;
    justify-items: center;
    padding: clamp(10px, 3vw, 22px);
    border-radius: 10px;
    background: radial-gradient(ellipse at 50% 32%, #1b1b21, #0f0f12 76%);
    border: 1px solid color-mix(in srgb, var(--fg) 6%, transparent);
  }
  .display { position: relative; aspect-ratio: 3.25; width: min(100%, 36rem); touch-action: none; }
  .segment, .thumb span { position: absolute; transform: translate(-50%, -50%); border-radius: 999px; }
  .segment {
    padding: 0;
    border: 0;
    color: color-mix(in srgb, #ffd9b0 calc(var(--intensity) * 100%), #3a3a42);
    background: currentColor;
    box-shadow: 0 0 .85rem rgb(255 153 68 / calc(var(--intensity) * .4));
    cursor: crosshair;
  }
  .segment.degree { background: transparent; border: clamp(2px, .55vw, 5px) solid currentColor; }
  .segment:hover:not(:disabled), .segment:focus-visible { outline: 1px solid var(--acc); outline-offset: 2px; z-index: 1; }
  .segment:disabled { cursor: default; }
  .timeline { display: flex; min-width: 0; gap: 6px; overflow-x: auto; padding: 2px; scrollbar-width: thin; }
  .timeline > button { display: grid; flex: 0 0 3.2rem; justify-items: center; gap: 3px; padding: 4px; border: 1px solid var(--line2); border-radius: 7px; color: var(--fg2); background: transparent; font-size: 12px; cursor: pointer; }
  .timeline > button.chosen { border-color: var(--acc); color: var(--fg); }
  .thumb { position: relative; width: 2.8rem; aspect-ratio: 3.25; border-radius: 3px; background: #101013; }
  .thumb span { background: #ffd9b0; }
  .scrub { width: 100%; accent-color: var(--acc); }
</style>
