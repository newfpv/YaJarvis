<script module>
  import { api } from "#helpers/core.js";
  import { pullDown } from "#helpers/pullDown.js";

  let shared = null;
  let lastFetch = 0;
  let inflight = null;
  let revision = 0;
  const listeners = new Set();

  function publish(next) {
    shared = next;
    for (const fn of listeners) fn(shared);
  }

  export async function refreshOutputs(force = false) {
    const now = Date.now();
    if (!force && now - lastFetch < 3500) return shared;
    if (inflight && !force) return inflight;
    const request = ++revision;
    lastFetch = now;
    inflight = api("GET", "/api/audio-bridge/outputs")
      .then((res) => {
        if (request === revision && res && typeof res === "object") publish(res);
        return shared;
      })
      .catch(() => shared)
      .finally(() => {
        if (request === revision) inflight = null;
      });
    return inflight;
  }

  export function setSharedOutputs(next) {
    if (next && typeof next === "object") {
      revision++;
      inflight = null;
      lastFetch = Date.now();
      publish(next);
    }
  }

  export function subscribeOutputs(fn) {
    fn(shared);
    listeners.add(fn);
    return () => listeners.delete(fn);
  }
</script>

<script>
  import { onMount } from "svelte";
  import { toast } from "#helpers/core.js";
  import { subscribeMusic } from "#state/player.js";

  let { compact = false } = $props();
  let data = $state.raw(shared);
  let open = $state(false);
  let busyId = $state("");
  let stereoView = $state(false);
  let btView = $state(false);
  let btState = $state.raw(null);
  let btLoading = $state(false);
  let btScanning = $state(false);
  let btConnectingMac = $state("");
  let btPendingMac = $state("");
  let btModeSwitching = $state(false);
  let btScanHint = $state("");
  let btRevision = 0;
  let btWriting = $state(false);
  let drag = $state.raw(null);
  let selectedPartnerId = $state("");
  let checkingAudio = $state(false);
  let ghost = null;
  let dragFrame = 0;
  let dragX = 0;
  let dragY = 0;

  const MODEL_LABELS = {
    mini1: "Станция Мини",
    mini2: "Станция Мини 2",
    mini3: "Станция Мини 3",
    mini3pro: "Станция Мини 3 Про",
    lite: "Станция Лайт",
    lite2: "Станция Лайт 2",
    midi: "Станция Миди",
    station1: "Станция 1",
    station2: "Станция 2",
    station3: "Станция 3",
    max: "Станция Макс",
    street: "Станция Стрит",
    fiero: "Fiero Hi",
    hub: "Умный хаб",
    jbl: "JBL Link",
  };

  function virtualIconKey(raw) {
    const v = String(raw || "").trim().toLowerCase();
    if (["phone", "телефон", "смартфон", "smartphone"].includes(v)) return "phone";
    if (["laptop", "ноутбук"].includes(v)) return "laptop";
    if (["tablet", "планшет"].includes(v)) return "tablet";
    if (["headphones", "наушники"].includes(v)) return "headphones";
    if (["tv", "телевизор", "тв"].includes(v)) return "tv";
    if (["speaker", "колонка"].includes(v)) return "speaker";
    return "pc";
  }

  function speakerModelHint(item) {
    if (!item || item.group === "virtual" || item.group === "bluetooth") return "";
    const m = String(item.model || "").trim().toLowerCase();
    return MODEL_LABELS[m] || "";
  }

  let outputs = $derived(Array.isArray(data?.outputs) ? data.outputs : []);
  let physicalOutputs = $derived(outputs.filter((o) => o.group !== "virtual" && o.group !== "bluetooth"));
  let virtualOutputs = $derived(outputs.filter((o) => o.group === "virtual" && o.online));
  let bluetoothOutputs = $derived(outputs.filter((o) => o.group === "bluetooth"));
  let activeBluetooth = $derived(bluetoothOutputs.some((o) => o.online && o.active));
  let btSourceMode = $derived(data?.bt_mode === "source");
  let physicalPeers = $derived(physicalOutputs.filter((o) => o.kind === "house"));
  let onlinePeers = $derived(physicalPeers.filter((o) => o.online));
  let activePhysicalStation = $derived(physicalOutputs.some((o) => o.kind === "station" && o.active));
  let activePhysicalPeers = $derived(physicalPeers.filter((o) => o.online && o.active));
  let showGroupHeaders = $derived(
    [physicalOutputs.length > 0, virtualOutputs.length > 0, bluetoothOutputs.length > 0].filter(Boolean).length >= 2
  );
  let visible = $derived(Boolean(data?.available && ((data?.online_count || 0) >= 2 || bluetoothOutputs.length > 0 || btSourceMode)));
  let btMode = $derived(btState?.mode === "source" ? "source" : "sink");
  let btDevices = $derived(Array.isArray(btState?.devices) ? btState.devices : []);
  let btSavedMacs = $derived(new Set((btState?.saved || []).map((d) => String(d.mac || "").toUpperCase())));
  let btSavedDevices = $derived(btDevices.filter((d) => btSavedMacs.has(d.mac) || d.connected || d.paired));
  let btNearbyDevices = $derived(btDevices.filter((d) => !btSavedMacs.has(d.mac) && !d.connected && !d.paired));
  let btActiveDevice = $derived(btDevices.find((d) => d.connected && d.mac === btState?.active_mac && btState?.active_profile));
  let btMusicReady = $derived(Boolean(btState?.active_profile?.includes("A2DP")));
  let btAnyScanning = $derived(btScanning || Boolean(btState?.scanning));
  let btActiveConnectingMac = $derived(btConnectingMac || String(btState?.connecting_mac || "").toUpperCase());
  let btConnecting = $derived(Boolean(btActiveConnectingMac));
  let btConnectLocked = $derived(btWriting || btAnyScanning || btConnecting || isFollower || Boolean(busyId));
  let presetCount = $derived((canAll ? 1 : 0) + (canStereo ? 1 : 0) + 1);
  let activeLabel = $derived(data?.active_label || data?.local_name || "Колонка");
  let localName = $derived(data?.local_name || "Колонка");
  let canAll = $derived((data?.online_count || 0) >= 2);
  let isFollower = $derived(Boolean(data?.is_follower));
  let leadName = $derived(data?.lead_name || "Ведущая колонка");
  let stereoSide = $derived(data?.stereo_side || "off");
  let activePartnerId = $derived(data?.stereo_partner_id || "");
  let stereoActive = $derived(stereoSide === "left" || stereoSide === "right");
  let stereoPartnerItem = $derived(
    stereoActive && activePartnerId
      ? physicalPeers.find((p) => p.house_id === activePartnerId) || null
      : null
  );
  let otherPhysicalOutputs = $derived(
    stereoPartnerItem
      ? physicalOutputs.filter((o) => o.kind !== "station" && o.house_id !== stereoPartnerItem.house_id)
      : physicalOutputs
  );
  let canMergeSelectedPair = $derived(
    !isFollower && !stereoActive && activePhysicalStation && activePhysicalPeers.length === 1
  );
  let mergeTargetPeer = $derived(canMergeSelectedPair ? activePhysicalPeers[0] : null);
  let syncVolume = $derived(Boolean(data?.sync_volume));
  let canStereo = $derived(Boolean(data?.can_stereo ?? (!isFollower && onlinePeers.length > 0)));
  let partnerId = $derived(
    onlinePeers.some((p) => p.house_id === selectedPartnerId)
      ? selectedPartnerId
      : activePartnerId && onlinePeers.some((p) => p.house_id === activePartnerId)
        ? activePartnerId
        : onlinePeers[0]?.house_id || ""
  );
  let partnerName = $derived(onlinePeers.find((p) => p.house_id === partnerId)?.label || "Вторая колонка");

  $effect(() => {
    if (!visible && open) {
      open = false;
      stereoView = false;
      btView = false;
    }
  });
  $effect(() => {
    if (!open && drag) cancelDrag();
  });
  $effect(() => {
    if (!canStereo && stereoView) stereoView = false;
  });

  onMount(() => {
    const unsub = subscribeOutputs((next) => { data = next; });
    const unsubMusic = subscribeMusic(() => { void refreshOutputs(false); });
    void refreshOutputs(true);
    return () => {
      cancelDrag();
      unsub();
      unsubMusic();
    };
  });

  function portal(node) {
    document.body.appendChild(node);
    return {
      destroy() {
        node.remove();
      },
    };
  }

  $effect(() => {
    if (!open) return;
    const needPoll =
      (Boolean(btState?.scanning) && !btScanning) ||
      (Boolean(btState?.connecting_mac) && !btConnectingMac);
    if (!needPoll) return;
    const timer = setTimeout(() => { void loadBt(true); }, 1500);
    return () => clearTimeout(timer);
  });

  function openSheet() {
    open = true;
    void refreshOutputs(true);
    if (btSourceMode || bluetoothOutputs.length > 0) {
      void loadBt(true);
    }
  }

  function closeSheet() {
    if (busyId || checkingAudio) return;
    cancelDrag();
    open = false;
    stereoView = false;
    btView = false;
  }

  async function loadBt(silent = false) {
    if (btWriting && !silent) return;
    const request = ++btRevision;
    btLoading = !silent;
    const wasBusy = Boolean(btState?.scanning || btState?.connecting_mac);
    try {
      const st = await api("GET", "/api/bluetooth");
      if (request === btRevision && st && typeof st === "object") {
        btState = st;
        if (wasBusy && !st.scanning && !st.connecting_mac) {
          void refreshOutputs(true);
        }
      }
    } catch {
      if (!silent) toast("Не удалось загрузить состояние Bluetooth", true);
    } finally {
      if (request === btRevision) btLoading = false;
    }
  }

  function openBtTab() {
    if (btView) {
      btView = false;
      return;
    }
    stereoView = false;
    btView = true;
    void loadBt();
  }

  async function btAct(action, extra = {}) {
    if (btConnectLocked) return;
    const mac = String(extra?.mac || "").toUpperCase();
    if (action === "connect") {
      if (btConnectLocked) return;
      btConnectingMac = mac;
    } else if (action === "mode") {
      if (btModeSwitching) return;
      btModeSwitching = true;
    } else if (action === "disconnect" || action === "forget" || action === "device_auto") {
      if (mac && btPendingMac === mac) return;
      btPendingMac = mac;
    }
    btRevision++;
    btLoading = false;
    btWriting = true;
    try {
      const reply = await api("POST", "/api/bluetooth", { action, ...extra });
      btScanHint = "";
      if (reply?.status && typeof reply.status === "object") btState = reply.status;
      await refreshOutputs(true);
      toast(reply?.message || "Готово");
    } catch (err) {
      toast(err?.message || "Ошибка Bluetooth", true);
      await loadBt(true);
      await refreshOutputs(true);
    } finally {
      btWriting = false;
      if (action === "connect") btConnectingMac = "";
      else if (action === "mode") btModeSwitching = false;
      else if (action === "disconnect" || action === "forget" || action === "device_auto") {
        if (btPendingMac === mac) btPendingMac = "";
      }
    }
  }

  async function btScan() {
    if (btConnectLocked) return;
    btRevision++;
    btLoading = false;
    btScanning = true;
    btScanHint = "";
    try {
      const reply = await api("POST", "/api/bluetooth", { action: "scan" });
      if (reply?.status && typeof reply.status === "object") btState = reply.status;
      if (reply?.nearby_count === 0) {
        btScanHint = reply?.message || "Новых устройств рядом не найдено.";
      }
      toast(reply?.message || "Поиск завершён");
    } catch (err) {
      toast(err?.message || "Не удалось выполнить поиск Bluetooth", true);
    } finally {
      btScanning = false;
    }
  }

  function connectSavedFromMain(item) {
    if (!item?.bt_mac || isFollower || btConnectLocked || busyId) return;
    void btAct("connect", { mac: item.bt_mac, name: item.label });
  }

  function onKeydown(event) {
    if (drag && event.key === "Escape") {
      event.preventDefault();
      cancelDrag();
      return;
    }
    if (open && event.key === "Escape") {
      event.preventDefault();
      closeSheet();
    }
  }

  async function sendPayload(payload, busyKey) {
    if (busyId) return;
    busyId = busyKey;
    try {
      const next = await api("POST", "/api/audio-bridge/output", payload);
      setSharedOutputs(next);
    } catch (err) {
      toast(err?.message || "Не удалось переключить устройство", true);
      await refreshOutputs(true);
    } finally {
      busyId = "";
    }
  }

  async function toggleItem(item) {
    if (!item?.online || isFollower || busyId || btWriting || btConnecting) return;
    await sendPayload({ toggle: item.id }, item.id);
  }

  async function setStereo(side, targetId = partnerId) {
    if (busyId || checkingAudio) return;
    if (side !== "off" && !targetId) {
      toast("Выберите вторую колонку для стереопары", true);
      return;
    }
    await sendPayload({ stereo: { partner_id: side === "off" ? "" : targetId, side } }, "__stereo_" + side);
  }

  async function mergeSelectedPair() {
    if (!mergeTargetPeer || busyId || checkingAudio) return;
    selectedPartnerId = mergeTargetPeer.house_id;
    await setStereo("left", mergeTargetPeer.house_id);
  }

  async function swapStereoSides() {
    if (!stereoPartnerItem || busyId || checkingAudio) return;
    const nextSide = stereoSide === "left" ? "right" : "left";
    await setStereo(nextSide, stereoPartnerItem.house_id);
  }

  async function toggleSyncVolume() {
    if (busyId || checkingAudio) return;
    await sendPayload({ sync_volume: !syncVolume }, "__sync_vol");
  }

  function listForGroup(group) {
    if (group === "virtual") return virtualOutputs;
    if (group === "bluetooth") return bluetoothOutputs;
    return otherPhysicalOutputs;
  }

  async function moveOutputTo(group, fromIdx, toIdx) {
    if (busyId || checkingAudio || fromIdx === toIdx) return;
    const physList = [...otherPhysicalOutputs];
    const virtList = [...virtualOutputs];
    const btList = [...bluetoothOutputs];
    const list = group === "virtual" ? virtList : group === "bluetooth" ? btList : physList;
    if (fromIdx < 0 || fromIdx >= list.length || toIdx < 0 || toIdx >= list.length) return;
    const moved = list.splice(fromIdx, 1)[0];
    list.splice(toIdx, 0, moved);
    const stereoHead = stereoPartnerItem ? ["station", `house:${stereoPartnerItem.house_id}`] : [];
    const order = [
      ...stereoHead,
      ...physList.map((o) => o.id),
      ...virtList.map((o) => o.id),
      ...btList.map((o) => o.id),
    ];
    const byId = new Map(outputs.map((o) => [o.id, o]));
    const nextOutputs = order.map((id) => byId.get(id)).filter(Boolean);
    for (const o of outputs) {
      if (!nextOutputs.includes(o)) nextOutputs.push(o);
    }
    if (data) setSharedOutputs({ ...data, output_order: order, outputs: nextOutputs });
    await sendPayload({ order }, "__order");
  }

  function beginDrag(event, group, index) {
    if (busyId || checkingAudio || !event.isPrimary || event.button !== 0 || drag) return;
    const listItems = listForGroup(group);
    if (listItems.length < 2) return;
    const grip = event.currentTarget;
    const row = grip.closest(".op-row-wrap");
    const list = row?.parentElement;
    if (!row || !list) return;
    const box = row.getBoundingClientRect();
    const scroll = list.closest(".op-sheet") || document.scrollingElement;
    grip.setPointerCapture(event.pointerId);
    ghost = row.cloneNode(true);
    ghost.inert = true;
    ghost.setAttribute("aria-hidden", "true");
    ghost.classList.add("op-row-floating");
    ghost.style.width = box.width + "px";
    ghost.style.transformOrigin = (event.clientX - box.left) + "px " + (event.clientY - box.top) + "px";
    document.body.append(ghost);
    const step = box.height;
    list.style.setProperty("--op-step", step + "px");
    drag = {
      pointer: event.pointerId,
      group,
      index,
      to: index,
      count: listItems.length,
      grip,
      list,
      scroll,
      step,
      height: box.height,
      startY: event.clientY,
      dx: event.clientX - box.left,
      dy: event.clientY - box.top,
    };
    dragOver(event);
  }

  function dragOver(event) {
    if (drag?.pointer !== event.pointerId) return;
    dragX = event.clientX;
    dragY = event.clientY;
    if (ghost) {
      ghost.style.transform = `translate3d(${dragX - drag.dx}px,${dragY - drag.dy}px,0) scale(.97)`;
    }
    updateDragTarget();
  }

  function updateDragTarget() {
    cancelAnimationFrame(dragFrame);
    if (!drag) return;
    const { scroll, list, grip, step, height, dy, startY, count } = drag;
    if (!grip.isConnected) return cancelDrag();
    const sbox = scroll.getBoundingClientRect();
    const top = Math.max(sbox.top, 0);
    const bottom = Math.min(sbox.bottom, innerHeight);
    const speed = Math.abs(dragY - startY) < 4
      ? 0
      : Math.min(10, Math.max(0, (dragY - bottom + 40) / 3)) -
        Math.min(10, Math.max(0, (top + 40 - dragY) / 3));
    if (speed && dragX >= sbox.left && dragX <= sbox.right) {
      const before = scroll.scrollTop;
      scroll.scrollTop += speed;
      if (before !== scroll.scrollTop) dragFrame = requestAnimationFrame(updateDragTarget);
    }
    const center = dragY - dy + height / 2;
    const offset = center - list.getBoundingClientRect().top - height / 2;
    const to = Math.max(0, Math.min(count - 1, Math.round(offset / step)));
    if (to !== drag.to) drag = { ...drag, to };
  }

  function cancelDrag() {
    if (!drag) return;
    const { grip, list, pointer } = drag;
    drag = null;
    cancelAnimationFrame(dragFrame);
    list.style.removeProperty("--op-step");
    ghost?.remove();
    ghost = null;
    if (grip.hasPointerCapture?.(pointer)) {
      grip.releasePointerCapture(pointer);
    }
  }

  function dropDrag(event) {
    if (drag?.pointer !== event.pointerId) return;
    dragOver(event);
    const { group, index, to } = drag;
    cancelDrag();
    void moveOutputTo(group, index, to);
  }

  function keyMoveOutput(event, group, index) {
    if (drag || busyId || checkingAudio) return;
    if (!["ArrowUp", "ArrowDown"].includes(event.key)) return;
    const listItems = listForGroup(group);
    const to = index + (event.key === "ArrowUp" ? -1 : 1);
    if (to < 0 || to >= listItems.length) return;
    event.preventDefault();
    const listEl = event.currentTarget.closest(".op-list");
    void moveOutputTo(group, index, to).then(() => {
      listEl?.children[to]?.querySelector(".op-grip")?.focus();
    });
  }

  async function checkChannels() {
    const id = activePartnerId || partnerId;
    if (!id || busyId || checkingAudio) return;
    checkingAudio = true;
    try {
      const res = await api("POST", "/api/speaker/house", { op: "check_audio", id });
      toast(res?.answer || "Проверка каналов выполнена");
    } catch (err) {
      toast(err?.message || "Не удалось проверить каналы", true);
    } finally {
      checkingAudio = false;
    }
  }
