<script>
  import { getContext } from "svelte";
  const choose=getContext("openAssistantPicker");
  import { onMount, tick } from "svelte";
  import { api, icon, ring, toast } from "#helpers/core.js";
  import { avatar, journal, journalHasMore, S, speaker, speakerState } from "#state/panelState.js";
  import { profilePath } from "#helpers/paths.js";
  import { chatMessages } from "./messages.js";
  import Message from "./Message/Message.svelte";

  import HomeOverview from "../HomeOverview/HomeOverview.svelte";

  let { poll, overview } = $props();
  const controller = new AbortController();
  const { signal } = controller;
  let snapshot = $state.raw(readChat());
  // Идентификатор уже разрешён детектором, в том числе для общих слов активации.
  let speakingId = $derived($speaker?.last_profile || "");
  let profile = $derived($speaker?.profiles.find(p => p.id === (speakingId || $speaker.active)) || $speaker?.profiles.find(p => p.id === $speaker?.active) || $speaker?.profiles[0]);
  const answeredBy = (turn) => {
    const list = $speaker?.profiles || [];
    if (list.length < 2 || !turn.profile || turn.profile === $speaker?.active) return "";
    return list.find(p => p.id === turn.profile)?.name || "";
  };
  let draft = $state("");
  let speak = $state(readVoicePreference());
  let sending = $state(false);
  const speakerActions = $state({ talk: false, stop: false, chat: false });
  let feed = $state();
  let animate = $state(false);
  let receivedHistory = journal.length > 0;
  let stickToBottom = true;
  let loadingOlder = false;
  let hasMore = journalHasMore;
  let pollTimer;

  let rows = $derived(chatMessages(snapshot.turns, snapshot.phase, answeredBy));
  let status = $derived(snapshot.talking ? "говорит и слушает…"
    : snapshot.state.title.replace(/^Жду/, "ждёт").replace(/^Микрофон/, "микрофон"));
  let typing = $derived(draft.trim() !== "");

  onMount(() => {
    // Виджет сжали или растянули: последнее сообщение остаётся на виду.
    const size = new ResizeObserver(() => { if (stickToBottom) followFeed(); });
    size.observe(feed);
    return () => {
      size.disconnect();
      controller.abort();
      clearTimeout(pollTimer);
    };
  });

  $effect(() => {
    // После обновления строк прокручиваем ленту, если пользователь уже был внизу.
    if (rows.length) followFeed();
  });

  function readChat() {
    return {
      state: speakerState(),
      wakeWord: S.settings.wake_word || "Джарвис",
      talking: S.speaker.talking,
      chat: S.speaker.chat,
      phase: S.speaker.phase,
      turns: journal,
    };
  }

  export function refresh() {
    // Do not play the word animation for the entire history on the initial poll.
    animate = receivedHistory;
    const next = readChat();
    const tail = journal.at(-1);
    // Keep previously fetched pages across live polls, but drop them on a restart.
    const index = tail ? snapshot.turns.findIndex(t => t.id === tail.id && t.ts === tail.ts) : -1;
    if (journalHasMore && index >= 0 && index < snapshot.turns.length - 1) {
      next.turns = journal.concat(snapshot.turns.slice(index + 1)).slice(0, 200);
    } else {
      hasMore = journalHasMore;
    }
    snapshot = next;
    receivedHistory = true;
  }

  function readVoicePreference() {
    try { return localStorage.getItem("jarvis.speak") !== "0"; }
    catch { return true; }
  }

  function toggleVoice() {
    speak = !speak;
    try { localStorage.setItem("jarvis.speak", speak ? "1" : "0"); }
    catch { /* Настройка всё равно действует до ухода со страницы. */ }
  }

  function onScroll(event) {
    const node = event.currentTarget;
    stickToBottom = node.scrollHeight - node.scrollTop - node.clientHeight < 32;
    if (!stickToBottom && node.scrollTop < 120) void loadOlder();
  }

  async function loadOlder() {
    const tail = snapshot.turns.at(-1);
    if (loadingOlder || !hasMore || !tail?.id || snapshot.turns.length >= 200) return;
    loadingOlder = true;
    try {
      const data = await api("GET", "/api/journal?before=" + tail.id, undefined, { signal });
      if (signal.aborted || snapshot.turns.at(-1)?.id !== tail.id) return;
      const older = (data.items || []).filter(t => t.id < tail.id);
      hasMore = !!data.has_more && older.length > 0;
      if (!older.length) return;
      const height = feed.scrollHeight;
      animate = false;
      snapshot = { ...snapshot, turns: snapshot.turns.concat(older).slice(0, 200) };
      await tick();
      if (!stickToBottom && feed?.isConnected) feed.scrollTop += feed.scrollHeight - height;
    } catch (error) {
      if (!signal.aborted) toast(error.message, true);
    } finally {
      loadingOlder = false;
    }
  }

  function followFeed() {
    if (stickToBottom && feed?.isConnected) feed.scrollTop = feed.scrollHeight;
  }

  async function send(event) {
    event.preventDefault();
    const submitted = draft;
    const text = submitted.trim();
    if (!text || sending) return;
    sending = true;
    try {
      await api("POST", "/api/say", { text, speak }, { signal });
      if (draft === submitted) draft = "";
      stickToBottom = true;
      followFeed();
      void poll();
      clearTimeout(pollTimer);
      pollTimer = setTimeout(poll, 700);
    } catch (error) {
      if (!signal.aborted) toast(error.message, true);
    } finally {
      sending = false;
    }
  }

  async function controlSpeaker(action) {
    if (speakerActions[action]) return;
    speakerActions[action] = true;
    try {
      await api("POST", action === "chat" ? "/api/talk?mode=chat" : "/api/" + action, undefined, { signal });
      if (action === "talk") toast("Слушаю…");
      if (action === "chat") toast("Режим общения включён. Закончить — «стоп» или «пока»");
    } catch (error) {
      if (!signal.aborted) toast(error.message, true);
    } finally {
      speakerActions[action] = false;
    }
  }
