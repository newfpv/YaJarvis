<script>
  import { tick } from "svelte";
  import { icon } from "#helpers/core.js";
  import { profilePath } from "#helpers/paths.js";
  let {profiles,training,has}= $props();
  let dialog=$state(), field=$state(), query=$state("");
  import { destinations, matches, pluginNav } from "#helpers/preferences.js";
  import { reveal } from "#helpers/reveal.js";
  import { findSettings } from "#helpers/settingsIndex.js";
  const sections=[
    ["Главная","/","home","чат диалог поговорить"],
    ["Плеер","/player","music","плейлист мои треки музыка поиск очередь яндекс youtube"],
    ["Умный дом","/home-assistant","home","сценарии устройства home assistant"],
    ["Новый ассистент",profilePath("new"),"plus","добавить профиль"],
  ];
  let results=$derived([
    ...sections,
    ...[...destinations, ...$pluginNav].filter(d=>training || d[2]!=="/training").map(([group,label,url,glyph,keys])=>[label,url,glyph,group+" "+keys]),
    ...profiles.map(p=>[p.name,profilePath(p.id),"mic","ассистент голос профиль цвет модель"]),
  ].filter(([name,,,keys])=>matches(query,name,keys)));
  let assistant=$derived(profiles.find(p=>p.active)||profiles[0]);
  let found=$derived(findSettings(query,assistant&&profilePath(assistant.id),has));
  async function show(){query="";dialog.showModal();await tick();field.focus()}
  function key(e){
    if((e.metaKey||e.ctrlKey)&&e.key.toLowerCase()==="k"){e.preventDefault();if(dialog.open)dialog.close();else show();return}
    if(!dialog?.open)return;
    const items=[...dialog.querySelectorAll("a")];
    const i=items.indexOf(document.activeElement);
    if(e.key==="ArrowDown"||e.key==="ArrowUp"){
      e.preventDefault();(items[Math.max(-1,Math.min(items.length-1,i+(e.key==="ArrowDown"?1:-1)))]||field).focus()
    } else if (e.key === "Enter" && !e.isComposing && document.activeElement === field) {
      // Closing the dialog returns focus to its opener. Do not send Enter to it as well.
      e.preventDefault();
      items[0]?.click();
    }
  }
</script>
<svelte:window onkeydown={key}/>
<dialog bind:this={dialog} aria-label="Поиск по панели">
  <div class="find-top">{@html icon("search")}<input type="search" placeholder="Например, яркость" aria-label="Поиск по панели" bind:this={field} bind:value={query}/><button type="button" aria-label="Закрыть" onclick={()=>dialog.close()}>{@html icon("x")}</button></div>
  <div class="results">
    {#each found as item (item.url + item.label)}
      <a href={item.url} onclick={()=>{dialog.close();reveal(item.url,item.label,item.tab)}}>{@html icon("tune")}<span>{item.label}</span><small>{item.section}</small>{@html icon("right")}</a>
    {/each}
    {#each results as [title,href,glyph]}
      <a {href} onclick={()=>dialog.close()}>{@html icon(glyph)}{title}{@html icon("right")}</a>
    {:else}{#if !found.length}<p>Такой настройки нет. Попробуйте другое слово.</p>{/if}{/each}
  </div>
</dialog>
<style>
  .find-top,.results a{display:flex;align-items:center;gap:10px}
  dialog{width:min(94vw,540px);margin:10dvh auto auto;border:1px solid var(--line2);border-radius:21px;padding:0;background:var(--card);color:var(--fg);box-shadow:0 25px 100px #0006}
  dialog::backdrop{background:#07080bbd;backdrop-filter:blur(8px)}
  .find-top{padding:10px 18px;border-bottom:1px solid var(--line)}
  .find-top input{flex:1;background:none;border:none;box-shadow:none;padding:0;min-width:0;font-size:16px}
  .find-top button{display:grid;place-items:center;width:40px;height:40px;background:none;border:0;cursor:pointer}
  .results{max-height:60dvh;overflow:auto;padding:10px}
  .results a{border-radius:12px;min-height:48px;padding:0 14px;cursor:pointer}
  .results a:is(:hover,:focus-visible){background:var(--raise);color:var(--acc-ink)}
  .results :global(svg){color:var(--fg2);width:18px;flex:none}
  .results :global(svg:last-child){margin-left:auto;width:14px}
  .results p{margin:18px}
  .results small{color:var(--fg3);font-size:12px;white-space:nowrap}
  .results span{min-width:0}
</style>
