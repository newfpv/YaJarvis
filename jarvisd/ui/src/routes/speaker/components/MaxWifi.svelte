<script>
  import { onMount } from "svelte";
  import { api, toast } from "#helpers/core.js";

  let status = $state(null);
  let saved = $state([]);
  let nearby = $state([]);
  let scanned = $state(false);
  let ssid = $state("");
  let password = $state("");
  let hidden = $state(false);
  let busy = $state(false);
  let error = $state("");

  async function refresh() {
    const reply = await api("GET", "/api/wifi");
    status = reply.status;
    saved = reply.networks ?? [];
    if (reply.error) throw new Error(reply.error);
  }

  async function run(operation) {
    if (busy) return;
    busy = true;
    error = "";
    try {
      await operation();
    } catch (failure) {
      error = failure.message;
    } finally {
      busy = false;
    }
  }

  async function connect(profile) {
    const reply = await api("POST", "/api/wifi/connect", profile);
    password = "";
    await refresh();
    toast(reply.ip ? `Wi-Fi подключён · ${reply.ip}` : reply.message);
  }

  onMount(() => { void run(refresh); });
</script>

{#if status}
  <p class="note" aria-live="polite">
    {status.connected ? `Подключено к ${status.ssid} · ${status.ip}` : "Wi-Fi не подключён"}
  </p>
{/if}

<button type="button" class="btn" disabled={busy}
  onclick={() => run(async () => {
    nearby = (await api("POST", "/api/wifi/scan")).networks;
    scanned = true;
  })}>
  Найти сети
</button>
{#if scanned && !nearby.length && !busy}<p class="note">Сети не найдены. Можно ввести имя сети вручную.</p>{/if}
{#if saved.length}
  <div class="row">
    {#each saved as network (network.id)}
      <button type="button" class="btn" disabled={busy || (network.current && status?.connected)}
        onclick={() => run(() => connect({ ssid: network.ssid, id: network.id }))}>
        {network.current && status?.connected ? "Подключено" : "Подключить сохранённую"} · {network.ssid}
      </button>
    {/each}
  </div>
{/if}
<form class="f" onsubmit={(event) => {
  event.preventDefault();
  void run(() => connect({ ssid, psk: password, hidden }));
}}>
  <label for="max-wifi-ssid">Имя сети</label>
  <input id="max-wifi-ssid" type="text" list="max-wifi-nearby" bind:value={ssid}
    disabled={busy} required maxlength="32" autocomplete="off" spellcheck="false">
  <datalist id="max-wifi-nearby">
    {#each nearby as network (network.ssid)}
      <option value={network.ssid}>{network.secured ? "С паролем" : "Открытая"} · {network.signal} дБм</option>
    {/each}
  </datalist>
  {#if nearby.length}
    <select aria-label="Найденные сети" disabled={busy}
      onchange={(event) => { ssid = event.currentTarget.value; password = ""; hidden = false; }}>
      <option value="">Выбрать найденную сеть</option>
      {#each nearby as network (network.ssid)}
        <option value={network.ssid}>{network.ssid}</option>
      {/each}
    </select>
  {/if}
  <label for="max-wifi-password">Пароль WPA/WPA2</label>
  <input id="max-wifi-password" type="password" maxlength="64" bind:value={password}
    disabled={busy} autocomplete="off">
  <label><input type="checkbox" bind:checked={hidden} disabled={busy}> Скрытая сеть</label>
  <button type="submit" class="btn primary" disabled={busy || !ssid}>Подключить</button>
</form>
{#if busy}<p class="note" role="status">Выполняется запрос к колонке…</p>{/if}
{#if error}<p role="alert">{error}</p>{/if}