</script>

<svelte:window onkeydown={onKeydown} onblur={cancelDrag} />

{#snippet deviceIcon(item)}
  {#if item.kind === "station" || item.kind === "house"}
    {@const m = String(item.model || "").toLowerCase()}
    {#if m === "mini1" || m === "mini2" || m === "mini3" || m === "mini3pro"}
      <svg viewBox="0 0 24 24" fill="currentColor">
        <ellipse cx="12" cy="9.5" rx="8.2" ry="3.1" opacity="0.95"></ellipse>
        <path d="M3.8 9.5v5.1c0 1.85 3.67 3.35 8.2 3.35s8.2-1.5 8.2-3.35V9.5c-1.55 1.7-4.65 2.65-8.2 2.65s-6.65-.95-8.2-2.65z" opacity="0.72"></path>
        {#if m === "mini2" || m === "mini3" || m === "mini3pro"}
          <rect x="8.8" y="13.8" width="2.4" height="1.4" rx="0.5" fill="#141416" opacity="0.82"></rect>
          <rect x="12.8" y="13.8" width="2.4" height="1.4" rx="0.5" fill="#141416" opacity="0.82"></rect>
        {/if}
      </svg>
    {:else if m === "lite" || m === "lite2"}
      <svg viewBox="0 0 24 24" fill="currentColor">
        <ellipse cx="12" cy="10.2" rx="6.6" ry="2.8" opacity="0.95"></ellipse>
        <path d="M5.4 10.2v4.6c0 1.6 2.95 2.9 6.6 2.9s6.6-1.3 6.6-2.9v-4.6c-1.25 1.45-3.75 2.25-6.6 2.25s-5.35-.8-6.6-2.25z" opacity="0.72"></path>
        <circle cx="12" cy="10.2" r="1.15" fill="#141416" opacity="0.5"></circle>
      </svg>
    {:else if m === "station2" || m === "midi"}
      <svg viewBox="0 0 24 24" fill="currentColor">
        <path d="M6.8 4.2h10.4c.9 0 1.65.65 1.78 1.54l1.12 12.1c.12 1.28-.88 2.36-2.16 2.36H6.06c-1.28 0-2.28-1.08-2.16-2.36l1.12-12.1c.13-.89.88-1.54 1.78-1.54z" opacity="0.82"></path>
        <rect x="6.9" y="5.6" width="10.2" height="1.7" rx="0.85" fill="#141416" opacity="0.65"></rect>
        {#if m === "midi"}
          <rect x="9.3" y="10.4" width="2.2" height="1.6" rx="0.45" fill="#141416" opacity="0.78"></rect>
          <rect x="12.5" y="10.4" width="2.2" height="1.6" rx="0.45" fill="#141416" opacity="0.78"></rect>
        {/if}
      </svg>
    {:else if m === "station1" || m === "max"}
      <svg viewBox="0 0 24 24" fill="currentColor">
        <rect x="6.5" y="2.6" width="11" height="18.8" rx="3" opacity="0.82"></rect>
        <ellipse cx="12" cy="5.6" rx="3.4" ry="1.1" fill="#141416" opacity="0.62"></ellipse>
        {#if m === "max"}
          <rect x="9" y="10.3" width="6" height="2.1" rx="0.6" fill="#141416" opacity="0.72"></rect>
        {:else}
          <circle cx="12" cy="14" r="2.1" fill="#141416" opacity="0.35"></circle>
        {/if}
      </svg>
    {:else if m === "station3"}
      <svg viewBox="0 0 24 24" fill="currentColor">
        <ellipse cx="12" cy="6.8" rx="6.4" ry="2.2" opacity="0.95"></ellipse>
        <path d="M5.6 6.8C4.3 11.4 4.3 15.8 6 19.2c.6 1.2 2.9 2 6 2s5.4-.8 6-2c1.7-3.4 1.7-7.8.4-12.4-1.3 1.2-3.7 1.9-6.4 1.9s-5.1-.7-6.4-1.9z" opacity="0.76"></path>
        <rect x="8.8" y="12.2" width="6.4" height="2.2" rx="1.1" fill="#141416" opacity="0.62"></rect>
      </svg>
    {:else if m === "street"}
      <svg viewBox="0 0 24 24" fill="currentColor">
        <path d="M8.5 6.2V4.8a3.5 3.5 0 0 1 7 0v1.4" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round"></path>
        <rect x="5" y="6.2" width="14" height="14.2" rx="3.4" opacity="0.82"></rect>
        <circle cx="12" cy="13.4" r="3.4" fill="#141416" opacity="0.45"></circle>
        <circle cx="12" cy="13.4" r="1.4" opacity="0.9"></circle>
      </svg>
    {:else}
      <svg viewBox="0 0 24 24" fill="currentColor">
        <ellipse cx="12" cy="8.5" rx="8" ry="3.2" opacity="0.9"></ellipse>
        <path d="M4 8.5V15c0 1.9 3.6 3.5 8 3.5s8-1.6 8-3.5V8.5c-1.5 1.8-4.5 2.7-8 2.7s-6.5-.9-8-2.7z" opacity="0.72"></path>
      </svg>
    {/if}
  {:else if item.kind === "bluetooth"}
    {#if item.icon === "headphones"}
      <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round">
        <path d="M4 14v-2a8 8 0 0 1 16 0v2"></path>
        <rect x="3" y="13" width="4.2" height="7" rx="1.6"></rect>
        <rect x="16.8" y="13" width="4.2" height="7" rx="1.6"></rect>
      </svg>
    {:else}
      <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round">
        <rect x="5" y="2.5" width="14" height="19" rx="2.8"></rect>
        <circle cx="12" cy="14" r="3.6"></circle>
        <circle cx="12" cy="7" r="1"></circle>
      </svg>
    {/if}
  {:else}
    {@const vk = virtualIconKey(item.icon)}
    {#if vk === "phone"}
      <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round">
        <rect x="6.5" y="2.5" width="11" height="19" rx="2.5"></rect>
        <line x1="10.5" y1="18.3" x2="13.5" y2="18.3"></line>
      </svg>
    {:else if vk === "laptop"}
      <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round">
        <rect x="4" y="5" width="16" height="11" rx="2"></rect>
        <path d="M2 19h20"></path>
      </svg>
    {:else if vk === "tablet"}
      <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round">
        <rect x="4.5" y="3" width="15" height="18" rx="2.4"></rect>
        <line x1="11" y1="17.8" x2="13" y2="17.8"></line>
      </svg>
    {:else if vk === "headphones"}
      <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round">
        <path d="M4 14v-2a8 8 0 0 1 16 0v2"></path>
        <rect x="3" y="13" width="4.2" height="7" rx="1.6"></rect>
        <rect x="16.8" y="13" width="4.2" height="7" rx="1.6"></rect>
      </svg>
    {:else if vk === "tv"}
      <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round">
        <rect x="2.5" y="5" width="19" height="13" rx="2"></rect>
        <path d="M8 21h8M12 18v3"></path>
      </svg>
    {:else if vk === "speaker"}
      <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round">
        <rect x="5" y="2.5" width="14" height="19" rx="2.8"></rect>
        <circle cx="12" cy="14" r="3.6"></circle>
        <circle cx="12" cy="7" r="1"></circle>
      </svg>
    {:else}
      <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round">
        <rect x="3" y="4" width="18" height="12" rx="2.5"></rect>
        <path d="M8 20h8M12 16v4"></path>
      </svg>
    {/if}
  {/if}
{/snippet}

{#snippet deviceRow(item, group, idx, total)}
  {@const modelHint = speakerModelHint(item)}
  {@const isDraggingGroup = drag && drag.group === group}
  <div
    class="op-row-wrap"
    class:op-offline={!item.online}
    class:op-lifted={isDraggingGroup && drag.index === idx}
    class:op-move-up={isDraggingGroup && drag.index < idx && idx <= drag.to}
    class:op-move-down={isDraggingGroup && drag.to <= idx && idx < drag.index}>
    {#if total > 1}
      <button
        class="op-grip"
        type="button"
        aria-label={`Переместить «${item.label}»`}
        aria-keyshortcuts="ArrowUp ArrowDown"
        disabled={Boolean(busyId) || checkingAudio}
        onpointerdown={(e) => beginDrag(e, group, idx)}
        onpointermove={dragOver}
        onpointerup={dropDrag}
        onlostpointercapture={cancelDrag}
        onpointercancel={cancelDrag}
        onkeydown={(e) => keyMoveOutput(e, group, idx)}>
        <svg width="14" height="20" viewBox="0 0 16 22" fill="currentColor" aria-hidden="true">
          {#each [5, 11, 17] as y}<circle cx="5" cy={y} r="1.6" /><circle cx="11" cy={y} r="1.6" />{/each}
        </svg>
      </button>
    {/if}
    <button
      class="op-row"
      class:with-grip={total > 1}
      class:op-offline={!item.online}
      class:active={item.active}
      type="button"
      role="checkbox"
      aria-checked={Boolean(item.active)}
      disabled={!item.online || isFollower || Boolean(busyId) || btWriting || btConnecting}
      onclick={() => toggleItem(item)}>
      <span class="op-row-ic" aria-hidden="true" title={modelHint || undefined}>
        {@render deviceIcon(item)}
      </span>
      <span class="op-row-text">
        <span class="op-row-label-line">
          <span class="op-row-label">{item.label}</span>
          {#if item.kind === "bluetooth"}
            <span class="op-bt-badge" aria-label="Bluetooth">
              <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.4" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
                <path d="m7 7 10 10-5 5V2l5 5L7 17"></path>
              </svg>
            </span>
          {/if}
          {#if item.channel === "L" || item.channel === "R"}
            <span class="op-ch-badge" aria-label={item.channel === "L" ? "Левый канал" : "Правый канал"}>{item.channel}</span>
          {/if}
        </span>
        <span class="op-row-sub">
          {#if !item.online}
            не в сети
          {:else if modelHint}
            {modelHint}
          {:else if item.sub}
            {item.sub}
          {/if}
        </span>
      </span>
      <span class="op-checkbox" class:checked={item.active} aria-hidden="true">
        {#if item.active}
          <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="3" stroke-linecap="round" stroke-linejoin="round">
            <polyline points="20 6 9 17 4 12"></polyline>
          </svg>
        {/if}
      </span>
    </button>
  </div>
{/snippet}

{#if visible}
  {#if compact}
    <button class="op-pill" type="button" onclick={openSheet} aria-haspopup="dialog" aria-expanded={open}
      title="Выбрать колонки для вывода музыки">
      <svg class="op-ic" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
        {#if activeBluetooth}
          <path d="m7 7 10 10-5 5V2l5 5L7 17"></path>
        {:else}
          <path d="M2 16.1A5 5 0 0 1 5.9 20M2 12.05A9 9 0 0 1 9.95 20M2 8V6a2 2 0 0 1 2-2h16a2 2 0 0 1 2 2v12a2 2 0 0 1-2 2h-6"></path>
          <line x1="2" y1="20" x2="2.01" y2="20"></line>
        {/if}
      </svg>
      <span class="op-prefix">Куда играет:</span>
      <span class="op-name">{activeLabel}</span>
      <svg class="op-chev" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
        <polyline points="6 9 12 15 18 9"></polyline>
      </svg>
    </button>
  {:else}
    <button class="cbtn" type="button" onclick={openSheet} aria-haspopup="dialog" aria-expanded={open}
      data-tip="Выбрать колонки для вывода музыки" aria-label="Выбрать колонки для вывода музыки">
      <svg class="ic" viewBox="0 0 24 24" aria-hidden="true">
        {#if activeBluetooth}
          <path d="m7 7 10 10-5 5V2l5 5L7 17"></path>
        {:else}
          <path d="M2 16.1A5 5 0 0 1 5.9 20M2 12.05A9 9 0 0 1 9.95 20M2 8V6a2 2 0 0 1 2-2h16a2 2 0 0 1 2 2v12a2 2 0 0 1-2 2h-6"></path>
          <line x1="2" y1="20" x2="2.01" y2="20"></line>
        {/if}
      </svg>
      <span>{activeLabel}</span>
    </button>
  {/if}
{/if}

{#if open}
  <div class="op-backdrop" use:portal role="presentation" onclick={(e) => { if (e.target === e.currentTarget) closeSheet(); }}>
    <div class="op-sheet" role="dialog" aria-modal="true" aria-labelledby="op-sheet-title">
      <div class="op-top" use:pullDown={{ tab: ".op-handle", close: closeSheet }}>
        <div class="op-handle" aria-hidden="true"></div>
        <h3 class="op-title" id="op-sheet-title">Выберите устройство</h3>
      </div>

      <div class="op-presets" class:single={presetCount === 1} class:triple={presetCount === 3}>
        {#if canAll}
          <button
            class="op-preset"
            class:active={data?.all_active && !stereoView && !btView}
            type="button"
            disabled={isFollower || Boolean(busyId)}
            onclick={() => { stereoView = false; btView = false; void sendPayload({ target: "all" }, "__all"); }}>
            Все колонки
          </button>
        {/if}
        {#if canStereo}
          <button
            class="op-preset"
            class:active={(stereoActive || stereoView) && !btView}
            type="button"
            disabled={Boolean(busyId) || checkingAudio}
            onclick={() => { btView = false; stereoView = !stereoView; }}>
            {stereoActive ? "Стереопара · L/R" : "Стереопара"}
          </button>
        {/if}
        <button
          class="op-preset op-preset-bt"
          class:active={btView || activeBluetooth}
          type="button"
          disabled={Boolean(busyId) || checkingAudio || isFollower}
          onclick={openBtTab}>
          <svg class="op-preset-ic" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
            <path d="m7 7 10 10-5 5V2l5 5L7 17"></path>
          </svg>
          <span>Bluetooth</span>
        </button>
      </div>

      {#if isFollower}
        <div class="op-follower-banner">
          <span class="op-follower-text">Ведомая колонка в паре с «{leadName}»</span>
          <button
            class="op-follower-btn"
            type="button"
            disabled={Boolean(busyId)}
            onclick={() => sendPayload({ leave_follower: true }, "__leave")}>
            Отключиться от пары
          </button>
        </div>
      {/if}

      {#if stereoView}
        <div class="op-stereo-panel">
          <div class="op-stereo-head">Стереопара (2 колонки · L/R)</div>
          <p class="op-stereo-hint">Одна колонка играет левый канал, другая правый. Если выбрать три колонки и больше, все играют одинаково.</p>

          {#if onlinePeers.length > 1}
            <div class="op-group-label">Вторая колонка</div>
            <div class="op-partner-chips" role="radiogroup" aria-label="Вторая колонка для стереопары">
              {#each onlinePeers as p (p.house_id)}
                <button
                  class="op-chip"
                  class:active={partnerId === p.house_id}
                  type="button"
                  role="radio"
                  aria-checked={partnerId === p.house_id}
                  disabled={Boolean(busyId)}
                  onclick={() => { selectedPartnerId = p.house_id; }}>
                  {p.label}
                </button>
              {/each}
            </div>
          {/if}

          <div class="op-list" role="group" aria-label="Режим стереопары">
            <button
              class="op-stereo-row"
              class:active={stereoSide === "left" && activePartnerId === partnerId}
              type="button"
              disabled={!partnerId || Boolean(busyId)}
              onclick={() => setStereo("left")}>
              <span class="op-stereo-pair">
                <span class="op-ch-badge">L</span>
                <span class="op-stereo-name">{localName}</span>
                <span class="op-stereo-plus">+</span>
                <span class="op-ch-badge">R</span>
                <span class="op-stereo-name">{partnerName}</span>
              </span>
              <span class="op-radio" class:checked={stereoSide === "left" && activePartnerId === partnerId} aria-hidden="true"></span>
            </button>
            <button
              class="op-stereo-row"
              class:active={stereoSide === "right" && activePartnerId === partnerId}
              type="button"
              disabled={!partnerId || Boolean(busyId)}
              onclick={() => setStereo("right")}>
              <span class="op-stereo-pair">
                <span class="op-ch-badge">R</span>
                <span class="op-stereo-name">{localName}</span>
                <span class="op-stereo-plus">+</span>
                <span class="op-ch-badge">L</span>
                <span class="op-stereo-name">{partnerName}</span>
              </span>
              <span class="op-radio" class:checked={stereoSide === "right" && activePartnerId === partnerId} aria-hidden="true"></span>
            </button>
            <button
              class="op-stereo-row"
              class:active={stereoSide === "both" && activePartnerId === partnerId}
              type="button"
              disabled={!partnerId || Boolean(busyId)}
              onclick={() => setStereo("both")}>
              <span class="op-stereo-name">Обе колонки (обычное стерео)</span>
              <span class="op-radio" class:checked={stereoSide === "both" && activePartnerId === partnerId} aria-hidden="true"></span>
            </button>
          </div>

          <div class="op-list">
            <button
              class="op-row"
              type="button"
              role="switch"
              aria-checked={syncVolume}
              disabled={Boolean(busyId) || checkingAudio}
              onclick={toggleSyncVolume}>
              <span class="op-row-text">
                <span class="op-row-label">Синхронизация громкости</span>
                <span class="op-row-sub">Общая громкость с кнопок, голоса и панели</span>
              </span>
              <span class="op-checkbox" class:checked={syncVolume} aria-hidden="true">
                {#if syncVolume}
                  <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="3" stroke-linecap="round" stroke-linejoin="round">
                    <polyline points="20 6 9 17 4 12"></polyline>
                  </svg>
                {/if}
              </span>
            </button>
          </div>

          {#if stereoSide !== "off"}
            <div class="op-stereo-actions">
              <button
                class="op-action-btn"
                type="button"
                disabled={Boolean(busyId) || checkingAudio}
                onclick={checkChannels}>
                {checkingAudio ? "Проверяю…" : "Проверить каналы"}
              </button>
              <button
                class="op-action-btn danger"
                type="button"
                disabled={Boolean(busyId) || checkingAudio}
                onclick={() => setStereo("off")}>
                Отключить пару
              </button>
            </div>
          {/if}
        </div>
      {:else if btView}
        <div class="op-bt-panel">
          <div class="op-stereo-head">Bluetooth ({localName})</div>
          {#if btLoading && !btState}
            <p class="op-stereo-hint">Загружаю состояние Bluetooth…</p>
          {:else if btState && !btState.supported}
            <p class="op-stereo-hint">Bluetooth недоступен на этой колонке.</p>
          {:else if btState && btMode !== "source"}
            <p class="op-stereo-hint">Сейчас колонка работает в режиме приёма звука с телефона. Включите режим передачи, чтобы подключаться к внешним Bluetooth-колонкам и наушникам.</p>
            <button
              class="op-action-btn"
              type="button"
              disabled={btConnectLocked || btModeSwitching}
              onclick={() => btAct("mode", { mode: "source" })}>
              Включить режим передачи
            </button>
          {:else if btState}
            <div class="op-bt-toolbar">
              <button
                class="op-action-btn"
                type="button"
                disabled={btConnectLocked}
                onclick={btScan}>
                {btAnyScanning ? "Ищу…" : "Найти устройства"}
              </button>
              <label class="op-bt-toggle">
                <input
                  type="checkbox"
                  disabled={btConnectLocked}
                  checked={Boolean(btState.auto_connect)}
                  onchange={(e) => {
                    const next = e.currentTarget.checked;
                    e.currentTarget.checked = Boolean(btState.auto_connect);
                    void btAct("routes", { auto_connect: next });
                  }} />
                <span>Автоподключение</span>
              </label>
            </div>
            {#if btScanHint}
              <p class="op-stereo-hint">{btScanHint}</p>
            {/if}

            {#if btSavedDevices.length > 0}
              <div class="op-group-label">Сохранённые устройства</div>
              <div class="op-bt-cards">
                {#each btSavedDevices as dev (dev.mac)}
                  {@const isAct = btActiveDevice?.mac === dev.mac}
                  <div class="op-bt-card" class:active={isAct}>
                    <div class="op-bt-card-head">
                      <span class="op-bt-card-name">{dev.name || dev.mac}</span>
                      <span class="op-bt-card-sub">
                        {#if isAct}
                          {btMusicReady ? `подключено через «${localName}»` : "только гарнитура"}
                        {:else if dev.connected}
                          без аудиовыхода
                        {:else if dev.paired}
                          сопряжено
                        {:else}
                          {dev.mac}
                        {/if}
                      </span>
                    </div>
                    <div class="op-bt-card-acts">
                      <label class="op-bt-toggle small">
                        <input
                          type="checkbox"
                          disabled={btConnectLocked}
                          checked={dev.auto_connect !== false}
                          onchange={(e) => {
                            const next = e.currentTarget.checked;
                            e.currentTarget.checked = dev.auto_connect !== false;
                            void btAct("device_auto", { mac: dev.mac, name: dev.name, auto_connect: next });
                          }} />
                        <span>Авто</span>
                      </label>
                      {#if !isAct || !btMusicReady}
                        <button
                          class="op-bt-btn primary"
                          type="button"
                          disabled={btConnectLocked}
                          onclick={() => btAct("connect", { mac: dev.mac, name: dev.name })}>
                          {btActiveConnectingMac === dev.mac ? "Подключаю…" : "Подключить"}
                        </button>
                      {/if}
                      {#if dev.connected}
                        <button
                          class="op-bt-btn"
                          type="button"
                          disabled={btConnectLocked}
                          onclick={() => btAct("disconnect", { mac: dev.mac })}>
                          Отключить
                        </button>
                      {/if}
                      <button
                        class="op-bt-btn danger"
                        type="button"
                        disabled={btConnectLocked}
                        onclick={() => btAct("forget", { mac: dev.mac })}>
                        Забыть
                      </button>
                    </div>
                  </div>
                {/each}
              </div>
            {/if}

            {#if btNearbyDevices.length > 0}
              <div class="op-group-label">Найденные устройства ({btNearbyDevices.length})</div>
              <div class="op-bt-cards op-bt-nearby">
                {#each btNearbyDevices as dev (dev.mac)}
                  <div class="op-bt-card op-bt-card-compact">
                    <div class="op-bt-card-head">
                      <span class="op-bt-card-name">{dev.name || dev.mac}</span>
                      <span class="op-bt-card-sub">
                        {dev.mac}{dev.a2dp_sink ? " · A2DP" : ""}{typeof dev.rssi === "number" ? ` · ${dev.rssi} дБм` : ""}
                      </span>
                    </div>
                    <button
                      class="op-bt-btn primary"
                      type="button"
                      disabled={btConnectLocked}
                      onclick={() => btAct("connect", { mac: dev.mac, name: dev.name })}>
                      {btActiveConnectingMac === dev.mac ? "Подключаю…" : "Подключить"}
                    </button>
                  </div>
                {/each}
              </div>
            {/if}
          {/if}
        </div>
      {:else}
        <div class="op-groups">
          {#if physicalOutputs.length > 0}
            {#if showGroupHeaders}
              <div class="op-group-label">Колонки в доме</div>
            {/if}

            {#if stereoPartnerItem}
              <div class="op-merged-card" role="group" aria-label="Стереопара">
                <div class="op-merged-top">
                  <span class="op-row-ic" aria-hidden="true">
                    <svg viewBox="0 0 24 24" fill="currentColor">
                      <ellipse cx="8" cy="9" rx="4.5" ry="2" opacity="0.9"></ellipse>
                      <path d="M3.5 9v5.5c0 1.2 2 2.2 4.5 2.2s4.5-1 4.5-2.2V9c-.9 1-2.6 1.6-4.5 1.6S4.4 10 3.5 9z" opacity="0.7"></path>
                      <ellipse cx="16" cy="9" rx="4.5" ry="2" opacity="0.9"></ellipse>
                      <path d="M11.5 9v5.5c0 1.2 2 2.2 4.5 2.2s4.5-1 4.5-2.2V9c-.9 1-2.6 1.6-4.5 1.6s-3.6-.6-4.5-1.6z" opacity="0.7"></path>
                    </svg>
                  </span>
                  <div class="op-row-text">
                    <div class="op-merged-title">
                      <span class="op-ch-badge">{stereoSide === "left" ? "L" : "R"}</span>
                      <span class="op-merged-name">{localName}</span>
                      <span class="op-stereo-plus">+</span>
                      <span class="op-ch-badge">{stereoSide === "left" ? "R" : "L"}</span>
                      <span class="op-merged-name">{stereoPartnerItem.label}</span>
                    </div>
                    <span class="op-row-sub">стереопара · синхронно</span>
                  </div>
                </div>
                <div class="op-merged-actions">
                  <button
                    class="op-action-btn"
                    type="button"
                    disabled={Boolean(busyId) || checkingAudio}
                    onclick={swapStereoSides}>
                    Поменять L ↔ R
                  </button>
                  <button
                    class="op-action-btn danger"
                    type="button"
                    disabled={Boolean(busyId) || checkingAudio}
                    onclick={() => setStereo("off", stereoPartnerItem.house_id)}>
                    Разъединить стереопару
                  </button>
                </div>
              </div>
            {/if}

            {#if otherPhysicalOutputs.length > 0}
              <div
                class="op-list"
                class:op-sorting={drag?.group === "physical"}
                style:--slot={drag?.group === "physical" ? drag.to * drag.step + "px" : null}
                role="group"
                aria-label="Физические колонки в доме">
                {#each otherPhysicalOutputs as item, idx (item.id)}
                  {@render deviceRow(item, "physical", idx, otherPhysicalOutputs.length)}
                {/each}
              </div>
            {/if}

            {#if mergeTargetPeer}
              <button
                class="op-merge-btn"
                type="button"
                disabled={Boolean(busyId) || checkingAudio}
                onclick={mergeSelectedPair}>
                <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
                  <circle cx="8" cy="12" r="4"></circle>
                  <circle cx="16" cy="12" r="4"></circle>
                </svg>
                <span>Объединить в стереопару ({localName} + {mergeTargetPeer.label})</span>
              </button>
            {/if}
          {/if}

          {#if virtualOutputs.length > 0}
            {#if showGroupHeaders}
              <div class="op-group-label">Виртуальные колонки</div>
            {/if}
            <div
              class="op-list"
              class:op-sorting={drag?.group === "virtual"}
              style:--slot={drag?.group === "virtual" ? drag.to * drag.step + "px" : null}
              role="group"
              aria-label="Виртуальные колонки">
              {#each virtualOutputs as item, idx (item.id)}
                {@render deviceRow(item, "virtual", idx, virtualOutputs.length)}
              {/each}
            </div>
          {/if}

          {#if bluetoothOutputs.length > 0}
            {#if showGroupHeaders}
              <div class="op-group-label">Bluetooth</div>
            {/if}
            <div
              class="op-list"
              class:op-sorting={drag?.group === "bluetooth"}
              style:--slot={drag?.group === "bluetooth" ? drag.to * drag.step + "px" : null}
              role="group"
              aria-label="Bluetooth">
              {#each bluetoothOutputs as item, idx (item.id)}
                {#if item.online}
                  {@render deviceRow(item, "bluetooth", idx, bluetoothOutputs.length)}
                {:else}
                  {@const isDraggingBt = drag && drag.group === "bluetooth"}
                  <div
                    class="op-row-wrap op-offline"
                    class:op-lifted={isDraggingBt && drag.index === idx}
                    class:op-move-up={isDraggingBt && drag.index < idx && idx <= drag.to}
                    class:op-move-down={isDraggingBt && drag.to <= idx && idx < drag.index}>
                    {#if bluetoothOutputs.length > 1}
                      <button
                        class="op-grip"
                        type="button"
                        aria-label={`Переместить «${item.label}»`}
                        aria-keyshortcuts="ArrowUp ArrowDown"
                        disabled={Boolean(busyId) || checkingAudio}
                        onpointerdown={(e) => beginDrag(e, "bluetooth", idx)}
                        onpointermove={dragOver}
                        onpointerup={dropDrag}
                        onlostpointercapture={cancelDrag}
                        onpointercancel={cancelDrag}
                        onkeydown={(e) => keyMoveOutput(e, "bluetooth", idx)}>
                        <svg width="14" height="20" viewBox="0 0 16 22" fill="currentColor" aria-hidden="true">
                          {#each [5, 11, 17] as y}<circle cx="5" cy={y} r="1.6" /><circle cx="11" cy={y} r="1.6" />{/each}
                        </svg>
                      </button>
                    {/if}
                    <div class="op-row op-offline op-bt-saved-row" class:with-grip={bluetoothOutputs.length > 1}>
                      <span class="op-row-ic" aria-hidden="true">
                        {@render deviceIcon(item)}
                      </span>
                      <span class="op-row-text">
                        <span class="op-row-label-line">
                          <span class="op-row-label">{item.label}</span>
                          <span class="op-bt-badge" aria-label="Bluetooth">
                            <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.4" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
                              <path d="m7 7 10 10-5 5V2l5 5L7 17"></path>
                            </svg>
                          </span>
                        </span>
                        <span class="op-row-sub">{item.sub}</span>
                      </span>
                      <button
                        class="op-bt-connect-btn"
                        type="button"
                        disabled={btConnectLocked || isFollower || Boolean(busyId)}
                        onclick={() => connectSavedFromMain(item)}>
                        {btActiveConnectingMac === item.bt_mac ? "Подключаю…" : "Подключиться"}
                      </button>
                    </div>
                  </div>
                {/if}
              {/each}
            </div>
          {/if}
        </div>
      {/if}

      {#if stereoView || btView}
        <div class="op-footer-row">
          <button class="op-done secondary" type="button" disabled={Boolean(busyId) || checkingAudio} onclick={() => { stereoView = false; btView = false; }}>Назад к колонкам</button>
          <button class="op-done" type="button" onclick={closeSheet}>Готово</button>
        </div>
      {:else}
        <button class="op-done" type="button" onclick={closeSheet}>Готово</button>
      {/if}
    </div>
  </div>
{/if}

<style>
  .op-pill {
    display: inline-flex;
    align-items: center;
    gap: 7px;
    width: 100%;
    min-width: 0;
    padding: 8px 12px;
    border-radius: 12px;
    border: 1px solid var(--soft-line);
    background: var(--raise);
    color: var(--fg);
    font: inherit;
    font-size: 12.5px;
    font-weight: 550;
    cursor: pointer;
    transition: background 0.14s, border-color 0.14s;
  }
  .op-pill:hover {
    background: var(--raise2);
    border-color: var(--line2);
  }
  :global(.np:has(img.ok)) .op-pill {
    border-color: #ffffff24;
    background: #0f101480;
    color: #ffffffdf;
  }
  :global(.np:has(img.ok)) .op-pill:hover {
    background: #1b1d24a8;
    border-color: #ffffff38;
  }
  :global(.np:has(img.ok)) .op-prefix {
    color: #ffffff96;
  }
  .op-ic {
    width: 15px;
    height: 15px;
    flex-shrink: 0;
    opacity: 0.85;
  }
  .op-prefix {
    color: var(--fg2);
    flex-shrink: 0;
  }
  .op-name {
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    font-weight: 650;
  }
  .op-chev {
    width: 15px;
    height: 15px;
    margin-left: auto;
    flex-shrink: 0;
    opacity: 0.7;
  }

  .op-backdrop {
    position: fixed;
    inset: 0;
    z-index: 9999;
    background: rgba(0, 0, 0, 0.62);
    backdrop-filter: blur(5px);
    display: flex;
    align-items: flex-end;
    justify-content: center;
    padding: 16px;
  }
  @media (min-width: 640px) {
    .op-backdrop {
      align-items: center;
    }
  }

  .op-sheet {
    width: 100%;
    max-width: 420px;
    max-height: 85vh;
    overflow-y: auto;
    background: var(--card);
    border: 1px solid var(--soft-line);
    border-radius: 26px;
    padding: 12px 16px 16px;
    box-shadow: 0 24px 64px rgba(0, 0, 0, 0.38);
    color: var(--fg);
    font-family: inherit;
    display: flex;
    flex-direction: column;
    gap: 12px;
  }
  /* Язычок с названием: за него шторку тянут вниз. */
  .op-top {
    flex: none;
    margin: -12px -16px 0;
    padding-top: 18px;
  }
  .op-handle { display: none; }
  @media (pointer: coarse) and (max-width: 639px), (pointer: coarse) and (max-height: 500px) {
    .op-top { padding-top: 0; touch-action: none; user-select: none; }
    .op-handle { display: grid; place-items: center; height: 28px; }
    .op-handle::before { content: ""; width: 40px; height: 5px; border-radius: 999px; background: var(--line3); transition: background 0.15s; }
    .op-top:active .op-handle::before { background: var(--fg3); }
  }
  .op-title {
    margin: 0;
    text-align: center;
    font-size: 20px;
    font-weight: 700;
    letter-spacing: -0.01em;
    color: var(--fg);
  }
  .op-presets {
    display: grid;
    grid-template-columns: 1fr 1fr;
    gap: 8px;
  }
  .op-presets.single {
    grid-template-columns: 1fr;
  }
  .op-presets.triple {
    grid-template-columns: repeat(3, minmax(0, 1fr));
  }
  @media (max-width: 430px) {
    .op-presets.triple .op-preset {
      min-width: 0;
      padding-inline: 3px;
      font-size: 11px;
      white-space: normal;
    }
  }
  .op-preset-bt {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    gap: 5px;
  }
  .op-preset-ic {
    width: 14px;
    height: 14px;
    flex-shrink: 0;
  }
  .op-bt-panel {
    display: flex;
    flex-direction: column;
    gap: 10px;
  }
  .op-bt-toolbar {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 10px;
    flex-wrap: wrap;
  }
  .op-bt-toggle {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    font-size: 12.5px;
    color: var(--fg2);
    cursor: pointer;
    user-select: none;
  }
  .op-bt-toggle.small {
    font-size: 12px;
    margin-right: auto;
  }
  .op-bt-cards {
    display: flex;
    flex-direction: column;
    gap: 8px;
  }
  .op-bt-nearby {
    max-height: 216px;
    overflow-y: auto;
    overscroll-behavior: contain;
    padding: 4px;
    border-radius: 14px;
    background: color-mix(in srgb, var(--raise) 55%, transparent);
    border: 1px solid var(--soft-line);
    scrollbar-width: thin;
    scrollbar-color: var(--line3) transparent;
  }
  .op-bt-nearby::-webkit-scrollbar {
    width: 5px;
  }
  .op-bt-nearby::-webkit-scrollbar-track {
    background: transparent;
  }
  .op-bt-nearby::-webkit-scrollbar-thumb {
    background: var(--line3);
    border-radius: 999px;
  }
  .op-bt-card {
    background: var(--raise);
    border: 1px solid var(--soft-line);
    border-radius: 14px;
    padding: 10px 12px;
    display: flex;
    flex-direction: column;
    gap: 8px;
  }
  .op-bt-card.op-bt-card-compact {
    flex-direction: row;
    align-items: center;
    justify-content: space-between;
    gap: 10px;
    padding: 9px 11px;
    flex-shrink: 0;
  }
  .op-bt-card.op-bt-card-compact .op-bt-card-head {
    flex: 1;
  }
  .op-bt-card.op-bt-card-compact .op-bt-btn {
    flex-shrink: 0;
  }
  .op-bt-card.active {
    border-color: color-mix(in srgb, var(--acc) 55%, transparent);
  }
  .op-bt-card-head {
    display: flex;
    flex-direction: column;
    gap: 1px;
    min-width: 0;
  }
  .op-bt-card-name {
    font-size: 14px;
    font-weight: 600;
    color: var(--fg);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .op-bt-card-sub {
    font-size: 12px;
    color: var(--fg2);
  }
  .op-bt-card-acts {
    display: flex;
    align-items: center;
    justify-content: flex-end;
    gap: 6px;
    flex-wrap: wrap;
  }
  .op-bt-btn {
    padding: 6px 10px;
    border-radius: 10px;
    border: 1px solid var(--soft-line);
    background: var(--raise2);
    color: var(--fg);
    font: inherit;
    font-size: 12px;
    font-weight: 600;
    cursor: pointer;
  }
  .op-bt-btn.primary {
    background: var(--acc);
    color: var(--on-acc);
    border-color: var(--acc);
  }
  .op-bt-btn.danger {
    border-color: color-mix(in srgb, var(--bad) 40%, transparent);
    background: var(--bad-soft);
    color: var(--bad);
  }
  .op-bt-btn:disabled {
    opacity: 0.45;
    cursor: not-allowed;
  }
  .op-bt-saved-row {
    cursor: default;
  }
  .op-bt-saved-row:hover {
    background: transparent !important;
  }
  .op-bt-connect-btn {
    padding: 6px 10px;
    border-radius: 10px;
    border: 1px solid color-mix(in srgb, var(--acc) 45%, transparent);
    background: color-mix(in srgb, var(--acc) 16%, var(--raise2));
    color: var(--fg);
    font: inherit;
    font-size: 12px;
    font-weight: 600;
    cursor: pointer;
    flex-shrink: 0;
  }
  .op-bt-connect-btn:disabled {
    opacity: 0.45;
    cursor: not-allowed;
  }
  .op-follower-banner {
    display: flex;
    flex-direction: column;
    gap: 8px;
    padding: 11px 13px;
    border-radius: 14px;
    background: var(--raise);
    border: 1px solid var(--soft-line);
  }
  .op-follower-text {
    font-size: 13px;
    color: var(--fg);
    font-weight: 550;
  }
  .op-follower-btn {
    align-self: flex-start;
    padding: 7px 12px;
    border-radius: 10px;
    border: 1px solid color-mix(in srgb, var(--bad) 45%, transparent);
    background: var(--bad-soft);
    color: var(--bad);
    font: inherit;
    font-size: 12.5px;
    font-weight: 600;
    cursor: pointer;
  }
  .op-follower-btn:disabled {
    opacity: 0.45;
    cursor: not-allowed;
  }
  .op-stereo-panel {
    display: flex;
    flex-direction: column;
    gap: 10px;
  }
  .op-stereo-head {
    font-size: 14.5px;
    font-weight: 650;
    color: var(--fg);
  }
  .op-stereo-hint {
    margin: -4px 0 0;
    font-size: 12px;
    line-height: 1.4;
    color: var(--fg2);
  }
  .op-partner-chips {
    display: flex;
    flex-wrap: wrap;
    gap: 6px;
  }
  .op-chip {
    padding: 6px 11px;
    border-radius: 999px;
    border: 1px solid var(--soft-line);
    background: var(--raise);
    color: var(--fg);
    font: inherit;
    font-size: 12.5px;
    font-weight: 550;
    cursor: pointer;
  }
  .op-chip.active {
    background: var(--acc);
    color: var(--on-acc);
    border-color: var(--acc);
  }
  .op-stereo-row {
    width: 100%;
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 10px;
    padding: 13px 15px;
    border: 0;
    background: transparent;
    color: var(--fg);
    font: inherit;
    text-align: left;
    cursor: pointer;
  }
  .op-stereo-row + .op-stereo-row {
    border-top: 1px solid var(--soft-line);
  }
  .op-stereo-row:hover:not(:disabled) {
    background: color-mix(in srgb, var(--fg) 6%, transparent);
  }
  .op-stereo-row:disabled {
    opacity: 0.45;
    cursor: not-allowed;
  }
  .op-stereo-pair {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    min-width: 0;
    flex-wrap: wrap;
  }
  .op-stereo-name {
    font-size: 14px;
    font-weight: 600;
  }
  .op-stereo-plus {
    font-size: 13px;
    color: var(--fg3);
  }
  .op-ch-badge {
    display: inline-grid;
    place-items: center;
    min-width: 19px;
    height: 19px;
    padding: 0 5px;
    border-radius: 6px;
    background: var(--raise2);
    color: var(--fg);
    font-size: 11px;
    font-weight: 700;
    line-height: 1;
    flex-shrink: 0;
  }
  .op-radio {
    width: 18px;
    height: 18px;
    border-radius: 999px;
    border: 2px solid var(--line3);
    flex-shrink: 0;
    position: relative;
  }
  .op-radio.checked {
    border-color: var(--acc);
  }
  .op-radio.checked::after {
    content: "";
    position: absolute;
    inset: 3px;
    border-radius: 999px;
    background: var(--acc);
  }
  .op-stereo-actions {
    display: grid;
    grid-template-columns: 1fr 1fr;
    gap: 8px;
  }
  .op-action-btn {
    padding: 9px 10px;
    border-radius: 12px;
    border: 1px solid var(--soft-line);
    background: var(--raise);
    color: var(--fg);
    font: inherit;
    font-size: 13px;
    font-weight: 600;
    cursor: pointer;
  }
  .op-action-btn.danger {
    border-color: color-mix(in srgb, var(--bad) 40%, transparent);
    background: var(--bad-soft);
    color: var(--bad);
  }
  .op-action-btn:disabled {
    opacity: 0.45;
    cursor: not-allowed;
  }
  .op-row-label-line {
    display: flex;
    align-items: center;
    gap: 6px;
    min-width: 0;
  }
  .op-footer-row {
    display: grid;
    grid-template-columns: 1fr 1fr;
    gap: 8px;
  }
  .op-done.secondary {
    background: var(--raise);
    color: var(--fg);
  }
  .op-merged-card {
    background: var(--raise);
    border: 1px solid var(--soft-line);
    border-radius: 18px;
    padding: 13px 14px;
    display: flex;
    flex-direction: column;
    gap: 11px;
  }
  .op-merged-top {
    display: flex;
    align-items: center;
    gap: 12px;
  }
  .op-merged-title {
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    gap: 6px;
  }
  .op-merged-name {
    font-size: 14.5px;
    font-weight: 650;
    color: var(--fg);
  }
  .op-merged-actions {
    display: grid;
    grid-template-columns: 1fr 1.35fr;
    gap: 8px;
  }
  .op-merge-btn {
    width: 100%;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    gap: 8px;
    padding: 10px 12px;
    border-radius: 14px;
    border: 1px solid var(--soft-line);
    background: var(--raise);
    color: var(--fg);
    font: inherit;
    font-size: 13px;
    font-weight: 600;
    cursor: pointer;
    transition: background 0.12s, border-color 0.12s;
  }
  .op-merge-btn:hover:not(:disabled) {
    background: var(--raise2);
    border-color: var(--line2);
  }
  .op-merge-btn:disabled {
    opacity: 0.45;
    cursor: not-allowed;
  }
  .op-merge-btn svg {
    width: 18px;
    height: 18px;
    flex-shrink: 0;
  }
  .op-preset {
    padding: 9px 10px;
    border-radius: 12px;
    border: 1px solid var(--soft-line);
    background: var(--raise);
    color: var(--fg);
    font: inherit;
    font-size: 13px;
    font-weight: 600;
    cursor: pointer;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    transition: background 0.12s, border-color 0.12s;
  }
  .op-preset:hover:not(:disabled) {
    background: var(--raise2);
  }
  .op-preset.active {
    background: var(--acc);
    color: var(--on-acc);
    border-color: var(--acc);
  }
  .op-preset:disabled {
    opacity: 0.45;
    cursor: not-allowed;
  }
  .op-groups {
    display: flex;
    flex-direction: column;
    gap: 8px;
  }
  .op-group-label {
    font-size: 11.5px;
    font-weight: 600;
    text-transform: uppercase;
    letter-spacing: 0.04em;
    color: var(--fg3);
    padding: 4px 6px 0;
  }
  .op-list {
    background: var(--raise);
    border-radius: 18px;
    overflow: hidden;
  }
  .op-row {
    flex: 1;
    min-width: 0;
    width: 100%;
    display: flex;
    align-items: center;
    gap: 13px;
    padding: 13px 15px;
    border: 0;
    background: transparent;
    color: var(--fg);
    font: inherit;
    text-align: left;
    cursor: pointer;
    transition: background 0.12s;
  }
  .op-row:hover:not(:disabled) {
    background: color-mix(in srgb, var(--fg) 6%, transparent);
  }
  .op-row.op-offline {
    color: var(--fg3);
    cursor: not-allowed;
  }
  .op-row-ic {
    width: 24px;
    height: 24px;
    display: grid;
    place-items: center;
    flex-shrink: 0;
    opacity: 0.9;
  }
  .op-bt-badge {
    display: inline-grid;
    place-items: center;
    width: 18px;
    height: 18px;
    border-radius: 6px;
    background: color-mix(in srgb, var(--acc) 16%, var(--raise2));
    color: var(--acc);
    flex-shrink: 0;
  }
  .op-bt-badge svg {
    width: 12px;
    height: 12px;
  }
  .op-row.op-offline .op-row-ic {
    opacity: 0.5;
  }
  .op-row-ic svg {
    width: 21px;
    height: 21px;
  }
  .op-row-text {
    display: flex;
    flex-direction: column;
    gap: 1px;
    min-width: 0;
    flex: 1;
  }
  .op-row-label {
    font-size: 15.5px;
    font-weight: 600;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .op-row-sub {
    font-size: 12px;
    color: var(--fg2);
  }
  .op-checkbox {
    width: 22px;
    height: 22px;
    border-radius: 7px;
    border: 2px solid var(--line3);
    display: grid;
    place-items: center;
    flex-shrink: 0;
    transition: background 0.12s, border-color 0.12s;
  }
  .op-checkbox.checked {
    background: var(--acc);
    border-color: var(--acc);
    color: var(--on-acc);
  }
  .op-checkbox svg {
    width: 14px;
    height: 14px;
  }
  .op-row-wrap {
    display: flex;
    align-items: center;
    background: transparent;
    transition: background 0.12s;
  }
  .op-row-wrap + .op-row-wrap {
    border-top: 1px solid rgba(255, 255, 255, 0.07);
  }
  .op-row.with-grip {
    padding-left: 4px;
  }
  .op-grip {
    display: grid;
    place-items: center;
    width: 30px;
    min-height: 48px;
    flex-shrink: 0;
    padding: 0 0 0 6px;
    border: 0;
    background: transparent;
    color: rgba(255, 255, 255, 0.34);
    touch-action: none;
    cursor: grab;
    user-select: none;
    transition: color 0.12s;
  }
  .op-grip:is(:hover, :focus-visible) {
    color: rgba(255, 255, 255, 0.85);
  }
  .op-grip:active {
    cursor: grabbing;
  }
  .op-grip:disabled {
    opacity: 0.3;
    cursor: not-allowed;
  }
  .op-list.op-sorting {
    position: relative;
    cursor: grabbing;
    user-select: none;
    overflow-anchor: none;
  }
  .op-list.op-sorting::before {
    content: "";
    position: absolute;
    inset: 0 0 auto 0;
    height: var(--op-step);
    border-radius: 14px;
    background: rgba(255, 255, 255, 0.06);
    box-shadow: inset 0 0 0 1px rgba(255, 255, 255, 0.2);
    transform: translateY(var(--slot));
    pointer-events: none;
  }
  .op-list.op-sorting .op-row-wrap {
    border-top-color: transparent;
    transition: transform 0.16s cubic-bezier(0.22, 0.75, 0.22, 1);
  }
  .op-row-wrap.op-lifted {
    opacity: 0;
  }
  .op-row-wrap.op-move-up {
    transform: translateY(calc(-1 * var(--op-step)));
  }
  .op-row-wrap.op-move-down {
    transform: translateY(var(--op-step));
  }
  :global(.op-row-floating) {
    position: fixed;
    inset: 0 auto auto 0;
    z-index: 10050;
    display: flex;
    align-items: center;
    pointer-events: none;
    border-radius: 16px;
    background: #28282f;
    color: #f5f5f7;
    box-shadow: 0 14px 34px rgba(0, 0, 0, 0.6), 0 0 0 1px rgba(255, 255, 255, 0.22);
    will-change: transform;
  }
  :global(.op-row-floating *) {
    pointer-events: none;
  }
  @media (prefers-reduced-motion: reduce) {
    .op-list.op-sorting .op-row-wrap {
      transition: none;
    }
  }
  .op-done {
    width: 100%;
    padding: 12px;
    border-radius: 14px;
    border: 0;
    background: var(--raise2);
    color: var(--fg);
    font: inherit;
    font-size: 15px;
    font-weight: 650;
    cursor: pointer;
  }
  .op-done:hover {
    background: color-mix(in srgb, var(--fg) 14%, var(--raise));
  }
</style>
