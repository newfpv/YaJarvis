<script>
  import { api } from "#helpers/core.js";
  import { S } from "#state/panelState.js";
  let { profile, visible, components } = $props();
  let rows = $state([]), selected = $state(0), offline = $state(false);
  let now = $state(0), busy = $state(false), config = $state(null);
  let settings = $derived(config ?? S.settings ?? {});
  let classic = $derived(profile.engine === "classic");
  let run = $derived(selected ? rows.find(r=>r.id===selected) : rows[0]);
  let e = $derived(Object.fromEntries(run?.events ?? []));
  let answer = $derived(e.NativeAudio ?? e.Audio);
  let lead = $derived(run?.before_wake_ms);
  let total = $derived(answer==null ? null : answer+(lead??0));
  let stop = $derived(e.NativeEnd ?? e.Pause ?? e.VadEnd ?? e.EstimatedEnd);
  let duration = $derived(Math.max(1,run?.end ?? now-(run?.time ?? now),...Object.values(e)));
  let active = $derived(run && run.end == null && !offline);
  const fmt = n => n == null ? "—" : n<1000 ? n+" мс" : (n/1000).toFixed(2).replace(".",",")+" с";
  const time = ms => new Date(ms).toLocaleTimeString("ru-RU");
  const titles = {wake:"Активация по имени", start:"Начало сессии", open:"Создана сессия", Ready:"Плеер готов", Speech:"Начало речи", EstimatedEnd:"Последний звук речи · оценка по микрофону",VadEnd:"Сигнал конца речи", NativeEnd:"Конец фразы по сигналу Алисы", Pause:"Конец фразы по паузе", Stream:"Поток STT", Batch:"Пакетный STT", Recognized:"Вопрос распознан", Plugins:"Проверка команд", Checked:"Проверка завершена", Think:"Запрос к модели", Token:"Первый фрагмент ответа", Answer:"Ответ модели получен", Tool:"Вызов инструмента", Synthesis:"Начало синтеза", Audio:"Звук передан плееру", NativeAudio:"Начало озвучки Алисы", Drained:"Плеер завершил вывод (оценка)",NativeDone:"Алиса закончила озвучку", Error:"Ошибка", Timeout:"Тайм-аут", Rejected:"Имя не подтверждено", LiveInput:"Текст вопроса",LiveText:"Текст ответа",LiveDone:"Модель завершила реплику"};
  let error = $derived(["Rejected","Error","Timeout"].find(k=>e[k]!=null));
  let match = $derived(run && run.classic === classic && (classic || run.engine===profile.engine));
  const nativeInput = false;
  let tracks = $derived(classic ? [
    ["mic","Микрофон",e.wake??e.start,run?.stt==="alice" ? e.Stream : e.Ready??e.open,"Вход"],
    ["vad","Конец речи",run?.stt==="alice"?e.EstimatedEnd:e.Speech,run?.stt==="alice"?(e.EstimatedEnd!=null?e.Recognized:null):stop,run?.stt==="alice"?"Яндекс":e.NativeEnd!=null?"Алиса":e.Pause!=null?"Пауза":"VAD"],
    ["stt","Распознавание",e.Stream??e.Batch,e.Recognized,e.Stream!=null?"Поток":e.Batch!=null?"Пакет":"STT"],
    ["llm","Модель",e.Think,e.Answer,"LLM"],
    ["tts","Озвучка",e.Synthesis,answer,"TTS"],
    ["output","Динамик",answer,e.NativeDone??e.Drained,e.NativeAudio!=null?"Алиса":"Плеер"]
  ] : [
    ["mic","Микрофон",e.wake??e.start,e.Ready??e.open,"Вход"],
    ["live","Разговор",e.open,answer??e.LiveDone,"Realtime"],
    ["extra","Инструменты",e.Tool,e.Tool,"Поручения"],
    ["output","Динамик",answer,e.Drained,"Плеер"]
  ]);
  let notice = $state("");
  $effect(()=>{
    if(!visible || !profile.id) return;
    const id=profile.id, ctrl=new AbortController();
    let timer;
    async function poll(){
      if(!document.hidden)try {
        const res=await api("GET","/api/voice/flow",undefined,{signal:ctrl.signal});
        if(ctrl.signal.aborted)return;
        rows=res.runs.filter(r=>r.profile===id);
        now=res.now; offline=false;
        if(selected && !rows.some(r=>r.id===selected))selected=0;
      }catch{if(!ctrl.signal.aborted)offline=true;}
      if(!ctrl.signal.aborted)timer=setTimeout(poll,document.hidden||offline?3000:650);
    }
    poll();
    return ()=>{ctrl.abort();clearTimeout(timer)};
  });
</script>

