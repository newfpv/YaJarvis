<script>
  import SettingSelect from "#components/SettingSelect.svelte";
  import { ask } from "#helpers/ask.js";
  import { api, icon, toast } from "#helpers/core.js";
  import styles from "./VpnSubscriptions.module.css";

  let { state: snapshot, refresh, flat = false } = $props();

  let subs = $derived(snapshot.vpn_subscriptions || []);
  let hasActiveVpn = $derived(Boolean(snapshot.vless?.set));
  let url = $state("");
  let linkList = $state("");
  let manual = $state(false);
  let name = $state("");
  let sendHwid = $state(false);
  let adding = $state(false);
  let busySub = $state({});
  let selecting = $state("");
  let pingResults = $state({});
  let expanded = $state({});
  let filters = $state({});
  let sortLatency = $state({});
  let savingAutoSwitch = $state(false);

  async function setAutoSwitch(enabled) {
    savingAutoSwitch = true;
    try {
      await api("PUT", "/api/settings", { vpn_auto_switch: enabled });
      await refresh();
    } catch (error) {
      toast(error.message, true);
    } finally {
      savingAutoSwitch = false;
    }
  }

  function pingError(error) {
    if (error?.includes("certificate_application_verification_failed") && error?.includes("[reality_tls]")) {
      return "Узел не подтвердил ключ REALITY. Обновите список у провайдера или выберите сервер, который проходит проверку.";
    }
    return error || "нет связи";
  }

  function formatUpdated(ts) {
    if (!ts) return "";
    return new Date(ts * 1000).toLocaleString("ru-RU", {
      day: "2-digit",
      month: "2-digit",
      hour: "2-digit",
      minute: "2-digit",
    });
  }

  function isExpanded(sub) {
    const nodes = sub.nodes || [];
    const defaultOpen = subs.length <= 1 && nodes.length <= 12;
    return expanded[sub.id] ?? defaultOpen;
  }

  function toggleExpand(sub) {
    expanded = { ...expanded, [sub.id]: !isExpanded(sub) };
  }

  function visibleNodes(sub) {
    const query = (filters[sub.id] || "").trim().toLowerCase();
    const resMap = pingResults[sub.id] || {};
    let list = (sub.nodes || []).filter((n) => {
      if (!query) return true;
      return [n.name, n.host, n.network, n.security, n.sni]
        .filter(Boolean)
        .some((v) => String(v).toLowerCase().includes(query));
    });
    if (sortLatency[sub.id] && Object.keys(resMap).length > 0) {
      list = [...list].sort((a, b) => {
        if (!a.supported && b.supported) return 1;
        if (a.supported && !b.supported) return -1;
        const ra = resMap[a.id];
        const rb = resMap[b.id];
        const ma = ra?.ok ? ra.ms : Number.MAX_SAFE_INTEGER;
        const mb = rb?.ok ? rb.ms : Number.MAX_SAFE_INTEGER;
        if (ma !== mb) return ma - mb;
        return 0;
      });
    }
    return list;
  }

  async function addSubscription(event) {
    event.preventDefault();
    if (adding) return;
    const source = (manual ? linkList : url).trim();
    if (!source) {
      toast(manual ? "Вставьте ссылки VLESS или Hysteria2, по одной на строку" : "Вставьте URL подписки", true);
      return;
    }
    adding = true;
    try {
      const res = await api("POST", "/api/vpn/subscriptions", {
        ...(manual ? { links: source } : { url: source, send_hwid: sendHwid }),
        name: name.trim(),
      });
      const label = manual ? "Список добавлен" : "Подписка добавлена";
      url = "";
      linkList = "";
      name = "";
      sendHwid = false;
      const addedSub = res.subscription;
      const supported = (addedSub?.nodes || []).filter((n) => n.supported);
      if (addedSub?.id) {
        expanded = { ...expanded, [addedSub.id]: true };
      }
      const skipped = res.skipped_other > 0 ? ` (пропущено других протоколов: ${res.skipped_other})` : "";
      if (!hasActiveVpn && supported.length === 1) {
        const onlyNode = supported[0];
        try {
          await api("POST", `/api/vpn/subscriptions/${encodeURIComponent(addedSub.id)}/select`, {
            node_id: onlyNode.id,
          });
          toast(`${label} · выбран узел: ${onlyNode.name || onlyNode.host}${skipped}`);
          await refresh();
        } catch (selectErr) {
          toast(`${label} · выберите узел вручную (${selectErr.message})`, true);
          await refresh();
        }
      } else {
        toast(`${label} · узлов: ${addedSub?.count || 0}${skipped}`);
        await refresh();
        if (!hasActiveVpn && addedSub?.id && supported.length > 1) {
          void pingSub(addedSub);
        }
      }
    } catch (error) {
      toast(error.message, true);
    } finally {
      adding = false;
    }
  }

  async function refreshSub(sub, sendHwidOverride = null) {
    if (busySub[sub.id]) return;
    busySub = { ...busySub, [sub.id]: "refresh" };
    try {
      const body = sendHwidOverride === null ? {} : { send_hwid: sendHwidOverride };
      const res = await api("POST", `/api/vpn/subscriptions/${encodeURIComponent(sub.id)}/refresh`, body);
      const skipped = res.skipped_other > 0 ? ` (пропущено других: ${res.skipped_other})` : "";
      const verb = sendHwidOverride === null ? "Подписка обновлена" : `HWID ${sendHwidOverride ? "включён" : "выключен"}`;
      toast(`${verb} · узлов: ${res.subscription?.count || 0}${skipped}`);
      await refresh();
    } catch (error) {
      toast(error.message, true);
      await refresh();
    } finally {
      busySub = { ...busySub, [sub.id]: "" };
    }
  }

  async function pingSub(sub) {
    if (busySub[sub.id]) return;
    busySub = { ...busySub, [sub.id]: "ping" };
    expanded = { ...expanded, [sub.id]: true };
    try {
      const res = await api("POST", `/api/vpn/subscriptions/${encodeURIComponent(sub.id)}/ping`, {});
      const results = res.results || {};
      pingResults = { ...pingResults, [sub.id]: results };
      const entries = Object.values(results);
      const okCount = entries.filter((x) => x.ok).length;
      toast(`Проверка завершена: доступно ${okCount} из ${entries.length}`);
    } catch (error) {
      toast(error.message, true);
    } finally {
      busySub = { ...busySub, [sub.id]: "" };
    }
  }

  async function setFingerprint(sub, event) {
    const select = event.currentTarget;
    const fingerprint = select.value;
    select.value = sub.fingerprint || "original";
    if (busySub[sub.id]) return;
    busySub = { ...busySub, [sub.id]: "fingerprint" };
    try {
      await api("POST", `/api/vpn/subscriptions/${encodeURIComponent(sub.id)}/fingerprint`, { fingerprint });
      pingResults = { ...pingResults, [sub.id]: {} };
      await refresh();
    } catch (error) {
      toast(error.message, true);
    } finally {
      busySub = { ...busySub, [sub.id]: "" };
    }
  }

  async function removeSub(sub) {
    if (busySub[sub.id] || !await ask(`Удалить «${sub.name}»?`)) return;
    busySub = { ...busySub, [sub.id]: "delete" };
    try {
      await api("DELETE", `/api/vpn/subscriptions/${encodeURIComponent(sub.id)}`);
      const nextPing = { ...pingResults };
      delete nextPing[sub.id];
      pingResults = nextPing;
      toast(sub.manual ? "Список удалён" : "Подписка удалена");
      await refresh();
    } catch (error) {
      toast(error.message, true);
    } finally {
      busySub = { ...busySub, [sub.id]: "" };
    }
  }

  async function selectNode(sub, node) {
    if (selecting || !node.supported) return;
    selecting = `${sub.id}:${node.id}`;
    try {
      await api("POST", `/api/vpn/subscriptions/${encodeURIComponent(sub.id)}/select`, {
        node_id: node.id,
      });
      toast(`Выбран узел: ${node.name || node.host}`);
      await refresh();
    } catch (error) {
      toast(error.message, true);
    } finally {
      selecting = "";
    }
  }
