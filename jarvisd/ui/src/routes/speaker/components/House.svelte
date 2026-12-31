<script>
  import SettingSelect from "#components/SettingSelect.svelte";
  import { ask } from "#helpers/ask.js";
  import { api, toast } from "#helpers/core.js";
  import { household } from "#state/house.js";
  let name=$state(null), password=$state(""), target=$state(""), busy=$state(""), text=$state(""), mode=$state("message"), minutes=$state(5);
  let speakers=$derived($household?.peers||[]);
  let peer=$derived(speakers.find(p=>p.id===target)||speakers[0]);
  let share=$derived($household?.share);
  let partner=$derived(share?.peer?(speakers.find(p=>p.id===share.peer.id)||share.peer):peer);
  let note=$derived(mode==="message"||mode==="message_all");
  let ready=$derived(mode==="message_all"?speakers.some(p=>p.online):!!peer?.online);
  let audio=$derived($household?.audio);
  let audioMode=$derived(!audio||audio.mode==="off"?"":$household.moved?"move":audio.side||"both");
  let audioStatus=$derived(!audio||audio.mode==="off"?"":!audio.peers?"Ожидание связи":audio.local_only?"Играет только здесь. Выберите «Вместе» или канал стереопары, чтобы снова слушать на двух колонках.":audio.streaming?(audio.mode==="follow"?"Получаю звук.":"Передаю звук."):"Соединение установлено, жду музыку из плеера.");
  async function run(op,body="",recipient=peer){
    if(busy)return;
    busy=op;
    try{
      const data=await api("POST","/api/speaker/house",{op,text:body,id:recipient?.id,
        scope:op==="sync_facts"?share.scope:undefined});
      household.set(data);
      password="";
      if(op==="password")toast("Колонки с этим паролем объединятся сами");
      if(op==="name")name=null;
      if(op==="note_voice")toast("Озвучка сообщений сохранена");
      if(op==="sync_volume")toast(body==="on"?"Синхронизация громкости включена":"Синхронизация громкости выключена");
      if(op==="wake_arb")toast(body==="on"?"На слово активации будет отвечать одна колонка":"Отвечать одной колонкой выключено");
      if(op==="sync_facts"||op==="sync_characters")toast(body==="on"?"Обмен разрешён на этой колонке":"Обмен отключён. Полученные записи сохранены");
      if(op==="message"||op==="message_all"||op==="schedule")text="";
      if(data.answer||op==="name")toast(data.answer||"Имя сохранено");
    }catch(e){toast(e.message,true)}
    finally{busy=""}
  }
  function syncStatus(kind) {
    if(!share[kind])return "";
    if(kind==="facts"&&!share.name)return "Обмен приостановлен. Проверьте режим памяти и профиль.";
    if(!partner?.online)return "Колонка не в сети. Обмен продолжится после подключения.";
    return share.synced?.[kind]?"Синхронизировано":"Ожидание. Проверьте версию и разрешение на второй колонке.";
  }
  function submit(e){
    e.preventDefault();
    if(note)return run(mode,text);
    return run("schedule",mode==="timer"?"поставь таймер на "+minutes+" минут":"напомни через "+minutes+" минут "+text);
  }
</script>

