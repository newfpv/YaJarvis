<script>
  import styles from "./SpeakerDiscovery.module.css";

  let { api, sshHint, onSelect } = $props();
  let speakers = $state.raw([]);
  let scanStatus = $state("");
  let scanning = $state(false);
  let checking = $state(false);
  let manualOpen = $state(false);
  let transport = $state("adb");
  let address = $state("");
  let sshUser = $state("root");
  let sshKey = $state("");
  let sshPassword = $state("");

  $effect(() => {
    const hint = $sshHint;
    if (!hint) return;
    manualOpen = true;
    transport = "ssh";
    address = `${hint.ip}:${hint.port || 2222}`;
    if (!sshUser) sshUser = "root";
  });

  async function scan() {
    scanning = true;
    speakers = [];
    scanStatus = "Ищу колонки в домашней сети…";
    try {
      const result = await api("GET", "/api/scan");
      speakers = result.speakers || [];
      scanStatus = speakers.length
        ? `Найдено: ${speakers.length}`
        : "Введите IP колонки, если она ещё не подключена по ADB.";
    } catch (error) {
      scanStatus = error.message;
    } finally {
      scanning = false;
    }
  }

  function attachConn(speaker, conn) {
    return { ...speaker, _conn: conn };
  }

  async function checkAddress(event) {
    event.preventDefault();
    if (checking) return;

    const conn = transport === "ssh"
      ? {
          ip: address.trim(),
          transport: "ssh",
          ssh_user: sshUser.trim() || "root",
          ssh_key: sshKey.trim(),
          ssh_password: sshPassword,
        }
      : {
          ip: address.trim(),
          transport: "adb",
        };
    checking = true;
    try {
      const speaker = await api("POST", "/api/check", conn);
      if (speaker.transport === "ssh" && speaker.adb_address) conn.ip = speaker.adb_address;
      onSelect(attachConn(speaker, conn));
    } catch (error) {
      alert(error.message);
    } finally {
      checking = false;
    }
  }

  function needsSsh(speaker) {
    return Boolean(speaker.android && !speaker.root && speaker.ssh_port);
  }

  function speakerDetails(speaker) {
    const details = [speaker.adb_address ?? speaker.ip];
    if (speaker.free_mb) details.push(`свободно ${speaker.free_mb} МБ`);
    if (speaker.ram_mb) details.push(`${speaker.ram_mb} МБ памяти`);
    return details.join(" · ");
  }
</script>

<div class="step-body">
  <span class="eyebrow">Начнём знакомство</span>
  <h1>Найдём вашу<br> Станцию.</h1>
  <p class="lead">Выберите Станцию. Голос, музыку и умный дом настроим после установки.</p>
  <div class={styles.prerequisite}>
    <span class={styles.statusDot}></span>
    <p>
      Нужна колонка с root-доступом и ADB в той же сети, что и компьютер. Если на компьютере нет ADB,
      установщик скачает его с сайта Google. Продолжая, вы принимаете
      <a href="https://developer.android.com/studio/terms" target="_blank" rel="noopener noreferrer">условия Android SDK</a>
      для этой загрузки.
    </p>
  </div>

  <p class={styles.scanStatus} role="status" aria-live="polite" hidden={!scanStatus}>
    {#if scanning}
      <span class={styles.radar} aria-hidden="true"><i></i><i></i></span>
    {/if}
    {scanStatus}
  </p>
  <div>
    {#each speakers as speaker, index}
      <button
        type="button"
        class={[styles.speaker, speaker.problems?.length && !needsSsh(speaker) && styles.unavailable]}
        style:--i={index}
        onclick={() => onSelect(attachConn(speaker, { ip: speaker.adb_address ?? speaker.ip, transport: speaker.transport || "adb" }))}
        disabled={checking}
      >
        <span class={[styles.ring, speaker.installed && styles.installed]} aria-hidden="true"></span>
        <span class={styles.speakerDetails}>
          <b>{speaker.model || "Колонка"}</b>
          <small>{speakerDetails(speaker)}</small>
        </span>
        {#if needsSsh(speaker)}
          <span class={[styles.badge, styles.ssh]}>через SSH :{speaker.ssh_port}</span>
        {:else if speaker.problems?.length}
          <span class={[styles.badge, styles.unsupported]}>не подходит</span>
        {:else if speaker.installed}
          <span class={[styles.badge, styles.installed]}>Джарвис {speaker.installed}</span>
        {:else}
          <span class={[styles.badge, styles.ready]}>можно ставить</span>
        {/if}
        <span class={styles.arrow} aria-hidden="true">→</span>
      </button>
    {/each}
  </div>

  <details class={styles.manual} bind:open={manualOpen}>
    <summary>Указать адрес вручную (ADB или SSH для Android)</summary>
    <div style="display:flex;gap:8px;margin-top:10px;">
      <button
        type="button"
        class={["btn", transport === "adb" ? "accent" : "ghost"]}
        onclick={() => (transport = "adb")}
      >ADB</button>
      <button
        type="button"
        class={["btn", transport === "ssh" ? "accent" : "ghost"]}
        onclick={() => (transport = "ssh")}
      >SSH (Android root)</button>
    </div>
    <form class={styles.addressForm} onsubmit={checkAddress}>
      <div class={styles.addressRow}>
        <input
          type="text"
          placeholder={transport === "ssh" ? "192.168.1.50:2222" : "192.168.1.50:5556"}
          aria-label="Адрес колонки"
          bind:value={address}
        >
        <button class="btn" type="submit" disabled={checking}>Проверить</button>
      </div>
      {#if transport === "ssh"}
        <div class={styles.sshFields}>
          <input type="text" placeholder="root" aria-label="Пользователь SSH" bind:value={sshUser}>
          <input type="text" placeholder="Путь к ключу (необязательно)" aria-label="Путь к SSH-ключу" bind:value={sshKey}>
        </div>
        <input
          type="password"
          autocomplete="off"
          placeholder="Пароль SSH (необязательно, если используется ключ)"
          aria-label="Пароль SSH"
          bind:value={sshPassword}
        >
      {/if}
    </form>
    <p class="hint">
      {#if transport === "ssh"}
        Без порта мастер проверит 2222 и 22. Для Станции 1 можно сразу ввести IP:22. Если поле ключа пустое,
        OpenSSH автоматически использует ключ из ~/.ssh/.
      {:else}
        IP есть в приложении «Дом с Алисой» → колонка → «Информация об устройстве».
        Порт указывайте через двоеточие. По умолчанию используется 5555.
      {/if}
    </p>
  </details>
  <a class={styles.helpLink} href="https://hackalice.me/" target="_blank" rel="noopener noreferrer">
    Как подготовить колонку <span aria-hidden="true">↗</span>
  </a>
</div>
<div class="step-footer">
  <button class="btn accent wide" type="button" onclick={scan} disabled={scanning}>
    Найти колонки в сети <span aria-hidden="true">→</span>
  </button>
</div>
