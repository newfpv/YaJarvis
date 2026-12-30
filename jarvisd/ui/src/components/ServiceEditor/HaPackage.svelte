<script>
  import { copyText, toast } from "#helpers/core.js";
  import { haPackage, haSecretName, haSlug } from "#helpers/haPackage.js";

  /** room — комната колонки из настроек: из неё имена и id сущностей в Home Assistant. */
  let { room = "" } = $props();
  let open = $state(false);
  let host = $state(typeof window !== "undefined" ? window.location.host : "");
  let https = typeof window !== "undefined" && window.location.protocol === "https:";
  let yaml = $derived(haPackage({ host, https, room }));
  let secret = $derived(haSecretName(haSlug(room, host)));

  function copy() {
    if (!yaml) return;
    copyText(yaml).then(() => toast("Пакет скопирован"), () => toast("Не получилось скопировать", true));
  }
</script>

<div class="row">
  <button type="button" class="btn" aria-expanded={open} onclick={() => (open = !open)}>{open ? "Скрыть пакет" : "Пакет для Home Assistant"}</button>
</div>
{#if open}
  <p class="note">Колонка появится в Home Assistant: состояние, громкость, микрофон, слово активации, кнопки музыки и таймера, команда «сказать». Сохраните текст в <code>config/packages/</code>, в <code>secrets.yaml</code> добавьте строку <code>{secret}: "Bearer ВАШ_ТОКЕН"</code> и перезапустите Home Assistant. Токен в пакет не вписан. Если колонок несколько, задайте каждой свою комнату: id сущностей берутся из комнаты, и у двух колонок с одной комнатой пакеты совпадут. У колонки без комнаты к id добавляется хвост из адреса.</p>
  <div class="f">
    <label for="ha-package-host">Адрес колонки для Home Assistant</label>
    <input id="ha-package-host" type="text" class="code" bind:value={host} placeholder="192.168.1.50:8080" spellcheck="false" autocomplete="off">
  </div>
  {#if yaml}
    <textarea class="code big" readonly spellcheck="false" aria-label="Пакет YAML для Home Assistant" value={yaml}></textarea>
    <div class="row">
      <button type="button" class="btn" onclick={copy}>Скопировать</button>
    </div>
  {:else}
    <p class="note">Укажите адрес как в браузере: IP и порт, например 192.168.1.50:8080.</p>
  {/if}
{/if}
