<script module>
  const messageClasses = {
    day: "svc day",
    service: "svc",
    plugin: "svc plugin",
    message: "b me",
    listening: "b me live",
    answer: "b him ans",
    thinking: "b him think",
    speaking: "b him speak",
    error: "b him err",
  };
  const messageLabels = {
    listening: "Говорите",
    thinking: "Джарвис думает",
    speaking: "Джарвис отвечает",
  };
</script>

<script>
  import { untrack } from "svelte";
  import { icon, tip, toast } from "#helpers/core.js";
  import { animateAnswer } from "./animateAnswer.js";

  let { row, animate, follow } = $props();
  const entering = untrack(() => animate && row.kind !== "answer");
  let node = $state();
  let previousAnswer;
  let previousSize;
  let playing = $state(false);
  let player;

  // «Послушать»: звук реплики ровно таким, каким его получила нейросеть.
  function listen() {
    if (playing) {
      player?.pause();
      playing = false;
      return;
    }
    player = new Audio(row.heard + "?t=" + Date.now());
    player.onended = () => { playing = false; };
    player.onerror = () => {
      playing = false;
      toast("Записи уже нет: колонка хранит звук только последних разговоров", true);
    };
    playing = true;
    player.play().catch(() => { playing = false; });
  }

  $effect(() => () => player?.pause());

  $effect.pre(() => {
    if (row.answer === previousAnswer) return;
    previousAnswer = row.answer;
    previousSize = node?.isConnected ? { w: node.offsetWidth, h: node.offsetHeight } : undefined;
  });
</script>

{#snippet timestamp()}
  {#if row.fragments}{@html tip("Сообщения могут быть сгруппированы неточно")}{/if}
  {row.time}
{/snippet}

<div bind:this={node} class={messageClasses[row.kind]} class:new={entering && row.kind !== "answer"} aria-label={messageLabels[row.kind]}>
  {#if row.kind === "day" || row.kind === "service"}
    {row.text}
  {:else if row.kind === "plugin"}
    <span class="plugin-head">Плагин «{row.plugin}»{#if row.label} · {row.label}{/if}</span>
    <span class="plugin-text">{row.text}</span>
    <span class="plugin-time">{row.time}</span>
  {:else if row.kind === "message" || row.kind === "error"}
    <span class="t">{row.text}</span>
    <span class="m">
      {#if row.heard}
        <button class="heard" class:on={playing} type="button" onclick={listen}
          data-tip="Послушать, что услышала нейросеть" aria-label={playing ? "Остановить" : "Послушать, что услышала нейросеть"}>
          {@html icon(playing ? "stop" : "play", "solid")}{playing ? "Стоп" : "Послушать"}
        </button>
      {/if}
      {@render timestamp()}
      {#if row.kind === "message"}{@html icon(row.answered ? "read" : "sent")}{/if}
    </span>
  {:else if row.kind === "listening"}
    <span class="wave" aria-hidden="true"><i></i><i></i><i></i><i></i><i></i><i></i><i></i></span>
    <span class="t">Слушаю</span>
  {:else if row.kind === "thinking"}
    <span class="think-t">Думаю</span>
  {:else if row.kind === "speaking"}
    <span class="eqw" aria-hidden="true"><i></i><i></i><i></i><i></i><i></i></span>
    <span class="t">Отвечает</span>
  {:else if row.kind === "answer"}
    <span class="t" use:animateAnswer={{ text: row.answer, animate, follow, measure: () => previousSize }}></span>
    <span class="m">{@render timestamp()}</span>
  {/if}
</div>
