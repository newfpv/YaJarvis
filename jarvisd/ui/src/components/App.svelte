<script>
  import { onMount } from "svelte";
  import { afterNavigate, beforeNavigate, goto } from "$app/navigation";
  import { page, updated } from "$app/state";
  import Ask from "#components/Ask.svelte";
  import SelectMenu from "#components/SelectMenu.svelte";
  import Shell from "#components/Shell/Shell.svelte";
  import { api, dirty, setDirty, toast } from "#helpers/core.js";
  import { askLeave, hasDrafts } from "#helpers/drafts.js";
  import { legacyHashPath } from "#helpers/paths.js";
  import { setPanel } from "#state/panelContext.js";
  import { applyIconPack } from "#state/iconPack.js";
  import { applyThemeCss } from "#state/panelTheme.js";
  import { S, access, coreUpdated, readJournal, readOrb, readSidebar, reload, routeRequests, showGate, speaker } from "#state/panelState.js";
  import { listenPanelEvents } from "#state/panelEvents.js";
  import { applyPanelEvent, pollMusic, refreshVolume, startPlayerSession, useHttpPlayback } from "#state/player.js";
  import { hasPluginVolumeSubscribers, refreshPluginVolume } from "#state/pluginVolume.js";
  import { closeWizard, wizardRequest, wizOpen } from "#state/wizard.js";

  let { children } = $props();
  const lifetime = new AbortController();
  let sidebar = $derived($speaker ? readSidebar($speaker) : null);
  $effect(() => {
    const rev = $speaker?.panel?.theme?.revision;
    if (typeof rev === "number") applyThemeCss(rev);
  });
  $effect(() => { if ($speaker) void applyIconPack($speaker.panel); });
  let navigation = $derived({
    nav: page.url.pathname.startsWith("/people/")
      ? "people:" + page.url.pathname.split("/")[2]
      : page.params.id !== undefined ? "p:" + page.params.id : page.url.pathname.split("/")[1] || "home",
    path: page.url.pathname + page.url.search,
    revision: $routeRequests,
  });
  let orb = $state.raw({ state: "idle", text: "Состояние колонки" });
  let Wizard = $state.raw(null);
  let pageRefresh;
  let session;
  let interval;
  let fastPoll;
  let checkedBuild = Date.now();
  let lost = false;
  let misses = 0;
  let offline = $state(false);

  setPanel({ poll, onPoll });

  // Переход ждать ответа не умеет: отменяем его и после согласия повторяем сами.
  let leaving = false;
  beforeNavigate(({ to, willUnload, type, delta, cancel }) => {
    if (willUnload || leaving || !(dirty || hasDrafts(to?.url))) return;
    cancel();
    void askLeave().then(async (yes) => {
      if (!yes || !to?.url) return;
      leaving = true;
      try {
        if (type === "popstate" && delta) {
          const arrived = new Promise((resolve) => { onArrive = resolve; });
          history.go(delta);
          await Promise.race([arrived, new Promise((resolve) => setTimeout(resolve, 3000))]);
        } else {
          await goto(to.url);
        }
      } finally {
        leaving = false;
      }
    });
  });
  let onArrive;
  afterNavigate(() => { setDirty(false); onArrive?.(); });

  onMount(() => {
    const legacyPath = location.pathname === "/" ? legacyHashPath(location.hash) : "";
    if (legacyPath) void goto(legacyPath, { replaceState: true });
    const unsubscribeRoutes = routeRequests.subscribe(() => setDirty(false));
    const unsubscribeAccess = access.subscribe(({ status }) => {
      stopPolling();
      if (status !== "active") {
        setDirty(false);
        closeWizard();
        return;
      }
      session = new AbortController();
      orb = readOrb();
      if (!S.settings.onboarded) wizOpen(0);
      startPlayerSession(session.signal);
      listenPanelEvents(session.signal, applyPanelEvent, useHttpPlayback);
      interval = setInterval(refreshPanel, 2000);
      refreshPanel();
    });

    void connect();
    return () => {
      lifetime.abort();
      stopPolling();
      unsubscribeRoutes();
      unsubscribeAccess();
      closeWizard();
    };
  });

  $effect(() => {
    if ($access.status !== "active" || !$wizardRequest || Wizard) return;
    let cancelled = false;
    void import("#components/Wizard/Wizard.svelte").then(({ default: component }) => {
      if (!cancelled) Wizard = component;
    }).catch((error) => {
      if (!cancelled) toast(error.message, true);
    });
    return () => { cancelled = true; };
  });

  async function start() {
    await reload(lifetime.signal);
    // Набор ждём до первого показа, чтобы значки не менялись на глазах; без него панель всё равно откроется.
    await Promise.race([applyIconPack(S.panel), new Promise((resolve) => setTimeout(resolve, 1500))]);
    access.set({ status: "active" });
  }

  // Первая загрузка: пока колонка не отвечает, ждём и пробуем снова, а не оставляем пустую страницу.
  async function connect() {
    while (!lifetime.signal.aborted) {
      try {
        await start();
        offline = false;
        return;
      } catch (error) {
        if (!error.offline) return;
        offline = true;
        await new Promise((resolve) => setTimeout(resolve, 3000));
      }
    }
  }

  async function login(setup, password) {
    const result = await api("POST", setup ? "/api/setup" : "/api/login", { password }, { signal: lifetime.signal });
    if (result.login_required) {
      showGate(result.setup);
      toast(result.message);
      return;
    }
    await start();
  }

  async function logout() {
    try {
      await api("POST", "/api/logout", undefined, { signal: lifetime.signal });
      if (!lifetime.signal.aborted) showGate(false);
    } catch (error) {
      if (!lifetime.signal.aborted) toast(error.message, true);
    }
  }

  function refreshPanel() {
    if (!session || document.hidden) return;
    void poll();
    pollMusic();
  }

  function stopPolling() {
    session?.abort();
    session = undefined;
    polling = null;
    clearInterval(interval);
    clearTimeout(fastPoll);
  }

  // Колонку обновили, а вкладка открыта со старой панелью (номер версии мог не измениться): перечитываем
  // страницу. Несохранённые правки не теряем: ждём, пока их сохранят или бросят.
  function reloadOutdated() {
    if (!(updated.current || coreUpdated) || dirty || hasDrafts()) return;
    const key = "yajarvis.reloaded";
    try {
      if (Date.now() - Number(sessionStorage.getItem(key)) < 60_000) return;
      sessionStorage.setItem(key, String(Date.now()));
    } catch { /* без хранилища просто перезагружаем */ }
    location.reload();
  }

  function onPoll(refresh) {
    pageRefresh = refresh;
    return () => {
      if (pageRefresh === refresh) pageRefresh = undefined;
    };
  }

  // Колонка бывает занята дольше двух секунд. Новый опрос не начинаем, пока не ответили на прошлый:
  // запросы копились бы, а опоздавший ответ вернул бы на экран старое.
  let polling = null;
  function poll() {
    const current = session;
    return polling ??= pollOnce().finally(() => {
      if (current === session) polling = null;
    });
  }

  // Колонка пропала посреди ответа: без предела браузер ждал бы его минутами, и опрос стоял бы.
  async function within(ms, signal, work) {
    const limit = new AbortController();
    const stop = () => limit.abort(signal.reason);
    const timer = setTimeout(() => limit.abort(new DOMException("Колонка не отвечает", "TimeoutError")), ms);
    signal.addEventListener("abort", stop);
    try {
      return await work(limit.signal);
    } finally {
      clearTimeout(timer);
      signal.removeEventListener("abort", stop);
    }
  }

  async function pollOnce() {
    if (!session) return;
    const { signal } = session;
    const view = navigation;
    try {
      await within(8000, signal, readJournal);
      if (signal.aborted) return;
    } catch (error) {
      if (signal.aborted) return;
      lost = true;
      // Один сорвавшийся опрос — ещё не повод пугать: показываем после двух подряд.
      if ((error.offline || error.name === "TimeoutError") && ++misses >= 2) offline = true;
      return;
    }
    misses = 0;
    offline = false;
    // После перезапуска колонки проверяем сборку сразу, без обрыва — раз в минуту.
    if (lost || Date.now() - checkedBuild > 60_000) {
      checkedBuild = Date.now();
      lost = false;
      void updated.check();
    }
    reloadOutdated();
    orb = readOrb();
    refreshVolume();
    if (hasPluginVolumeSubscribers()) refreshPluginVolume();
    if (view === navigation) void pageRefresh?.();
    clearTimeout(fastPoll);
    if (S.speaker.talking && navigation.nav === "home" && !document.hidden) fastPoll = setTimeout(poll, 500);
  }
</script>

<svelte:document onvisibilitychange={refreshPanel} />
<svelte:window onbeforeunload={(event) => { if (dirty || hasDrafts()) event.preventDefault(); }} />

<SelectMenu />
<Ask />
<Shell access={$access} {login} {logout} {sidebar} {orb} {navigation}>
  {#if $access.status === "active"}
    {#key $routeRequests}
      {@render children?.()}
    {/key}
  {/if}
</Shell>

{#if offline}
  <div class="offline" role="alert">Нет связи с колонкой, пробую снова…</div>
{/if}

{#if $access.status === "active" && $wizardRequest && Wizard}
  <Wizard request={$wizardRequest} />
{/if}
