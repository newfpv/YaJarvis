<script>
  import { onMount, untrack } from "svelte";
  import { goto } from "$app/navigation";
  import { ask } from "#helpers/ask.js";
  import { api, setDirty, toast } from "#helpers/core.js";
  import { profileWakeWords, reload, S, speaker } from "#state/panelState.js";
  import { profilePath } from "#helpers/paths.js";
  import { createProfile, profilePayload } from "./profileDraft.js";
  import { availableEngines } from "./ProfileBrain/options.js";
  import ProfileBasics from "./ProfileBasics/ProfileBasics.svelte";
  import ProfileBrain from "./ProfileBrain/ProfileBrain.svelte";
  import ProfileVoice from "./ProfileVoice/ProfileVoice.svelte";

  let { base, isNew } = $props();
  const initial = createProfile(untrack(() => base), S);
  let active = $derived(!isNew && initial.id === $speaker?.active);
  const engines = availableEngines();
  const controller = new AbortController();
  const { signal } = controller;
  let profile = $state({ ...initial, led: { ...initial.led } });
  let savedPayload = $state(null);
  let tab = $state("main");
  let working = $state("");
  let revision = 0;
  let basics = $state();
  let brain = $state();
  let voice = $state();
  let draftPayload = $derived(brain ? JSON.stringify(profilePayload(profile, brain.getValues())) : null);
  let dirty = $derived(savedPayload !== null && draftPayload !== savedPayload);
  let ttsProvider = $derived(profile.engine === "classic" ? profile.tts_engine : profile.engine === "eleven_realtime" ? "elevenlabs" : profile.engine);
  let engineReady = $derived(engines.some(({ id }) => id === profile.engine));

  onMount(() => () => controller.abort());

  $effect(() => {
    const section = voice;
    const engine = profile.engine;
    const provider = ttsProvider;
    const ready = engineReady;
    const model = profile.live_model;
    if (section) untrack(() => section.configure(engine, provider, ready, engines.length > 0, model));
  });

  $effect(() => {
    if (savedPayload === null && draftPayload !== null) savedPayload = draftPayload;
    setDirty(dirty);
  });

  function mark() {
    revision++;
  }

  function clearDirty() {
    savedPayload = draftPayload;
    setDirty(false);
  }

  function edit(changes, edited = true) {
    const wasClean = !dirty;
    Object.assign(profile, changes);
    if (edited) mark();
    else if (wasClean && savedPayload !== null) clearDirty();
  }

  function editLighting(changes) {
    Object.assign(profile.led, changes);
    mark();
  }

  function previewModels(engine) {
    const models = brain.getValues();
    if (engine === "classic") return { mode: "classic", tts_engine: profile.tts_engine, tts_model: models.tts };
    return { tts_model: "", live_model: models.live };
  }

  async function run(action, task) {
    if (working) return;
    working = action;
    try {
      await task();
    } catch (error) {
      if (!signal.aborted) toast(error.message, true);
    } finally {
      working = "";
    }
  }

  function save() {
    if (!brain || (!isNew && !dirty)) return;
    return run("save", async () => {
      const submitted = draftPayload;
      const payload = JSON.parse(submitted);
      if (profile.engine === "chatgpt" && profile.chatgpt_dot && !payload.chatgpt_dot_id) {
        tab = "brain";
        throw new Error("Укажите ID Dot или выберите GPT-Live");
      }
      if ((profile.engine === "gemini" || (profile.engine === "classic" && profile.llm_engine === "gemini")) && profile.gemini_agent && !payload.gemini_agent_id) {
        tab = "brain";
        throw new Error("Укажите ID агента Gemini или выключите режим агента");
      }
      const needsElevenVoice = profile.engine === "eleven_realtime" || (profile.engine === "classic" && profile.tts_engine === "elevenlabs");
      if (needsElevenVoice && !payload.tts_voice) { tab = "voice"; throw new Error("Выберите голос ElevenLabs"); }
      const savedRevision = revision;
      const { id } = await api("PUT", "/api/profile", payload, { signal });
      if (!signal.aborted) {
        savedPayload = submitted;
        void voice?.refreshReplies();
      }
      await reload();
      if (signal.aborted) return;
      toast("Сохранено");
      if (isNew) {
        clearDirty();
        await goto(profilePath(id));
        return;
      }
      const stored = S.profiles.find((item) => item.id === id);
      const unchanged = revision === savedRevision;
      if (stored) basics.updateSavedName(stored.name, unchanged);
      if (unchanged) {
        if (stored) {
          profile.name = stored.name;
          profile.wake_words = profileWakeWords(stored);
          basics.updateSavedWakeWords(profile.wake_words);
          brain.updateIdle(stored.idle_s);
          brain.updateSttSilence(stored.stt_silence_s);
        }
        clearDirty();
      }
    });
  }

  async function remove() {
    if (!await ask(`Удалить ассистента «${profile.name}»?`)) return;
    return run("delete", async () => {
      await api("DELETE", "/api/profile?id=" + encodeURIComponent(profile.id), undefined, { signal });
      await reload();
      if (signal.aborted) return;
      clearDirty();
      toast("Удалено");
      await goto("/", { replaceState: true });
    });
  }