{#if !$household}
  <p class="muted">Подключаюсь к колонке…</p>
{:else}
  <section class="sec">
    <div class="sec-h"><h2>Эта колонка</h2></div>
    <div class="sec-b">
      <div class="f">
        <label for="house-name">Имя колонки</label>
        <input id="house-name" type="text" value={name??$household.name} maxlength="32" disabled={!!busy}
          oninput={e=>name=e.currentTarget.value}
          onchange={()=>{if(name?.trim()&&name.trim()!==$household.name)run("name",name.trim())}}
          onkeydown={e=>{if(e.key==="Enter")e.currentTarget.blur()}}/>
        <small>По комнате или имени человека, например «Кухня» или «Маша».</small>
      </div>
      {#if $household.linked}
        <div class="f">
          <label for="house-note-voice">Озвучка сообщений</label>
          <SettingSelect id="house-note-voice" label="Озвучка сообщений" value={$household.note_voice||"auto"}
            options={[["auto","Автоматически"],["sender","На этой колонке"]]}
            disabled={!!busy} onchange={next=>run("note_voice",next)} />
          <small>{$household.note_voice==="sender"?"Эта колонка озвучит текст своим голосом и отправит готовую запись.":"Читает колонка получателя; если у неё нет голоса или лимита, запись отправит эта."}</small>
        </div>
      {/if}
    </div>
  </section>
  {#if $household.linked}
    <section class="sec">
      <div class="sec-h"><h2>Другие колонки</h2></div>
      <div class="sec-b">
        {#if peer}
          <div class="f">
            <label for="house-peer">Колонка</label>
            <select id="house-peer" value={peer.id} onchange={e=>target=e.currentTarget.value}>
              {#each speakers as p}<option value={p.id}>{p.name} · {p.online?"на связи":"не в сети"}</option>{/each}
            </select>
            <!-- Своя панель у каждой колонки: ссылка открывает её вход, адрес и порт сообщает сама колонка (с 0.11.10). -->
            <small>Колонки одного дома находят друг друга в локальной сети.{#if peer.online&&peer.panel}{" "}<a href={peer.panel} target="_blank" rel="noopener">Открыть панель «{peer.name}»</a>{/if}</small>
          </div>
          <div class="f">
            <label for="house-call">Звонок</label>
            <button id="house-call" type="button" class="btn" disabled={!peer.online||!!busy||!!$household.call} onclick={()=>run("call")}>Позвонить</button>
            <small>{#if $household.wake}Принять: «{$household.wake}, ответь».{" "}{/if}Кнопка паузы принимает и завершает звонок.</small>
          </div>
          <div class="f">
            <label for="house-action">Отправить</label>
            <SettingSelect id="house-action" label="Действие" value={mode} options={[["message","Сообщение"],["message_all","Сообщение всем"],["timer","Таймер"],["note","Напоминание"]]}
              disabled={!!busy} onchange={(next) => mode = next} />
          </div>
          <div class="f">
            <label for="house-text">{note?"Текст сообщения":mode==="timer"?"Таймер":"Напоминание"}</label>
            <form class="ctl" onsubmit={submit}>
              {#if mode!=="timer"}
                <input id="house-text" type="text" aria-label="Текст" required maxlength="220" bind:value={text} placeholder={note?"Что передать?":"О чём напомнить?"}/>
              {/if}
              {#if !note}<input id={mode==="timer"?"house-text":undefined} class="num" aria-label="Минуты" type="number" min="1" max="1440" required bind:value={minutes}/><span>мин</span>{/if}
              <button class="btn primary" disabled={!ready||!!busy||(mode!=="timer"&&!text.trim())}>{busy==="message"||busy==="message_all"?"Озвучиваю…":mode==="message_all"?"Передать всем":mode==="message"?"Передать":mode==="timer"?"Запустить":"Напомнить"}</button>
            </form>
            {#if mode==="message"}<small>До 220 символов и 20 секунд звучания.</small>{/if}
            {#if mode==="message_all"}<small>Прозвучит на колонках дома, которые на связи, кроме этой, но не больше чем на восьми за раз. Занятая колонка сообщение не произнесёт.</small>{/if}
          </div>
        {:else}<p class="muted">Ищу колонки… На второй колонке должен быть тот же пароль панели.</p>{/if}
      </div>
    </section>
    {#if share && partner}
      <section class="sec">
        <div class="sec-h">
          <h2>Синхронизация</h2>
          <p>Пара с колонкой «{partner.name}». Включите нужные пункты на обеих колонках. Записи объединятся, правки и удаления передаются в обе стороны.</p>
        </div>
        <div class="sec-b">
          <div class="f">
            <label for="house-facts">Факты о пользователе</label>
            <SettingSelect id="house-facts" label="Факты о пользователе" value={share.facts}
              disabled={!!busy||(!share.facts&&(!partner.online||!share.name))}
              onchange={on=>run("sync_facts",on?"on":"off",partner)} />
            <small>{share.name?share.name+". ":share.facts?"":"Сначала включите память. "}Конспекты, летопись и архив остаются здесь. {syncStatus("facts")}</small>
          </div>
          <div class="f">
            <label for="house-characters">Свои характеры</label>
            <SettingSelect id="house-characters" label="Свои характеры" value={share.characters}
              disabled={!!busy||(!share.characters&&!partner.online)}
              onchange={on=>run("sync_characters",on?"on":"off",partner)} />
            <small>Передаются названия и тексты. Каждый ассистент сохраняет свой выбор. {syncStatus("characters")}</small>
          </div>
          {#if share.peer && speakers.length>1}
            <p class="muted">Чтобы выбрать другую пару, отключите оба пункта.</p>
          {/if}
        </div>
      </section>
    {/if}
    {#if peer || audio?.mode!=="off"}
      <section class="sec">
        <div class="sec-h"><h2>Музыка и стереопара</h2></div>
        <div class="sec-b">
          {#if audio?.mode==="follow"}
            <div class="f">
              <label for="house-audio-stop">Приём музыки</label>
              <button id="house-audio-stop" class="btn" disabled={!!busy} onclick={()=>run("stop")}>Отключить</button>
              <small>{audioStatus}</small>
            </div>
          {:else if peer}
            <div class="f">
              <label for="house-audio">Режим</label>
              <select id="house-audio" value={audioMode} disabled={!peer.online||!!busy}
                onchange={e=>{const v=e.currentTarget.value;e.currentTarget.value=audioMode;void run(v||"stop")}}>
                <option value="">Выключено</option>
                <option value="both">Вместе</option>
                <option value="move">Перенести звук</option>
                <option value="left">Стерео · я слева</option>
                <option value="right">Стерео · я справа</option>
              </select>
              <small>{audioStatus || "«Вместе» — весь трек на обеих колонках. Управление остаётся на исходной колонке."}</small>
            </div>
            {#if audio?.peers && audio.mode==="lead" && peer.online && !$household.moved}
              <div class="f">
                <label for="house-check-audio">Проверка звука</label>
                <button id="house-check-audio" type="button" class="btn" disabled={!!busy || !!$household.call} onclick={()=>run("check_audio")}>{busy==="check_audio"?"Проверяю…":"Проверить"}</button>
              </div>
            {/if}
          {:else}
            <div class="f">
              <label for="house-audio-stop">Музыка на двух колонках</label>
              <button id="house-audio-stop" class="btn" disabled={!!busy} onclick={()=>run("stop")}>Отключить</button>
              <small>{audioStatus}</small>
            </div>
          {/if}
          <div class="f">
            <label for="house-sync-volume">Синхронизация громкости</label>
            <SettingSelect id="house-sync-volume" label="Синхронизация громкости"
              value={Boolean($household.sync_volume ?? audio?.sync_volume)}
              disabled={!!busy}
              onchange={on => run("sync_volume", on ? "on" : "off")} />
            <small>Менять громкость сразу на всех колонках стереопары — с кнопок, голосом и из панели.</small>
          </div>
          <div class="f">
            <label for="house-wake-arb">Отвечать одной колонкой</label>
            <SettingSelect id="house-wake-arb" label="Отвечать одной колонкой"
              value={Boolean($household.wake_arb)}
              disabled={!!busy}
              onchange={on => run("wake_arb", on ? "on" : "off")} />
            <small>Если слово активации услышали несколько колонок дома, отвечает ближайшая — та, что услышала громче. Остальные молчат.</small>
          </div>
        </div>
      </section>
    {/if}
  {/if}
  <!-- Колонки с одинаковым паролем панели — один дом: ключ выводится из пароля при входе, кодов нет. -->
  <section class="sec">
    <div class="sec-h"><h2>Дом</h2><p>Колонки с одинаковым паролем панели находят друг друга сами.</p></div>
    <div class="sec-b">
      {#if !$household.linked || !$household.auto}
        <div class="f">
          <label for="house-password">{$household.linked ? "Объединять по паролю" : "Объединить колонки"}</label>
          <form class="ctl" onsubmit={e=>{e.preventDefault();run("password",password)}}>
            <input id="house-password" type="password" autocomplete="current-password" placeholder="Пароль панели" bind:value={password} required/>
            <button class="btn primary" disabled={!!busy||!password}>Объединить</button>
          </form>
          <small>Обычно это происходит само при входе в панель. Введите пароль, если вы уже вошли или отключали колонку.</small>
        </div>
      {/if}
      {#if $household.linked}
        <div class="f">
          <label for="house-unlink">Отключить от дома</label>
          <button id="house-unlink" class="btn ghost danger" disabled={!!busy} onclick={async()=>{if(await ask("Отключить эту колонку от дома?"))run("unlink")}}>Отключить</button>
          <small>Колонка перестанет видеть остальные, пока вы снова не объедините её паролем.</small>
        </div>
      {/if}
    </div>
  </section>
{/if}
<style>
  .ctl .num{width:75px}
</style>
