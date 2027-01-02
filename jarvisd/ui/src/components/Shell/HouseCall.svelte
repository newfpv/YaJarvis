<script>
  import { onMount } from "svelte";
  import { api, toast } from "#helpers/core.js";
  import { household } from "#state/house.js";
  let call=$derived($household?.call);
  $effect(() => {
    const name = $household?.name?.trim();
    document.title = name && name !== "Колонка" ? name + " · Джарвис" : "Джарвис";
  });
  onMount(()=>{
    const ac=new AbortController();
    let loading=false;
    async function poll(){
      if(loading || document.hidden)return;
      loading=true;
      try{household.set(await api("GET","/api/speaker/house",undefined,{signal:ac.signal}))}
      catch {if(!ac.signal.aborted)household.set(null)}
      finally{loading=false}
    }
    const timer=setInterval(poll,2300);
    poll(); document.addEventListener("visibilitychange",poll);
    return ()=>{
      clearInterval(timer);
      ac.abort();
      document.removeEventListener("visibilitychange",poll);
      household.set(null);
      document.title = "Джарвис";
    };
  });
  async function act(op){
    try{household.set(await api("POST","/api/speaker/house",{op}))}
    catch(e){toast(e.message,true)}
  }
</script>
{#if call}
  <section class="call-banner" aria-live="polite">
    <div><small>{call.phase==="live"?"Разговор":call.phase==="incoming"?"Входящий звонок":call.phase==="waiting"?"Вызов…":"Завершение"}</small><b>{call.name}</b></div>
    {#if call.phase==="incoming"}<button onclick={()=>act("answer")}>Ответить</button>{/if}
    <button class="hang" onclick={()=>act("end")}>{call.phase==="incoming"?"Отклонить":"Завершить"}</button>
  </section>
{/if}
<style>
  .call-banner{position:fixed;top:max(12px,env(safe-area-inset-top));left:50%;transform:translateX(-50%);z-index:800;background:var(--card);border:1px solid var(--line);border-radius:18px;box-shadow:0 12px 50px #0004;display:flex;align-items:center;padding:12px 15px;gap:8px;flex-wrap:wrap;width:max-content;max-width:96vw}
  div{display:grid;gap:3px;margin-right:12px;min-width:110px;overflow-wrap:anywhere}small{color:var(--fg2)}
  button{border:0;border-radius:12px;padding:12px;color:white;background:#21774a;cursor:pointer}.hang{background:#ae3535}
</style>
