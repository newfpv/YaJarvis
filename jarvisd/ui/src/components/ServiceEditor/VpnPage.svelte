<script>
  // VPN на странице своего плагина: те же группы и строки, что во всех настройках,
  // без вложенных карточек и системной кнопки выбора файла.
  import { act, api } from "#helpers/core.js";
  import { connNetTest, NET_NAMES, serviceAction, VPN_NAMES } from "#state/connections.js";
  import VpnSubscriptions from "./VpnSubscriptions.svelte";
  import VpnSwitch from "./VpnSwitch.svelte";

  let { state: snapshot, refresh } = $props();
  let vpn = $derived(snapshot.vless || {});
  let network = $state.raw(null);
  let vpnLink = $state("");
  let mode = $state("");
  let wireguard = $derived(vpn.security === "WireGuard");
  let selected = $derived(mode || (wireguard ? "wg" : snapshot.vpn_subscriptions?.length ? "subscriptions" : "link"));
  let wgFile = $state.raw(null);
  let wgInput = $state();
  let wgError = $state("");
  let saving = $state(false);
  let health = $derived(vpn.set ? vpn.tcp_tunnel_health : null);
  let failed = $derived(Boolean(vpn.error) || ["setup_failed", "setup_timeout"].includes(health?.status));
  let title = $derived(vpn.set ? vpn.name || vpn.host || "VPN" : "Не задан");
  let detail = $derived.by(() => {
    if (!vpn.set) return "Сейчас все сервисы подключаются напрямую. Алиса всегда подключается напрямую.";
    const parts = [];
    if (wireguard) parts.push(vpn.handshake ? "Сервер подтвердил соединение · UDP" : "Ожидаем ответ сервера · UDP");
    else if (vpn.network === "balancer") parts.push(`Автовыбор · ${vpn.candidates || vpn.host || "несколько серверов"}${vpn.active_network ? ` · ${vpn.active_network}` : ""}`);
    else if (vpn.host) parts.push(`${vpn.host}:${vpn.port} · ${[vpn.network, vpn.security].filter(Boolean).join(" · ")}`);
    if (health) {
      const text = { traffic_ok: "Получен ответ через туннель", setup_ok: "Ожидаем первый ответ", setup_failed: "Ошибка соединения", setup_timeout: "Время подключения истекло" }[health.status] || "Связь ещё не проверена";
      parts.push(typeof health.age_ms === "number" ? `${text} ${Math.floor(health.age_ms / 1000)} с назад` : text);
    }
    return parts.join(" · ");
  });

  $effect(() => {
    if (!wireguard || vpn.handshake || vpn.error) return;
    // The core refreshes the tunnel snapshot every 30 seconds.
    const timer = setTimeout(() => refresh().catch(() => {}), 31000);
    return () => clearTimeout(timer);
  });

  function choose(kind) {
    if (selected === kind || saving) return;
    mode = kind;
    wgFile = null;
    wgError = "";
    vpnLink = "";
  }

  async function importProfile(event) {
    const file = wgFile;
    if (!file || saving) return;
    const button = event.currentTarget;
    wgError = "";
    saving = true;
    try {
      if (!file.size || file.size > 32768) throw new Error("Выберите непустой файл .conf до 32 КиБ.");
      const link = (await file.text()).trim();
      const first = link.split(/\r?\n/).map(s => s.trim()).find(s => s && !/^[#;]/.test(s));
      if (first?.toLowerCase() !== "[interface]") throw new Error("В начале файла нужен раздел [Interface].");
      await act(button, async () => {
        await api("PUT", "/api/vless", { link });
        if (wgInput) wgInput.value = "";
        wgFile = null;
        network = null;
        await refresh();
      }, "Профиль WireGuard сохранён");
    } catch (error) {
      wgError = error.message || "Не удалось прочитать файл.";
    } finally { saving = false; }
  }

  // Общий обработчик кнопок сервисов ищет поля по id на странице.
  function action(event) {
    return serviceAction(event.currentTarget, document, refresh);
  }
</script>

<section class="sec vpn-page">
  <div class="sec-h">
    <h2>Подключение</h2>
    <p>VPN только для сервисов Джарвиса. Какие из них идут через туннель, выбирается ниже.</p>
  </div>
  <div class="sec-b">
    <div class="f">
      <label for="vless-clear" class:vpn-ok={vpn.set && !failed && (vpn.handshake || health?.status === "traffic_ok")}>{title}</label>
      {#if vpn.set}
        <button type="button" class="btn ghost danger" id="vless-clear" onclick={action}>Убрать VPN</button>
      {/if}
      <small class:err={failed}>{detail}</small>
    </div>
    {#if vpn.error}<p class="err">{vpn.error}</p>{/if}
    <div class="f">
      <label for="vpn-mode">Способ подключения</label>
      <span class="ctl">
        <span id="vpn-mode" class="seg vpn-choices" role="group" aria-label="Способ подключения">
          {#each [["link", "Ссылка"], ["wg", "WireGuard / AmneziaWG"], ["subscriptions", "Подписки"]] as [kind, label] (kind)}
            <button type="button" class:on={selected === kind} aria-pressed={selected === kind} disabled={saving}
              onclick={() => choose(kind)}>{label}</button>
          {/each}
        </span>
      </span>
    </div>
    {#if selected === "wg"}
      <div class="f">
        <label for="wg-file">Файл WireGuard / AmneziaWG</label>
        <span class="ctl">
          <label class="btn" class:disabled={saving} for="wg-file">{wgFile ? "Другой файл" : "Выбрать .conf"}</label>
          <button type="button" class="btn primary" disabled={!wgFile || saving} onclick={importProfile}>{vpn.set ? "Заменить" : "Подключить"}</button>
        </span>
        <input id="wg-file" class="vpn-file" type="file" accept=".conf" disabled={saving} bind:this={wgInput}
          onchange={(e) => { wgFile = e.currentTarget.files?.[0] || null; wgError = ""; }}>
        {#if wgError}
          <small class="err" role="alert">{wgError}</small>
        {:else}
          <small>{wgFile ? `Выбран ${wgFile.name}. ` : ""}Файлы .conf для WireGuard и AmneziaWG распознаются автоматически. Один Peer, адрес DNS внутри туннеля, до 32 КиБ. В файле есть закрытый ключ — не пересылайте его.</small>
        {/if}
      </div>
    {:else if selected === "link"}
      <div class="f wide">
        <label for="vless">Ссылка VPN или прокси</label>
        <textarea id="vless" class="code" rows="2" placeholder="vless://… · hysteria2://… · socks5://… · http://… · https://…" spellcheck="false" autocomplete="off" bind:value={vpnLink}></textarea>
        <div class="vpn-actions">
          <small>Ссылка из приложения VPN или адрес прокси.</small>
          <button type="button" class="btn primary" id="vless-save" disabled={!vpnLink.trim()} onclick={action}>{vpn.set ? "Заменить ссылку" : "Сохранить"}</button>
        </div>
      </div>
    {/if}
  </div>
</section>

{#if selected === "subscriptions"}
  <section class="sec vpn-page">
    <div class="sec-h">
      <h2>Серверы VPN</h2>
      <p>Подписка провайдера или свой список ссылок VLESS / Hysteria2. Выберите сервер, через который пойдут сервисы.</p>
    </div>
    <div class="sec-b vpn-subs">
      <VpnSubscriptions state={snapshot} {refresh} flat />
    </div>
  </section>
{/if}

<section class="sec vpn-page">
  <div class="sec-h">
    <h2>Через VPN</h2>
    <p>Выключенные сервисы подключаются напрямую.</p>
  </div>
  <div class="sec-b">
    <div class="vpn-list">
      {#each VPN_NAMES as [serviceId, label] (serviceId)}
        <VpnSwitch id={serviceId} {label} state={snapshot} {action} describe={false} />
      {/each}
    </div>
    {#if snapshot.vpn_plugins?.length}
      <h3 class="vpn-sub-h">Отдельные плагины</h3>
      <div class="vpn-list">
        {#each snapshot.vpn_plugins as p (p.id)}
          <VpnSwitch id={`plugin:${p.id}`} label={p.name} state={snapshot} {action} describe={false} />
        {/each}
      </div>
    {/if}
  </div>
</section>

<section class="sec vpn-page">
  <div class="sec-h"><h2>Проверка связи</h2></div>
  <div class="sec-b">
    <div class="f">
      <label for="vpn-net-test">Время ответа сервисов</label>
      <button id="vpn-net-test" type="button" class="btn" data-net
        onclick={(event) => connNetTest(event.currentTarget, (result) => { network = result; })}>Проверить</button>
      <small>Запрос к каждому сервису, включая установку соединения.</small>
    </div>
    {#if network?.pending}
      <div class="vpn-net" id="net-res"><div class="nr pending"><span class="spin"></span>Проверяю…</div></div>
    {:else if network}
      <div class="vpn-net" id="net-res">
        {#each Object.entries(network.results) as [name, result] (name)}
          <div class={["nr", result.ok ? "ok" : "bad"]}><b>{NET_NAMES[name] || name}</b><span>{result.ok ? `${result.ms} мс` : result.error || "нет связи"}</span></div>
        {/each}
      </div>
    {/if}
  </div>
</section>

<style>
  .vpn-file { position: absolute; width: 1px; height: 1px; opacity: 0; pointer-events: none; }
  .vpn-sub-h { margin: 18px 0 8px; font-size: 13px; font-weight: 600; color: var(--muted); }
  .btn.disabled { opacity: .5; pointer-events: none; }
  .vpn-ok::before { content: ""; display: inline-block; width: 8px; height: 8px; margin-right: 8px; border-radius: 50%; background: var(--ok, #3ccf7a); vertical-align: 1px; }
  .vpn-actions { display: flex; align-items: center; justify-content: space-between; gap: 12px; flex-wrap: wrap; }
  .vpn-actions small { font-size: 12.5px; color: var(--fg2); }
  .vpn-list { display: grid; grid-template-columns: repeat(auto-fill, minmax(240px, 1fr)); column-gap: 32px; }
  .vpn-list :global(.vpn-sw) { min-height: 44px; }
  .vpn-net { display: grid; grid-template-columns: repeat(auto-fill, minmax(200px, 1fr)); gap: 0 32px; }
  .vpn-net .nr { display: flex; align-items: baseline; justify-content: space-between; gap: 12px; min-height: 0; padding: 9px 0; border: 0; border-bottom: 1px solid var(--soft-line); border-radius: 0; background: none; font-size: 13.5px; }
  .vpn-net .nr.pending { align-items: center; justify-content: flex-start; border-bottom: 0; }
  .vpn-net .nr b { min-width: 0; }
  .vpn-net .nr span { color: var(--fg2); font-variant-numeric: tabular-nums; text-align: right; overflow-wrap: anywhere; }
  .vpn-net .nr.ok span { color: var(--ok, #3ccf7a); }
  .vpn-net .nr.bad span { color: var(--err, #ff6b6b); }
  .vpn-subs { padding-block: 16px !important; }
</style>