{#snippet setting(key)}
  {#if key==="mic"}
    <span>Микрофоны колонки</span>
  {:else if key==="vad"}
    <div class="pause">{@render components("pause")}<span>с</span></div>
  {:else if key==="output"}
    <span>{classic && profile.tts_engine==="none"?"Озвучка отключена":classic && "Плеер Джарвиса"}</span>
  {:else}
    {@render components(key)}
  {/if}
{/snippet}

<div class="pipeline">
  <div class="tools">
    <select aria-label="Сеанс" bind:value={selected}>
      <option value={0}>Последний сеанс</option>
      {#each rows as r}<option value={r.id}>{time(r.time)} · {r.classic?"Classic":"Realtime"} #{r.id}</option>{/each}
    </select>
    {#if run}
      <span class:bad={error!=null}>{error?titles[error]:active?"В процессе":time(run.time)}</span>
      <span>От активации <b>{fmt(answer)}</b></span>
      <span>После речи <b>{e.EstimatedEnd!=null && answer!=null?"≈ ":""}{fmt(stop!=null && answer>=stop?answer-stop:null)}</b></span>
    {:else}<span>{profile.id?"Вызовите ассистента для замера":"Сохраните профиль для замера"}</span>{/if}
  </div>
  {#if offline}<small role="alert">Связь с колонкой потеряна. Повторяю подключение…</small>{/if}
  {#if run && !match}<small>Сеанс записан в другом режиме. Его метки доступны в событиях.</small>{/if}
  {#each tracks as [key,title,start,end,hint], index (key)}
    {@const working=match && active && !error && start!=null && end==null}
    {@const seen=match && (start!=null || end!=null)}
    {#if key==="output"}
      <div class="subtotal" class:seen>
        <span>Итого до ответа</span>
        <small>{!match || answer==null ? "До первого звука ответа" : lead!=null ? "От начала речи · оценка" : e.wake!=null ? "От активации" : "От запуска"}</small>
        <b>{match && total!=null ? (lead!=null?"≈ ":"")+fmt(total) : "—"}</b>
      </div>
    {/if}
    <div class="step" class:working class:seen={seen || (match && key==="vad" && e.Stream!=null && run.stt==="alice")}>
      <div class="name"><i></i><div>{title}{classic && !nativeInput && ["mic","vad"].includes(key)?" *":""}<small>{hint}</small></div></div>
      <div class="inputs" class:realtime={!classic}>{@render setting(key)}</div>
      <div class="meter">
        <span>{!seen && match && key==="vad" && run.stt==="alice" && e.Stream!=null?"В STT":!seen?"—":working?"идёт":start!=null && end>start ? ((key==="output" && e.NativeDone==null)||(key==="vad" && e.EstimatedEnd!=null)?"≈ ":"")+fmt(end-start) : end!=null?"+"+fmt(end):"—"}</span>
        <div class="track">
          {#if seen}
            <i style:left={Math.min(97,100*(start??end)/duration)+"%"} style:width={100*Math.max(0,(end??(working?duration:start))-(start??end))/duration+"%"}></i>
          {/if}
        </div>
      </div>
    </div>
  {/each}
  <div class="branch" title="Изменить в настройках «Алиса и Джарвис»">
    <span>↳ Офлайн-команды</span>
    <strong>{settings.command_model==="recognizer" ? "SpotterRecognizer" : settings.command_model==="compare" ? "Сравнение · выполняет Command" : "Command"}</strong>
  </div>
  <small>* Применяется сразу для всех профилей колонки или выбранного плагина. Остальные изменения сохраняются с профилем.</small>
  {#if notice}<small role="alert">{notice}</small>{/if}
  {#if run}
    <details>
      <summary>События сеанса · {run.events.length} · {run.classic?"Classic":"Realtime"}</summary>
      <small>{run.classic?[run.mic,run.stt,run.llm,run.tts].join(" → "):run.engine} · Первый проход этапов, «+» от начала сеанса.</small>
      {#each run.events as [key,at]}<div class="event"><span>{titles[key]||key}</span><span>+{fmt(at)}</span></div>{/each}
    </details>
  {/if}
</div>
<style>
  .pipeline{--ok:#27b58c;--warm:var(--acc,#fa8539);font-size:13px;min-width:0}
  .tools,.event,.branch,.pause,.name{display:flex;align-items:center;gap:10px}
  .tools{flex-wrap:wrap;padding:9px 0;border-bottom:1px solid #8883;font-size:12px;font-variant-numeric:tabular-nums}
  .pipeline .tools select{margin-right:auto;max-width:210px!important;width:210px!important}
  .step{margin:0;display:grid;grid-template-columns:144px minmax(0,1fr) 106px;align-items:center;gap:12px;min-height:56px;padding:6px 0;position:relative}
  .step:before,.subtotal:before{content:"";position:absolute;left:7px;top:0;bottom:0;width:1px;background:#8885}
  .tools + .step:before{top:50%}
  .name{font-weight:550}.name i{width:9px;height:9px;box-sizing:border-box;flex:none;background:#92929a;border-radius:100%;margin:3px;z-index:1;box-shadow:0 0 0 3px var(--card,#1c1b22)}
  .seen .name i,.seen:before,.track i{background:var(--ok)}
  .working .name i,.working .track i{background:var(--warm);animation:shine .8s ease-in-out infinite alternate}
  .working .meter{color:var(--warm)}
  small{display:block;font-weight:400;font-size:12px;opacity:.72;line-height:1.45}
  .inputs{display:flex;gap:5px;align-items:center;flex-wrap:wrap;min-width:0}
  .inputs> :global(*),.inputs :global(.f){flex:1 1 122px;min-width:0}
  .inputs :global(.f){display:block!important;margin:0!important;padding:0!important;border:0!important;background:transparent!important}
  .inputs :global(.f:not(.flow-priority) > label:not(.sw)),.inputs :global(.meta){position:absolute!important;width:1px!important;height:1px;overflow:hidden;clip-path:inset(50%)}
  .inputs :global(.flow-priority){flex:0 0 auto;display:flex!important;gap:6px;align-items:center}
  .pipeline .inputs :global(.flow-priority label.sw){width:36px!important;min-width:0!important;max-width:36px!important;flex:0 0 36px!important}
  .inputs :global(.flow-priority)::before{content:"Приоритет";font-size:12px;color:var(--fg2)}
  .inputs :global(.flow-priority > label:first-child){display:none!important}
  .inputs :global(small),.inputs :global(p){flex-basis:100%;font-size:11px;line-height:1.3;margin:0}
  .inputs :global(select),.inputs :global(input:not([type=checkbox])),.pipeline select{min-width:0;width:100%;height:32px;font-size:12px;box-sizing:border-box;text-overflow:ellipsis}
  .inputs.realtime{align-items:flex-start;row-gap:8px}
  .inputs.realtime :global(.wide){flex:1 0 100%}
  .inputs.realtime :global(.f:not(.flow-priority):not(.flow-reasoning) > label:not(.sw)){
    position:static!important;width:auto!important;height:15px!important;display:block!important;clip-path:none;overflow:hidden;
    text-overflow:ellipsis;white-space:nowrap;font-size:11px!important;line-height:14px!important;margin:0 0 2px!important
  }
  .inputs.realtime :global(.flow-reasoning),.inputs.realtime :global(.flow-priority){margin-top:17px!important}
  .inputs.realtime :global(.flow-priority){min-height:32px}
  .step:has(.realtime :global(.flow-reasoning)){padding-top:6px}
  .inputs.realtime :global(.f:only-child > small.meta){display:block;position:static!important;width:auto!important;height:auto;clip-path:none;margin-top:3px}
  .inputs .pause{flex:0 0 88px;gap:4px}.pause span{opacity:.7}
  .subtotal{display:grid;grid-template-columns:minmax(0,1fr) 106px;align-items:baseline;text-align:right;gap:1px 12px;position:relative;padding:0 0 6px 25px;font-weight:600;font-size:13px}
  .subtotal b{grid-column:2;grid-row:1;border-top:1px solid var(--fg2,#aaa);padding-top:7px;text-align:right;font-variant-numeric:tabular-nums;font-size:14px}
  .subtotal small{grid-column:1;grid-row:2;font-size:11px}.subtotal+.step{margin-bottom:5px}
  .subtotal+.step:before{bottom:50%}
  .step:has(:global(.flow-reasoning)){padding-top:17px}
  .inputs:has(:global(.flow-reasoning)){row-gap:21px}
  .inputs :global(.flow-reasoning){position:relative}
  .inputs :global(.flow-reasoning)::before{position:absolute;bottom:100%;left:0;line-height:14px;white-space:nowrap}
  .inputs :global(.flow-reasoning)::before{content:"Размышления";display:block;color:var(--fg2);font-size:11px;margin-bottom:2px}
  .inputs :global(.flow-reasoning:has(#plugin-effort))::before{content:"Размышления *"}
  .meter{text-align:right;font-size:12px;font-variant-numeric:tabular-nums}
  .track{height:6px;margin-top:4px;background:#8883;position:relative;overflow:hidden;border-radius:5px}
  .track i{position:absolute;min-width:4px;height:100%;border-radius:4px}
  .branch{border-top:1px solid #8883;padding:8px 0;justify-content:flex-start;flex-wrap:wrap;gap:12px}.branch span{width:144px}.branch strong{font-weight:550}
  .bad,[role=alert]{color:#eb795b}
  details{padding-top:10px}summary{cursor:pointer;font-size:13px;font-weight:550}.event{padding:5px 0;border-bottom:1px solid #8882;justify-content:space-between}
  @keyframes shine{to{opacity:.5}}
  @media(prefers-reduced-motion:reduce){.working i{animation:none!important}}
  @media(max-width:820px){.subtotal+.step:before{grid-row:1;top:-7px}.tools+.step:before{grid-row:1;bottom:-7px}.subtotal{grid-template-columns:1fr 85px;gap:2px}.subtotal{column-gap:8px}.step{grid-template-columns:1fr 85px;gap:3px;padding:7px 0}.inputs{grid-column:1/-1;grid-row:2;margin-left:24px}.meter{grid-column:2;grid-row:1}.name small{display:inline;margin-left:6px}.pipeline .tools select{width:100%!important;max-width:100%!important}.branch{gap:4px}.branch span{font-size:12px;width:auto;margin-right:5px}.pipeline .inputs :global(.f){flex-basis:134px}}
</style>
