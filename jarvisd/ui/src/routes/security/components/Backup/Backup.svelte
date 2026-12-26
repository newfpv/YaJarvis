<script>
  import { toast, upload, waitRestart } from "#helpers/core.js";
  import { showGate } from "#state/panelState.js";

  const controller = new AbortController();
  const { signal } = controller;
  let busy = $state("");
  let picker = $state();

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
    if (!confirm("Восстановить настройки, память и данные плагинов из бэкапа? Версия ядра при этом не меняется (для отката версии загрузите файл в «Обновления → Файлом…»). Текущие настройки будут заменены, а ключи и токены останутся те, что уже есть на колонке. Джарвис перезапустится.")) {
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
  <button id="backup-download" class="btn" type="button" disabled={!!busy} onclick={downloadBackup}>
    {busy === "download" ? "Собираю…" : "Скачать"}
  </button>
  <small>Настройки, ассистенты, память и данные плагинов в одном .zip. Ключи и токены в копию не входят и остаются на колонке.</small>
</div>
<div class="f">
  <label for="backup-restore">Восстановить из файла</label>
  <button id="backup-restore" class="btn" type="button" disabled={!!busy} onclick={() => picker.click()}>
    {busy === "restore" ? "Восстанавливаю…" : "Выбрать .zip"}
  </button>
  <input bind:this={picker} type="file" accept=".zip,application/zip" hidden disabled={!!busy} onchange={restoreBackup}>
  <small>Текущие настройки заменятся, а ключи и токены из архива не импортируются. Джарвис перезапустится. Бэкап не меняет версию ядра — для отката загрузите нужный файл в «Обновления → Файлом…».</small>
</div>
