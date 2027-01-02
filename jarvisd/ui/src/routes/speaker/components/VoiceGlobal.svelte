<script>
  // Порог узнавания у каждого ассистента. Сами голоса записывают в разделе «Люди».
  import { onMount } from "svelte";
  import SettingRange from "#components/SettingRange.svelte";
  import { api, toast } from "#helpers/core.js";

  let { settings, assistants = [], active, pending, save } = $props();
  let data = $state(null);
  let assistant = $state("");
  let id = $derived(assistants.some((a) => a.id === assistant) ? assistant : active);
  // Штатный движок биометрии: 66–100 %. Движок с другой шкалой объявляет её сам (/api/people).
  let thresholdMin = $derived(data?.threshold_min ?? 66);
  let thresholdDefault = $derived(data?.threshold_default ?? 81.5);
  let threshold = $derived(settings.bio_thresholds?.[id] ?? thresholdDefault);
  let count = $derived(data?.voiceprints?.length || 0);

  onMount(() => { api("GET", "/api/people").then((people) => { data = people; }).catch((error) => toast(error.message, true)); });
</script>

{#if data?.error}
  <div class="f"><span>Голос не узнать</span><small class="err">{data.error}</small></div>
{/if}
<div class="f">
  <span>Кого узнаёт колонка</span>
  <a class="btn" href="/people">{count ? "Открыть раздел «Люди»" : "Записать первый голос"}</a>
  <small>Там записывают голос и выбирают, кто из ассистентов отвечает человеку и помнить ли его разговоры. Это не защита: доступ к колонке голос не ограничивает.</small>
</div>
{#if assistants.length > 1}
  <div class="f">
    <label for="voice-assistant">Ассистент</label>
    <select id="voice-assistant" value={id} onchange={(event) => { assistant = event.currentTarget.value; }}>
      {#each assistants as a (a.id)}<option value={a.id}>{a.name}</option>{/each}
    </select>
  </div>
{/if}
{#key id}
  <div class="f">
    <label for="voice-threshold">Порог узнавания</label>
    <SettingRange id="voice-threshold" label="Порог узнавания" min={thresholdMin} max={100} step={0.5} value={threshold}
      format={(value) => `${Number(value).toLocaleString("ru-RU")}%`} disabled={pending.has("bio_thresholds")}
      onchange={(value) => save("bio_thresholds", () => ({ bio_thresholds: { [id]: value } }), "Порог сохранён")} />
    <small>Свой у каждого ассистента. Ниже — узнаёт чаще, но может перепутать похожие голоса.</small>
  </div>
{/key}