</script>

<div class={[styles.wrap, flat && styles.flat]}>
  {#if !flat}
    <div class={styles.head}>
      <h3>Серверы VPN</h3>
      {#if subs.length > 0}
        <small class="muted">Подписок: {subs.length}</small>
      {/if}
    </div>
  {/if}

  <form class={styles.addForm} onsubmit={addSubscription}>
    <div class={styles.opt}><span>Добавить</span>
      <div class="seg" role="tablist" aria-label="Способ добавления серверов">
        <button type="button" role="tab" aria-selected={!manual} class:on={!manual} disabled={adding} onclick={() => (manual = false)}>
          Подписка
        </button>
        <button type="button" role="tab" aria-selected={manual} class:on={manual} disabled={adding} onclick={() => (manual = true)}>
          Ссылки
        </button>
      </div>
    </div>
    <div class={styles.addRow}>
      {#if manual}
        <textarea bind:value={linkList} rows="3" maxlength="16384" placeholder="По одной ссылке VLESS или Hysteria2 на строку"
          autocomplete="off" spellcheck="false" aria-label="Ссылки VPN" disabled={adding}></textarea>
      {:else}<input
        type="text"
        bind:value={url}
        placeholder="https://example.com/sub/…"
        autocomplete="off"
        autocapitalize="off"
        spellcheck="false"
        aria-label="URL подписки VPN"
        disabled={adding}
      />{/if}
      <input
        type="text"
        bind:value={name}
        maxlength="80"
        placeholder="Название (необязательно)"
        autocomplete="off"
        aria-label="Название списка или подписки"
        disabled={adding}
      />
      <button type="submit" class="btn sm primary" disabled={adding}>
        {#if adding}<span class="spin"></span>Добавляю…{:else}{@html icon("plus")}{manual ? "Добавить список" : "Добавить подписку"}{/if}
      </button>
    </div>
    {#if !manual}
      <div class={styles.opt}><span>Отправлять HWID устройства</span>
        <SettingSelect label="Отправлять HWID устройства" value={sendHwid} disabled={adding} onchange={(next) => sendHwid = next} />
      </div>
    {/if}
  </form>

  {#if subs.length > 0}
    <div class={styles.opt}>
      <span>Переключаться на резервный сервер<small>При обрыве Джарвис проверит другие серверы из той же группы.</small></span>
      <SettingSelect label="Переключаться на резервный сервер" value={Boolean(snapshot.vpn_auto_switch)} disabled={savingAutoSwitch} onchange={setAutoSwitch} />
    </div>
    {#if !hasActiveVpn}
      <div class={styles.pickAlert} role="alert">
        <b>Сервер VPN ещё не выбран</b>
        <span>Подписка добавлена, но без выбора сервера колонка ходит в интернет напрямую. Нажмите «Выбрать» напротив нужного сервера ниже.</span>
      </div>
    {/if}
    <div class={styles.list}>
      {#each subs as sub (sub.id)}
        {@const open = isExpanded(sub)}
        {@const nodes = sub.nodes || []}
        {@const resMap = pingResults[sub.id] || {}}
        {@const hasPings = Object.keys(resMap).length > 0}
        {@const filtered = visibleNodes(sub)}
        {@const busy = busySub[sub.id] || ""}
        <div class={styles.sub}>
          <div class={styles.subHead}>
            <div class={styles.subInfo}>
              <div class={styles.subTitle}>
                <b>{sub.name}</b>
                <span class={styles.pill}>{sub.supported ?? nodes.length} / {sub.count ?? nodes.length}</span>
              </div>
              <small class={styles.subMeta}>
                {#if sub.manual}Свои ссылки{:else}{sub.url_masked}{#if sub.updated_at} · обновлено {formatUpdated(sub.updated_at)}{/if}{/if}
              </small>
            </div>
            <div class={styles.subActions}>
              {#if !sub.manual}
                <button type="button" class="btn sm" disabled={Boolean(busy)} onclick={() => refreshSub(sub)}>
                  {#if busy === "refresh"}<span class="spin"></span>{:else}{@html icon("refresh")}{/if}Обновить
                </button>
              {/if}
              <button type="button" class="btn sm" disabled={Boolean(busy) || !nodes.length} onclick={() => pingSub(sub)}>
                {#if busy === "ping"}<span class="spin"></span>Проверяю…{:else}Проверить узлы{/if}
              </button>
              <button type="button" class="btn sm ghost danger" disabled={Boolean(busy)} onclick={() => removeSub(sub)} aria-label={`Удалить ${sub.name}`}>
                {@html icon("trash")}
              </button>
            </div>
          </div>

          {#if sub.error}<p class="err">{sub.error}</p>{/if}

          <div class={styles.subFoot}>
            <button type="button" class={["btn sm ghost", styles.toggleBtn]} onclick={() => toggleExpand(sub)}>
              {open ? `Скрыть узлы (${nodes.length})` : `Показать узлы (${nodes.length})`}
            </button>
            {#if !sub.manual}<span class={styles.hwidToggle}>Отправлять HWID
              <SettingSelect label="Отправлять HWID" value={Boolean(sub.send_hwid)} disabled={Boolean(busy)} onchange={(next) => refreshSub(sub, next)} />
            </span>{/if}
            <label class={styles.hwidToggle}>
              <span>Профиль TLS</span>
              <select value={sub.fingerprint || "original"} disabled={Boolean(busy)}
                onchange={(event) => setFingerprint(sub, event)}>
                <option value="original">Из подписки</option>
                <option value="chrome">Chrome</option>
                <option value="firefox">Firefox</option>
              </select>
            </label>
          </div>

          {#if open}
            {#if nodes.length > 8 || hasPings}
              <div class={styles.toolbar}>
                {#if nodes.length > 8}
                  <input
                    type="text"
                    class={styles.search}
                    placeholder="Поиск узла по имени, хосту, SNI…"
                    value={filters[sub.id] || ""}
                    oninput={(event) => {
                      filters = { ...filters, [sub.id]: event.currentTarget.value };
                    }}
                  />
                {/if}
                {#if hasPings}
                  <button
                    type="button"
                    class="btn sm"
                    class:primary={Boolean(sortLatency[sub.id])}
                    onclick={() => {
                      sortLatency = { ...sortLatency, [sub.id]: !sortLatency[sub.id] };
                    }}
                  >
                    По задержке
                  </button>
                {/if}
              </div>
            {/if}

            <div class={styles.nodes}>
              {#each filtered as node (node.id)}
                {@const ping = resMap[node.id]}
                {@const busySelect = selecting === `${sub.id}:${node.id}`}
                <div class={[styles.node, { [styles.active]: node.active, [styles.disabled]: !node.supported }]}>
                  <div class={styles.nodeInfo}>
                    <div class={styles.nodeTitle}>
                      <b>{node.name || node.host}</b>
                      {#if node.active}
                        <span class={[styles.pill, styles.acc]}>активен</span>
                      {/if}
                      {#if !node.supported}
                        <span class={[styles.pill, styles.warn]}>не поддерживается</span>
                      {/if}
                      {#if ping}
                        {#if ping.ok}
                          <span class={[styles.pill, styles.ok]}>{ping.ms} мс · {(ping.mode || "tcp").toUpperCase()}</span>
                        {:else}
                          <span class={[styles.pill, styles.bad]} title={ping.error}>{pingError(ping.error)}</span>
                        {/if}
                      {/if}
                    </div>
                    <small class={styles.nodeMeta}>
                      {#if node.network === "balancer"}
                        Автовыбор · {node.host}
                      {:else}
                        {node.host}:{node.port} · {node.network || "tcp"} + {node.security || "none"}{#if node.sni} · {node.sni}{/if}
                      {/if}
                    </small>
                    {#if !node.supported && node.error}
                      <span class={styles.nodeErr}>{node.error}</span>
                    {/if}
                  </div>
                  <div class={styles.nodeRight}>
                    <button
                      type="button"
                      class={["btn sm", { primary: !node.active }]}
                      disabled={!node.supported || node.active || Boolean(selecting)}
                      onclick={() => selectNode(sub, node)}
                    >
                      {#if busySelect}<span class="spin"></span>{:else if node.active}Выбран{:else}Выбрать{/if}
                    </button>
                  </div>
                </div>
              {:else}
                <p class="note">Подходящих узлов нет.</p>
              {/each}
            </div>
          {/if}
        </div>
      {/each}
    </div>
  {/if}
</div>
