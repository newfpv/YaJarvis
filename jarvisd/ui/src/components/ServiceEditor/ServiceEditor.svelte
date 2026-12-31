<script>
  import { act, api } from "#helpers/core.js";
  import { connNetTest, NET_NAMES, serviceAction, VPN_NAMES } from "#state/connections.js";
  import AccountSettings from "./AccountSettings.svelte";
  import HomeAssistant from "./HomeAssistant.svelte";
  import KeySettings from "./KeySettings.svelte";
  import VpnSubscriptions from "./VpnSubscriptions.svelte";
  import VpnSwitch from "./VpnSwitch.svelte";

  let { service, state: snapshot, refresh } = $props();
  let id = $derived(service.id);
  let vpn = $derived(snapshot.vless || {});
  let multipleKeys = $derived((id === "gemini" && snapshot.gemini_keys?.length > 1) || (id === "elevenlabs" && snapshot.eleven_keys?.length > 1));
  let logout = $derived({ chatgpt: "cg-out", smartlife: "sl-out", xiaomi: "xm-out", youtube: "ya-out" }[id]);
  let body = $state();
  let homeAssistant = $state();
  let network = $state.raw(null);
  let vpnLink = $state("");
  let mode = $state("");
  let wireguard = $derived(vpn.security === "WireGuard");
  let selected = $derived(mode || (wireguard ? "wg" : snapshot.vpn_subscriptions?.length ? "subscriptions" : "link"));
  let wgFile = $state.raw(null);
  let wgError = $state("");
  let saving = $state(false);

  $effect(() => {
    if (id !== "vpn" || !wireguard || vpn.handshake || vpn.error) return;
    // The core refreshes the tunnel snapshot every 30 seconds.
    const timer = setTimeout(() => refresh().catch(() => {}), 31000);
    return () => clearTimeout(timer);
  });

  async function importProfile(event) {
    const file = wgFile;
    if (!file || saving) return;
    const button = event.currentTarget;
    const input = body.querySelector("#wg-file");
    wgError = "";
    saving = true;
    try {
      if (!file.size || file.size > 32768) throw new Error("Выберите непустой файл .conf до 32 КиБ.");
      const link = (await file.text()).trim();
      const first = link.split(/\r?\n/).map(s => s.trim()).find(s => s && !/^[#;]/.test(s));
      if (first?.toLowerCase() !== "[interface]") throw new Error("В начале файла нужен раздел [Interface].");
      await act(button, async () => {
        await api("PUT", "/api/vless", { link });
        input.value = "";
        wgFile = null;
        network = null;
        await refresh();
      }, "Профиль WireGuard сохранён");
    } catch (error) {
      wgError = error.message || "Не удалось прочитать файл.";
    } finally { saving = false; }
  }

  function action(event) {
    return serviceAction(event.currentTarget, body, refresh);
  }

  function keydown(event) {
    if (event.key !== "Enter") return;
    const target = event.currentTarget;
    if (target.id === "sl-code") body.querySelector("#sl-in")?.click();
    else if (target.id === "ym-token") body.querySelector("#ym-save")?.click();
    else body.querySelector("[data-key]")?.click();
  }
</script>

<p class="cn-about">{service.about}{service.more ? ". " + service.more : ""}</p>
<div class="cn-body" bind:this={body}>
  {#if service.keyField}
    <KeySettings {service} state={snapshot} {action} {keydown} {refresh} />
  {:else if id === "homeassistant"}
    <HomeAssistant state={snapshot} {refresh} bind:this={homeAssistant} />
  {:else if id === "vpn"}
    {#if vpn.set}
      <div class={["vpn", vpn.error || ["setup_failed", "setup_timeout"].includes(vpn.tcp_tunnel_health?.status) ? "bad" : vpn.handshake || vpn.tcp_tunnel_health?.status === "traffic_ok" ? "ok" : ""]}>
        <b>{vpn.name || vpn.host || "VPN"}</b>
        {#if wireguard}
          <small>{vpn.handshake ? "Сервер подтвердил соединение" : "Ожидаем ответ сервера"} · UDP</small>
        {:else if vpn.host}
          <small>{vpn.host}:{vpn.port} · {[vpn.network, vpn.security].filter(Boolean).join(" · ")}</small>
        {/if}
      </div>
    {:else}
      <p class="note">Сейчас все сервисы подключаются напрямую.</p>
    {/if}
    {#if vpn.error}<p class="err">{vpn.error}</p>{/if}
    {#if vpn.set && vpn.tcp_tunnel_health}
      {@const health = vpn.tcp_tunnel_health}
      <p class={["note", health.status === "setup_failed" || health.status === "setup_timeout" ? "err" : ""]}>
        {health.status === "traffic_ok" ? "Получен ответ через туннель" : health.status === "setup_ok" ? "Ожидаем первый ответ" : health.status === "setup_failed" ? "Ошибка соединения" : health.status === "setup_timeout" ? "Время подключения истекло" : "Связь ещё не проверена"}
        {#if typeof health.age_ms === "number"} · {Math.floor(health.age_ms / 1000)} с назад{/if}
      </p>
    {/if}
    <div class="vpn-choices" role="group" aria-label="Способ подключения">
      {#each [["link", "Ссылка"], ["wg", "WireGuard / AmneziaWG"], ["subscriptions", "Подписки"]] as [kind, label] (kind)}
        <button type="button" class="btn" aria-pressed={selected === kind} disabled={saving}
          onclick={() => { if (selected !== kind) { mode = kind; wgFile = null; wgError = ""; vpnLink = ""; } }}>{label}</button>
      {/each}
    </div>
    {#if selected === "subscriptions"}
      <VpnSubscriptions state={snapshot} {refresh} />
    {:else if selected === "wg"}
      <div class="f">
        <label for="wg-file">Файл WireGuard / AmneziaWG</label>
        <input id="wg-file" type="file" accept=".conf" disabled={saving}
          onchange={(e) => { wgFile = e.currentTarget.files?.[0]; wgError = ""; }}>
        <small class="note">Файлы .conf для WireGuard и AmneziaWG распознаются автоматически. Нужен плагин VPN 0.4.0 или новее. Один Peer, адрес DNS внутри туннеля, до 32 КиБ. В файле есть закрытый ключ.</small>
        {#if wgError}<p class="err" role="alert">{wgError}</p>{/if}
      </div>
      <button type="button" class="btn primary" disabled={!wgFile || saving} onclick={importProfile}>{vpn.set ? "Заменить профиль" : "Подключить"}</button>
    {:else}
      <div class="f">
        <label for="vless">Ссылка VPN или прокси</label>
        <textarea id="vless" class="code" rows="2" placeholder="vless://… · socks5://… · http://… · https://…" spellcheck="false" autocomplete="off" bind:value={vpnLink}></textarea>
      </div>
      <button type="button" class="btn primary save" id="vless-save" disabled={!vpnLink.trim()} onclick={action}>{vpn.set ? "Заменить ссылку" : "Сохранить ссылку"}</button>
    {/if}
    <h3>Проверка связи</h3>
    <div class="row">
      <button type="button" class="btn" data-net
        onclick={(event) => connNetTest(event.currentTarget, (result) => { network = result; })}>Проверить связь</button>
    </div>
    {#if network && !network.pending}<small class="note">Показано время запроса к сервису, включая установку соединения.</small>{/if}
    <div class="netres" id="net-res">
      {#if network?.pending}
        <div class="nr"><span class="spin"></span>Проверяю…</div>
      {:else if network}
        {#each Object.entries(network.results) as [name, result] (name)}
          <div class={["nr", result.ok ? "ok" : "bad"]}><b>{NET_NAMES[name] || name}</b>{result.ok ? `работает · ${result.ms} мс` : result.error || "нет связи"}</div>
        {/each}
      {/if}
    </div>
    <h3>Через VPN</h3>
    <small class="note">Выключенные сервисы подключаются напрямую.</small>
    <div class="vpn-list">
      {#each VPN_NAMES as [serviceId, label] (serviceId)}
        <VpnSwitch id={serviceId} {label} state={snapshot} {action} describe={false} />
      {/each}
    </div>
  {:else}
    <AccountSettings {id} state={snapshot} {action} {keydown} {refresh} />
  {/if}
</div>

{#snippet drop(buttonId, label, onclick = action)}
  <div class="row cn-foot">
    <span class="spacer"></span>
    <button type="button" class="btn ghost danger" id={buttonId} {onclick}>{label}</button>
  </div>
{/snippet}

{#if service.keyField && service.on}
  <div class="row cn-foot"><span class="spacer"></span>
    <button type="button" class="btn ghost danger" data-clear={id} onclick={action}>{multipleKeys ? "Убрать все ключи" : "Убрать ключ"}</button>
  </div>
{:else if id === "homeassistant" && service.on}
  {@render drop("ha-disconnect", "Отключить", (event) => homeAssistant.disconnect(event))}
{:else if id === "vpn" && vpn.set}
  {@render drop("vless-clear", "Убрать VPN")}
{:else if id !== "chatgpt" && logout && (id === "youtube" ? snapshot.youtube?.account?.signed_in : snapshot[id]?.signed_in)}
  {@render drop(logout, "Выйти")}
{:else if id === "youtube" && snapshot.youtube?.set}
  {@render drop("yt-clear", "Убрать куки")}
{:else if id === "yandex-music" && (snapshot.yandex_music?.configured || snapshot.yandex_music?.accounts?.length > 0)}
  {@render drop("ym-clear", snapshot.yandex_music?.accounts?.length > 1 ? "Выйти из всех" : "Выйти")}
{/if}

<style>
  .vpn-choices { display: flex; flex-wrap: wrap; gap: 5px; margin-block: 14px; }
  .vpn-choices .btn { flex: 1 1 auto; padding: 8px; font-size: 13px; }
  .vpn-choices .btn[aria-pressed="true"] { border-color: var(--accent, currentColor); background: color-mix(in srgb, var(--accent, currentColor) 14%, transparent); }
  #wg-file { width: 100%; max-width: 100%; min-width: 0; padding: 10px; height: auto; }
  .vpn { overflow-wrap: anywhere; }
</style>
