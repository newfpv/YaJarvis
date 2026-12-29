<script>
  import SettingSelect from "#components/SettingSelect.svelte";
  import { ask } from "#helpers/ask.js";
  import { api, toast, upload, waitRestart } from "#helpers/core.js";
  import { reload, showGate, speaker } from "#state/panelState.js";

  const controller = new AbortController();
  const { signal } = controller;
  let busy = $state("");
  let picker = $state();
  let includeSecrets = $derived(!!$speaker?.settings?.backup_include_sensitive);
  let savingInclude = $state(false);

  async function toggleInclude(next) {
    if (savingInclude) return;
    savingInclude = true;
    try {
      await api("PUT", "/api/settings", { backup_include_sensitive: next }, { signal });
      await reload(signal);
    } catch (error) {
      if (!signal.aborted) toast(error.message, true);
    } finally {
      savingInclude = false;
    }
  }

  function filenameFrom(response) {
    const header = response.headers.get("Content-Disposition") || "";
    const match = header.match(/filename="?([^";\s]+)"?/i);
    if (match?.[1]) return match[1];
    return `yajarvis-backup-${new Date().toISOString().slice(0, 10)}.zip`;
  }

  async function downloadBackup() {
    if (busy) return;
    busy = "download";
    try {
      const response = await fetch("/api/backup", { credentials: "same-origin", signal });
      if (response.status === 401 || response.status === 428) {
        const d = await response.json().catch(() => ({}));
        showGate(d.setup);
        throw new Error(d.error || "Нужно войти");
      }
      if (!response.ok) {
        const d = await response.json().catch(() => ({}));
        throw new Error(d.error || `Ошибка ${response.status}`);
      }
      const blob = await response.blob();
      const url = URL.createObjectURL(blob);
      const a = document.createElement("a");
      a.href = url;
      a.download = filenameFrom(response);
      document.body.appendChild(a);
      a.click();
      a.remove();
      setTimeout(() => URL.revokeObjectURL(url), 1000);
      toast("Бэкап скачан");
    } catch (error) {
      if (!signal.aborted) toast(error.message, true);
    } finally {
      busy = "";
    }
  }

  async function restoreBackup(event) {
    const input = event.currentTarget;
    const file = input.files?.[0];
    input.value = "";
    if (!file || busy) return;
    if (!await ask("Восстановить настройки, память и данные плагинов из бэкапа? Версия ядра при этом не меняется (для отката версии загрузите файл в «Обновления → Файлом…»). Текущие настройки будут заменены; если в архиве есть ключи и токены, они будут восстановлены, иначе останутся те, что уже есть на колонке. Джарвис перезапустится.")) {
      return;
    }
    busy = "restore";
    try {
      toast("Проверяю и загружаю бэкап…");
      const res = await upload("POST", "/api/backup/restore", file, { signal });
      const msg = res.pending_plugins?.length
        ? "Бэкап восстановлен — Джарвис перезапускается и доустановит плагины"
        : "Бэкап восстановлен — Джарвис перезапускается";
      if (res.restarting === false) {
        toast("Бэкап восстановлен. Перезапустите Джарвис вручную, чтобы применить все настройки.");
        location.reload();
      } else {
        await waitRestart(msg);
      }
    } catch (error) {
      if (!signal.aborted) toast(error.message, true);
    } finally {
      busy = "";
    }
  }
</script>

<div class="f">
  <label for="backup-download">Скачать резервную копию</label>
  <button id="backup-download" class="btn" type="button" disabled={!!busy || savingInclude} onclick={downloadBackup}>
    {busy === "download" ? "Собираю…" : "Скачать"}
  </button>
  <small>Настройки, ассистенты, память, обученные слова и данные плагинов в одном .zip.</small>
</div>
<div class="f">
  <label for="backup-include-keys">Положить в копию ключи и пароли</label>
  <SettingSelect id="backup-include-keys" label="Положить в копию ключи и пароли" value={includeSecrets} disabled={!!busy || savingInclude} onchange={toggleInclude} />
  {#if includeSecrets}
    <small>Копию можно восстановить на любой колонке, и входить заново не придётся. Никому не пересылайте файл: по нему можно войти в ваши аккаунты.</small>
  {:else}
    <small>Ключи и входы останутся только на этой колонке. Включите, если переносите Джарвиса на другую.</small>
  {/if}
</div>
<div class="f">
  <label for="backup-restore">Восстановить из файла</label>
  <button id="backup-restore" class="btn" type="button" disabled={!!busy} onclick={() => picker.click()}>
    {busy === "restore" ? "Восстанавливаю…" : "Выбрать .zip"}
  </button>
  <input bind:this={picker} type="file" accept=".zip,application/zip" hidden disabled={!!busy} onchange={restoreBackup}>
  <small>Текущие настройки заменятся, Джарвис перезапустится. Ключи вернутся из копии, если они в ней есть, иначе останутся нынешние. Версия ядра не меняется: для отката загрузите нужный файл в «Обновления → Файлом…».</small>
</div>