</script>

{#snippet tabs()}
  <nav class="section-pills profile-tabs" aria-label="Настройки ассистента">
    {#each [["main","Профиль"],["brain","Модель"],["voice","Голос"]] as [key,title]}
      <button type="button" class:on={tab===key} aria-pressed={tab===key} onclick={()=>tab=key}>{title}</button>
    {/each}
  </nav>
{/snippet}
<ProfileBasics {tabs} dot={profile.engine === "chatgpt" && profile.chatgpt_dot} visible={tab==="main"} bind:this={basics}
  initial={{ name: initial.name, color: initial.color, prompt: initial.prompt, wake_words: profileWakeWords(initial) }}
  prompts={S.prompts} wakeProfiles={S.wake_profiles || []} allProfiles={S.profiles || []}
  profileId={isNew ? "" : initial.id} standalone={S.standalone || {}}
  wakeTraining={Boolean(S.settings.wake_training)} {isNew} {active} onedit={edit}
  ring={initial.led?.listening || ""} previewAvailable={Boolean(S.speaker.leds)} ledEnabled={S.settings?.led?.enabled !== false} onlight={editLighting} />
<div hidden={tab!=="brain"}>
<ProfileBrain visible={tab==="brain"} bind:this={brain} {initial} {profile} {engines} {ttsProvider} {engineReady}
  onedit={edit} onchange={mark} onrefreshvoices={() => voice?.refreshEleven()} />
</div>
<div hidden={tab!=="voice"}>
<ProfileVoice {profile} bind:this={voice} initial={{
  voice: initial.voice, ttsVoice: initial.tts_voice, voiceFallback: initial.voice_fallback || "",
  ttsProvider: initial.engine === "eleven_realtime" ? "elevenlabs" : initial.tts_engine,
  volume: initial.volume,
  elevenVolumeBoost: initial.eleven_volume_boost ?? true,
  elevenOutput: profile.engine === "eleven_realtime" || ttsProvider === "elevenlabs",
}} onedit={edit} {previewModels} {dirty} profileId={isNew ? "" : initial.id} />
</div>
<div class="savebar" class:hidden={!dirty && !isNew && active}>
  <button class="btn primary save" type="button" id="p-save" class:hidden={!isNew && !dirty} disabled={Boolean(working) || !brain || (!isNew && !dirty)} onclick={save}>{isNew ? "Создать" : "Сохранить"}</button>
  {#if !isNew && !active}
    <button class="btn ghost danger" type="button" id="p-del" disabled={Boolean(working)} onclick={remove}>Удалить</button>
  {/if}
  <span class="dirty" class:hidden={!dirty} id="dirty">Не сохранено</span>
</div>
