# Виртуальные колонки и Wi-Fi Audio Bridge (наработки для ядра YaJarvis)

Документ описывает **концепцию виртуальных колонок, модель безопасности (`wss://`, привязка без постоянного ключа в URL, мгновенный отзыв), стыковку с [PR #504](https://github.com/newfpv/YaJarvis/pull/504)** и рабочий прототип в ветке [`feat/virtual-speakers-wss` (`da322047`)](https://github.com/Shexovtsoff/YaJarvis/tree/feat/virtual-speakers-wss).

## 1. Зачем это нужно

- **Виртуальная колонка на любом устройстве:** ПК, телефон, браузер или лёгкий нативный тонкий клиент (в перспективе ESP32-S3 и др.) подключается к Станции по локальной сети как дополнительная колонка и удалённый микрофон Джарвиса — без покупки ещё одной физической колонки.
- **Участие в мультируме:** виртуальные устройства отображаются в общем селекторе вывода (`Вывод` / `set_output`) рядом с физическими Яндекс Станциями (группы, порядок, иконки, `clock_sync`).
- **Удалённый микрофон и выбор маршрута ответа:** `self` / `station` / `both` / `all`, с ducking и блокировкой канала на время чужого диалога.
- **Обратный поток (звук с телефона и ПК на колонку):** по тому же соединению устройства передают звук обратно на Станцию (с мультирумом, стереопарой, эквалайзером, приглушением под голос, остановкой с физической колонки и защитой от эхо-петли).

## 2. Защищённое соединение, привязка и отзыв доступа

### Транспорт: `wss://` на существующем порту панели (`:8080`)
В ядре уже есть TLS-слой (`jarvis/core/src/web/tls.rs`, определение `ClientHello 0x16`, ECDSA P-256 `panel-tls.crt` / `panel-tls.key`, SHA-256 отпечаток `fp`, срок `790` дней).
- WebSocket виртуальных колонок вешается **на тот же порт `:8080`**: `GET /api/virtual-speakers/ws` (в `jarvis/core/Cargo.toml` включается фича `"ws"` у `axum`).
- Проверка `Option<axum::Extension<tls::IsHttps>>` (как в `web/state.rs`): незашифрованный `ws://` отклоняется с **`426 Upgrade Required`**.
- `guard` в `web/mod.rs` автоматически ограничивает доступ домашней сетью (`lan_only: true`).

### Подключение браузера без постоянного ключа в адресе
Постоянный ключ в query-строке (`?token=...`) **запрещён** (`400 Bad Request`).
1. **Если пользователь уже вошёл в панель:** используется существующая `HttpOnly; SameSite=Strict; Secure` cookie `jarvis_session_s` (`auth::logged_in(&app, &headers, true)`).
2. **Отдельная вкладка / гостевой браузер:** владелец выпускает одноразовый тикет на `60 с` (`POST /api/virtual-speakers/nodes/{id}/ticket`), браузер один раз обменивает его **в теле POST** на `POST /api/virtual-speakers/ws-session` → получает `HttpOnly; SameSite=Strict; Secure` cookie `vs_session` (`Path=/api/virtual-speakers/ws`) и открывает чистый `new WebSocket("wss://<host>:8080/api/virtual-speakers/ws")`.
3. **Защита от CSWSH:** при upgrade проверяется, что `Origin == "https://<Host>"` (иначе `403 Forbidden`).

### Привязка новых устройств (QR-код или строка для ПК / ESP32-S3)
В QR-коде **нет постоянного ключа** — только адрес, отпечаток сертификата `fp` и одноразовый код (`TTL 120 с`):
```json
{ "v": 1, "host": "192.168.1.31:8080", "fp": "AA:BB:...", "code": "<одноразовый_код>" }
```
Для устройств без камеры (ПК, ESP32-S3) возвращается та же строка `yjvs://pair?host=...&fp=...&code=...` (можно вставить прямо в веб-интерфейс/настройки клиента):
- **Android:** сканирует QR → проверяет `SHA-256(cert) == fp` → `POST /api/virtual-speakers/pair` → сохраняет личный `{ fp, node_id, token }` в `SecretStore`.
- **Windows:** вставляет строку привязки (или вводит IP + код и сверяет `fp`) → то же самое.
- **ESP32-S3:** получает `{ host, fp, code }` при первичной настройке, проверяет `SHA-256(cert_der) == fp` в `mbedTLS` и хранит `{ fp, node_id, token }` в NVS.

**Реальная нагрузка TLS на ESP32-S3:** после handshake трафик шифруется аппаратными ускорителями AES-128/192/256 (CPU в установившемся потоке обычно `< 10%`). По памяти `mbedTLS` + `esp_websocket_client` требуют **~45–70 КБ heap**; для экономии рекомендуется `CONFIG_MBEDTLS_SSL_MAX_CONTENT_LEN = 4096` (или `2048`), `CONFIG_MBEDTLS_DYNAMIC_BUFFER = y` и вынос буферов в PSRAM при её наличии.

### Мгновенный отзыв доступа
В `virtual-speakers.json` (`0600`) хранятся только `token_hash` (SHA-256) и `token_hint` (последние 4 символа) — постоянный ключ показывается один раз при создании или ротации:
- `POST /api/virtual-speakers/nodes/{id}/revoke` — отключает узел, чистит тикеты/сессии и сразу разрывает открытый WS кодом **`4003` (`revoked`)**.
- `POST /api/virtual-speakers/nodes/{id}/rotate` — меняет `token_hash`, разрывает старые подключения (`4003`), возвращает новый ключ один раз.
- `POST /api/virtual-speakers/revoke-all` — повышает `generation` (как в `web/auth/sessions.rs`), сбрасывает все тикеты/сессии и закрывает все сокеты (`4003`).
- При ротации TLS-сертификата панели клиенты с закреплённым старым `fp` намеренно отказываются подключаться (отличие от подмены на роутере) и просят повторную привязку.

## 3. Минимальный рабочий пример

### Браузер (~10 строк, без ключа в URL)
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

### Ядро (`jarvis/core/src/web/virtual_speakers.rs`)
Полная минимальная скомпилированная и покрытая юнит-тестами реализация вынесена в ветку **`feat/virtual-speakers-wss`** поверх **PR #504** (`7094b660`):
- `virtual_speakers.rs`: хранилище `virtual-speakers.json` (`0600`), `create_pair_code`, `pair_redeem`, `create_ticket`, `exchange_ticket`, `revoke_node`, `rotate_node`, `revoke_all`, `ws_handler` (`Extension<tls::IsHttps>`, `Origin`, запрет `?token=`, `4003` при отзыве).
- Юнит-тесты проверяют одноразовость кода и тикета, отсутствие открытого ключа на диске, защиту `Origin`, мгновенный `cancel` при `revoke`/`rotate`/`revoke_all` и совместимость `outputs_snapshot()` с PR #504.

## 4. Как это сочетается с [PR #504](https://github.com/newfpv/YaJarvis/pull/504)

Контракт PR #504 не ломается и не дублируется:
- **`audio_tap.rs` (PR #504)** остаётся единственной точкой съёма и маршрутизации (`ChannelRoute { local, tap }`, `voice_route`, `music_route`, `set_routes`, `begin_voice`, `send_voice_pcm`, `send_voice_stop`, `send_music_pcm`, `send_music_stop`, `CAPABILITY_TAP`, `CAPABILITY_OUTPUTS`, `HEADER_LEN = 16`).
- **`web/mod.rs`** (`audio_bridge_outputs`, `apply_bridge_output_command`, `merge_outputs_snapshot`) уже сливает физические колонки, Bluetooth и виртуальные выходы — `VirtualSpeakers::outputs_snapshot()` возвращает совместимый формат `{"nodes": [...]}` и подмешивается в тот же селектор вывода.
- **Переход без поломок:** пока сторонний Rust-плагин работает через UNIX-сокет PR #504 (`audio_tap_open()` / `audio.outputs`), всё продолжает функционировать; при нативном переносе транспорта в ядро используется тот же `ChannelRoute` без второго перехватчика в `audio.rs`.

## 5. Задержки (фактическое состояние)

- **Входящая трансляция (`media_in`: телефон/ПК → колонка):** по **субъективной оценке на слух — примерно ~30 мс** (инструментальный замер не проводился). В референс-плагине очередь до `32` кадров по `20 мс` (`640 мс` макс., подрезка backlog `> 12` → `4` кадра), heartbeat `music.state` раз в `2 с`, idle-таймаут `15 с`.
- **Вывод на виртуальные колонки (колонка → клиент):** выше из-за `sync_buffer_ms` (`310 мс` в тесте для синхронизации с физической колонкой по `at_us` + `clock_sync`) и буфера клиента (`200 мс` в Android `AudioTrack`). В нативном порте стоит обходить `sync_buffer_ms`, когда активна только одна виртуальная колонка, и убрать IPC + base64 (`music.pcm`).

## 6. История и связанные PR

| PR / репозиторий | Статус | Что внутри |
|---|---|---|
| [PR #240](https://github.com/newfpv/YaJarvis/pull/240) | closed | **Исходный PR:** виртуальные колонки (натив мультирума) и `audio.bridge` |
| [PR #239](https://github.com/newfpv/YaJarvis/pull/239), [PR #402](https://github.com/newfpv/YaJarvis/pull/402) | closed | Мультирум 3+, стереопара, порядок и иконки виртуальных устройств |
| [PR #504](https://github.com/newfpv/YaJarvis/pull/504) | open | Ядровые хуки внешнего аудио и микрофона (`audio.tap`, `audio_outputs`) |
| [PR #708](https://github.com/newfpv/YaJarvis/pull/708) | open | Скрытие пассивных приёмников из списка плееров, поиска и выбора по умолчанию |
| `feat/virtual-speakers-wss` | branch | Минимальный рабочий прототип `wss://` + тикеты + QR/код + отзыв поверх PR #504 |
| [`audio-bridge v0.6.0`](https://github.com/Shexovtsoff/yajarvis-plugin-audio-bridge/releases/tag/v0.6.0) | release | Референс-плагин (текущий legacy `ws://:8095`) |
| [`yajarvis-hub v0.2.1`](https://github.com/Shexovtsoff/yajarvis-hub/releases/tag/v0.2.1) | release | Android-клиент (виртуальная колонка, микрофон, трансляция звука телефона) |
| [`yajarvis-hub-pc v0.4.1`](https://github.com/Shexovtsoff/yajarvis-hub-pc/releases/tag/v0.4.1) | release | Windows-клиент (виртуальная колонка, WakeWord/VAD, кнопка «Звук с ПК») |
| [`PROTOCOL.md`](./PROTOCOL.md) | в этом PR | Актуализированная спецификация `wss://`, привязки, отзыва и бинарных кадров |
