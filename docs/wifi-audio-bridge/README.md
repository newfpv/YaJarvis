# Виртуальные колонки и Wi-Fi Audio Bridge (RFC)

Документ **разделяет то, что уже работает в `main`**, и **проект будущего защищённого API ядра (`wss://`, привязка без постоянного ключа в URL, мгновенный отзыв)**.

> **Статус на сегодня:**
> - **Уже в `main`** (влито через [PR #729](https://github.com/newfpv/YaJarvis/pull/729), заменивший #504): аудиомост для Rust-плагинов, внешний микрофон и объединение виртуальных колонок с физическими в `jarvis/core/src/web/virtual_outputs.rs`.
> - **Доступно сейчас в плагине [`audio-bridge v0.6.0`](https://github.com/Shexovtsoff/yajarvis-plugin-audio-bridge/releases/tag/v0.6.0):** legacy-транспорт `ws://<speaker-host>:8095/ws` (`Authorization: Bearer` или `?token=`) и команды протокола из [`PROTOCOL.md`](./PROTOCOL.md).
> - **Проект будущего API ядра (в `main` пока НЕ добавлен):** маршруты `/api/virtual-speakers/*`, `wss://` на порту панели `:8080`, одноразовые тикеты браузера и привязка `yjvs://pair?...`. Референсный прототип вынесен в отдельную ветку [`feat/virtual-speakers-wss`](https://github.com/Shexovtsoff/YaJarvis/tree/feat/virtual-speakers-wss).

## 1. Зачем это нужно

- **Виртуальная колонка на любом устройстве:** ПК, телефон, браузер или лёгкий тонкий клиент (в перспективе ESP32-S3 и др.) подключается к Станции по локальной сети как дополнительная колонка и удалённый микрофон Джарвиса.
- **Участие в мультируме:** виртуальные устройства отображаются в общем селекторе вывода (`Вывод` / `set_output`) рядом с физическими Яндекс Станциями (группы, порядок, иконки, `clock_sync`).
- **Удалённый микрофон и выбор маршрута ответа:** `self` / `station` / `both` / `all`, с ducking и блокировкой канала на время чужого диалога.
- **Обратный поток (звук с телефона и ПК на колонку):** по тому же соединению устройства передают звук обратно на Станцию (с мультирумом, стереопарой, эквалайзером, остановкой с физической колонки и защитой от эхо-петли).

## 2. Актуальный контракт виртуальных выходов в `main` (`virtual_outputs.rs`)

После [PR #729](https://github.com/newfpv/YaJarvis/pull/729) ядро обменивается с плагином виртуальных колонок методами RPC **`audio.outputs`** и **`audio.set_virtual`** (таймаут `3 с`, файл `jarvis/core/src/web/virtual_outputs.rs`).

### Снимок `audio.outputs` (и ответ `audio.set_virtual`)
Ядро ожидает **`outputs`**, **`active_node_ids`**, **`active_local`** и опционально `sync_buffer_ms` (по умолчанию `260`):

```json
{
  "outputs": [
    {
      "kind": "node",
      "group": "virtual",
      "id": "node:vs_desk",
      "node_id": "vs_desk",
      "online": true,
      "label": "ПК",
      "sub": "",
      "icon": "pc"
    }
  ],
  "active_node_ids": ["vs_desk"],
  "active_local": false,
  "sync_buffer_ms": 260
}
```

Правила валидации в `virtual_outputs.rs`:
- Учитываются только узлы с `online: true` и `kind: "node"` (или `group: "virtual"`).
- Для каждого узла проверяются `node_id` (непустой, `<= 75` символов, без пробелов по краям и управляющих символов) и строгое совпадение **`id == "node:<node_id>"`**.
- Дубликаты `node_id` отбрасываются, максимум `64` виртуальных узла.
- `active_node_ids` фильтруется по найденным `online`-узлам; если активных виртуальных узлов не осталось, `active_local` автоматически становится `true`.

### Переключение `audio.set_virtual`: подтверждение и откат

```mermaid
sequenceDiagram
    participant Core as "Ядро (virtual_outputs.rs)"
    participant Plugin as "Плагин / хаб виртуальных колонок"
    participant Phys as "Физический выход (группа / BT)"

    Core->>Plugin: "audio.outputs"
    Plugin-->>Core: "{ outputs, active_node_ids, active_local, sync_buffer_ms }"
    Note over Core: "Сохраняет предыдущее состояние bridge.state"
    Core->>Plugin: "audio.set_virtual { local, has_physical_peers, node_ids }"
    Plugin-->>Core: "Подтверждение (снимок с обновлёнными active_node_ids и active_local)"
    alt "Ответ false / { ok: false } / не совпали active_node_ids или active_local"
        Core-->>Core: "Ошибка — физические выходы НЕ меняются"
    else "Плагин подтвердил новый выбор"
        Core->>Phys: "Переключение группы / Bluetooth"
        alt "Сбой физического выхода"
            Core->>Plugin: "audio.set_virtual (откат к старым local, has_physical_peers, node_ids)"
            alt "Откат не удался"
                Core-->>Core: "Ошибка: «Не удалось вернуть прежние выходы...»"
            end
        end
    end
```

Ключевые моменты из `Outputs::switch`:
1. Если в запросе есть `node_ids` либо раньше были активны виртуальные узлы, ядро **сначала** отправляет `audio.set_virtual { local, has_physical_peers, node_ids }` и ждёт подтверждения.
2. Если ответ не содержит обновлённый массив `outputs`, ядро дополнительно вызывает `audio.outputs`.
3. Сверка: отсортированный `after["active_node_ids"]` обязан совпасть с `request["node_ids"]`, а при непустом списке `after["active_local"]` обязан совпасть с `request["local"]`. При несовпадении, `false` или `{ "ok": false }` физические выходы не трогаются.
4. При ошибке переключения физического выхода ядро пытается вернуть старый выбор виртуальных узлов тем же вызовом `audio.set_virtual`; если откат тоже не подтверждён — возвращает ошибку пользователю.

## 3. Проект будущего защищённого API ядра (`/api/virtual-speakers/*`)

> **Важно:** в `main` перечисленных ниже маршрутов **пока нет** — это проект для переноса транспорта виртуальных колонок в ядро.

### Транспорт: `wss://` на порту панели (`:8080`)
- Используется существующий TLS-слой `jarvis/core/src/web/tls.rs` (ECDSA P-256 `panel-tls.crt` / `panel-tls.key`, SHA-256 отпечаток `fp`, срок `790` дней).
- Будущий маршрут: `GET /api/virtual-speakers/ws` (`axum` с фичей `"ws"`).
- Проверка `Option<axum::Extension<tls::IsHttps>>` (как в `web/state.rs`): незашифрованный `ws://` отклоняется с **`426 Upgrade Required`**.
- `guard` в `web/mod.rs` ограничивает доступ домашней сетью (`lan_only: true`).

### Подключение браузера без постоянного ключа в адресе
- Постоянный ключ в `?token=...` **запрещён** (`400 Bad Request`).
- При выполненном входе в панель используется `HttpOnly; SameSite=Strict; Secure` cookie `jarvis_session_s`.
- Для отдельной вкладки / гостевого браузера владелец выпускает одноразовый тикет на `60 с` (`POST /api/virtual-speakers/nodes/{id}/ticket`), браузер обменивает его **в теле POST** на `POST /api/virtual-speakers/ws-session` → получает `HttpOnly; SameSite=Strict; Secure` cookie `vs_session` (`Path=/api/virtual-speakers/ws`) и открывает чистый `wss://<speaker-host>:8080/api/virtual-speakers/ws`.
- При upgrade проверяется `Origin == "https://<Host>"` (защита от CSWSH → иначе `403 Forbidden`).

### Привязка новых устройств (QR-код или строка для ПК / ESP32-S3)
В QR-коде **нет постоянного ключа** — только адрес, отпечаток сертификата `fp` и одноразовый код (`TTL 120 с`):
```json
{ "v": 1, "host": "speaker.local:8080", "fp": "AA:BB:...", "code": "<одноразовый_код>" }
```
Для устройств без камеры (ПК, ESP32-S3) отдаётся та же строка `yjvs://pair?host=speaker.local:8080&fp=...&code=...`.
- **Android / Windows:** проверяют `SHA-256(cert_der) == fp`, делают `POST /api/virtual-speakers/pair`, сохраняют `{ fp, node_id, token }`.
- **ESP32-S3:** получает `{ host, fp, code }` при первой настройке, проверяет `SHA-256(cert_der) == fp` в `mbedTLS` и хранит `{ fp, node_id, token }` в NVS. После handshake AES-128/192/256 ускоряется аппаратно (CPU обычно `< 10%`); по памяти `mbedTLS` + `esp_websocket_client` требуют `~45–70 КБ` heap (`CONFIG_MBEDTLS_SSL_MAX_CONTENT_LEN = 4096/2048`, `DYNAMIC_BUFFER`, PSRAM при наличии).

### Мгновенный отзыв доступа
В `virtual-speakers.json` (`0600`) хранятся только `token_hash` (SHA-256) и `token_hint` (4 символа):
- `POST /api/virtual-speakers/nodes/{id}/revoke` — отключает узел, чистит тикеты/сессии, закрывает WS кодом **`4003` (`revoked`)**.
- `POST /api/virtual-speakers/nodes/{id}/rotate` — меняет `token_hash`, разрывает старые подключения (`4003`).
- `POST /api/virtual-speakers/revoke-all` — повышает `generation`, разрывает все активные сессии и WS (`4003`).
- При ротации TLS-сертификата клиенты со старым закреплённым `fp` намеренно отказываются подключаться и просят повторную привязку.

## 4. Минимальный пример

### Браузер (будущий `wss://`-API, без ключа в URL)
```js
if (ticket) {
  const r = await fetch("/api/virtual-speakers/ws-session", {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify({ ticket }),
  });
  if (!r.ok) throw new Error("Тикет недействителен или истёк");
}
const ws = new WebSocket(`wss://${location.host}/api/virtual-speakers/ws`);
ws.addEventListener("close", (e) => {
  if (e.code === 4003) console.log("Доступ отозван на колонке");
});
```

### Прототип в отдельной ветке
В ветке [`feat/virtual-speakers-wss`](https://github.com/Shexovtsoff/YaJarvis/tree/feat/virtual-speakers-wss) добавлен модуль `jarvis/core/src/web/virtual_speakers.rs` (`wss://`, тикеты, QR/код привязки, отзыв `4003`, `outputs_snapshot()` в формате `virtual_outputs.rs`).

## 5. Задержки (фактическое состояние)

- **Входящая трансляция (`media_in`: телефон/ПК → колонка):** по **субъективной оценке на слух — примерно ~30 мс** (инструментальный замер не проводился). В плагине очередь до `32` кадров по `20 мс` (`640 мс` макс., подрезка backlog `> 12` → `4` кадра), heartbeat `music.state` раз в `2 с`, idle-таймаут `15 с`.
- **Вывод на виртуальные колонки (колонка → клиент):** выше из-за `sync_buffer_ms` (`260 мс` по умолчанию в `virtual_outputs.rs`, `310 мс` в нашем тесте) и буфера клиента (`200 мс` в Android `AudioTrack`). В нативном порте стоит обходить `sync_buffer_ms`, когда активна только одна виртуальная колонка.

## 6. История и связанные PR

| PR / репозиторий | Статус | Что внутри |
|---|---|---|
| [PR #240](https://github.com/newfpv/YaJarvis/pull/240) | closed | **Исходный PR:** виртуальные колонки (натив мультирума) и `audio.bridge` |
| [PR #239](https://github.com/newfpv/YaJarvis/pull/239), [PR #402](https://github.com/newfpv/YaJarvis/pull/402) | closed | Мультирум 3+, стереопара, порядок и иконки виртуальных устройств |
| [PR #504](https://github.com/newfpv/YaJarvis/pull/504) | closed | Предшествующее предложение ядровых хуков (заменено PR #729) |
| [PR #729](https://github.com/newfpv/YaJarvis/pull/729) | merged | **Уже в `main`:** аудиомост для Rust-плагинов, виртуальные колонки (`virtual_outputs.rs`) и внешний микрофон |
| [PR #708](https://github.com/newfpv/YaJarvis/pull/708) | open | Скрытие пассивных приёмников из списка плееров, поиска и выбора по умолчанию |
| `feat/virtual-speakers-wss` | branch | Прототип будущего API `/api/virtual-speakers/*` (`wss://`, тикеты, QR/код, отзыв `4003`) |
| [`audio-bridge v0.6.0`](https://github.com/Shexovtsoff/yajarvis-plugin-audio-bridge/releases/tag/v0.6.0) | release | Текущий рабочий плагин (legacy `ws://:8095`) |
| [`yajarvis-hub v0.2.1`](https://github.com/Shexovtsoff/yajarvis-hub/releases/tag/v0.2.1) | release | Android-клиент (виртуальная колонка, микрофон, трансляция звука телефона) |
| [`yajarvis-hub-pc v0.4.1`](https://github.com/Shexovtsoff/yajarvis-hub-pc/releases/tag/v0.4.1) | release | Windows-клиент (виртуальная колонка, WakeWord/VAD, кнопка «Звук с ПК») |
| [`PROTOCOL.md`](./PROTOCOL.md) | в этом PR | Спецификация бинарных кадров, команд плагина и проекта будущего API |