</script>

<header class="tg-h">
  <button class="chat-profile" type="button" aria-label="Выбрать ассистента" aria-haspopup="dialog" onclick={choose}>
  <span class="tg-av">
    <span id="now-ring" class="ringbox">{@html ring(snapshot.state.ring, "av")}</span>
    {#if profile}{@html avatar(profile)}{/if}
  </span>
  <span class="tg-who">
    <b>{profile?.name || "Джарвис"}</b>
    <span id="tg-status" class="tg-st" class:live={snapshot.talking} class:warn={!snapshot.talking && snapshot.state.ring === "off"}>
      {status}
    </span>
  </span>
  </button>
  {#if profile}
    <a class="ib lg" href={profilePath(profile.id)} aria-label="Настроить ассистента">{@html icon("tune")}</a>
  {/if}
</header>

<div class="tg-body" id="feed" bind:this={feed} onscroll={onScroll}>
  {#each rows as row (row.key)}
    <Message {row} {animate} follow={followFeed} />
  {:else}
    <div class="tg-empty">
      <span class="voice-mark" aria-hidden="true">{#each [11,23,37,22,44,28,16,24,10] as h}<i style:height={h+"px"}></i>{/each}</span>
      <b>Задайте вопрос</b>
      <span>Скажите «{snapshot.wakeWord}, какая погода?» или напишите сообщение</span>
      <HomeOverview {overview} />
    </div>
  {/each}
</div>

<form class="tg-f" id="say-form" onsubmit={send}>
  <input type="text" id="say" maxlength="600" bind:value={draft} autocomplete="off" aria-label="Сообщение ассистенту"
    placeholder={snapshot.talking ? "Идёт разговор — можно и написать" : "Сообщение"}>
  <button class="ib lg" class:on={speak} id="say-voice" type="button" aria-pressed={speak} onclick={toggleVoice}
    data-tip={speak ? "Ответ прозвучит на колонке. Нажмите, чтобы отвечал только текстом" : "Ответ только текстом. Нажмите, чтобы читал вслух на колонке"}
    aria-label="Читать ответ вслух на колонке">{@html icon(speak ? "voice" : "mute")}</button>
  {#if snapshot.talking && !snapshot.chat}
    <button class="ib lg" id="chat-mode" type="button" disabled={speakerActions.chat} onclick={() => controlSpeaker("chat")}
      data-tip="Режим общения: говорите сколько угодно, разговор не закроется сам" aria-label="Режим общения">{@html icon("repeat")}</button>
  {/if}
  {#if snapshot.talking}
    <button class="rb" id="stop" type="button" disabled={speakerActions.stop} onclick={() => controlSpeaker("stop")}
      data-tip="Оборвать разговор" aria-label="Стоп">{@html icon("stop", "solid")}</button>
  {/if}
  {#if typing}
    <button class="rb primary" id="send" type="submit" disabled={sending} aria-label="Отправить">{@html icon("send")}</button>
  {:else}
    <button class="rb primary" id="talk" type="button" disabled={speakerActions.talk} onclick={() => controlSpeaker("talk")}
      data-tip="Колонка сразу начнёт слушать — как при голосовой активации" aria-label="Поговорить">{@html icon("mic")}</button>
  {/if}
</form>
