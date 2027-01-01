# Протокол WebSocket виртуальных колонок (`audio-bridge` / нативный RFC ядра)

Спецификация для реализации клиентов виртуальной колонки (браузер, Android, Windows, ESP32-S3 и т.д.).

## 1. Статус контрактов, подключение и аутентификация

> **Важно:** в документе явно разделены два слоя:
> - **Доступно сейчас** в `main` ([PR #729](https://github.com/newfpv/YaJarvis/pull/729)) и плагине `audio-bridge v0.6.0`:
>   - RPC между ядром и плагином виртуальных колонок (`jarvis/core/src/web/virtual_outputs.rs`): `audio.outputs` и `audio.set_virtual` (таймаут `3 с`), формат снимка описан в [`README.md`](./README.md).
>   - Legacy-транспорт плагина `audio-bridge v0.6.0`: отдельный `ws://<host>:8095/ws` (health-check `GET /health`) с `Authorization: Bearer <token>` или `?token=<token>`.
> - **Проект будущего API ядра (в `main` пока отсутствует):** маршруты `/api/virtual-speakers/*`, описанные ниже.

### Проект защищённого API ядра (`wss://` на порту панели `:8080`, в `main` пока нет)

- **Защищённый транспорт:** `wss://<speaker-host>:8080/api/virtual-speakers/ws` — работает поверх существующего TLS-слоя панели (`jarvis/core/src/web/tls.rs`, самоподписанный ECDSA P-256 сертификат с SHA-256 отпечатком `fp`). Незашифрованный `ws://` отклоняется с `426 Upgrade Required`.
- **Ограничение сети:** при `lan_only: true` (по умолчанию) принимаются только адреса loopback, RFC1918 и link-local (IPv4/IPv6).
- **Защита браузера (без постоянного ключа в URL):**
  - Query-параметр `?token=<постоянный_ключ>` **запрещён** (`400 Bad Request`).
  - Вариант 1 (вход в панель выполнен): используется `HttpOnly; SameSite=Strict; Secure` cookie панели `jarvis_session_s`.
  - Вариант 2 (отдельная вкладка / гостевой браузер): владелец выпускает одноразовый тикет на `60 с` (`POST /api/virtual-speakers/nodes/{id}/ticket`), браузер один раз обменивает его **в теле POST JSON** на `POST /api/virtual-speakers/ws-session` → получает `HttpOnly; SameSite=Strict; Secure` cookie `vs_session` (`Path=/api/virtual-speakers/ws`), после чего открывает чистый `wss://<speaker-host>:8080/api/virtual-speakers/ws`.
  - Обязательная проверка заголовка **`Origin`** при upgrade (совпадает с `https://<Host>`, защита от CSWSH → иначе `403 Forbidden`).
- **Нативные клиенты (Android, Windows, ESP32-S3):**
  - При первой привязке владелец создаёт одноразовый код (`POST /api/virtual-speakers/pair-code`, TTL `120 с`) в виде **QR-кода** (`{"v":1,"host":"speaker.local:8080","fp":"...","code":"..."}`) или **строки для вставки** (`yjvs://pair?host=...&fp=...&code=...`).
  - Клиент проверяет `SHA-256(cert_der) == fp`, делает `POST /api/virtual-speakers/pair` и получает личный `node_id` + `token` (на колонке хранится только SHA-256 хэш `token_hash` и последние 4 символа `token_hint`).
  - Все последующие подключения: `wss://<speaker-host>:8080/api/virtual-speakers/ws` с проверкой закреплённого `fp` и заголовком `Authorization: Bearer <token>`.
- **Отзыв доступа (мгновенно):**
  - `POST /api/virtual-speakers/nodes/{id}/revoke` — отключает узел, удаляет его тикеты/сессии и сразу закрывает открытый WebSocket кодом **`4003` (`revoked`)**.
  - `POST /api/virtual-speakers/nodes/{id}/rotate` — меняет `token_hash` и разрывает старые подключения (`4003`).
  - `POST /api/virtual-speakers/revoke-all` — повышает `generation` и разрывает все активные подключения и сессии.
- **Ошибки handshake:** `426` (не HTTPS), `403` (неверный `Origin` или не локальный IP), `400` (`?token=` в URL), `401` (нет/неверная авторизация или отозванный узел).
- **Лимиты фреймов:** `max_message_size = 64 КБ`, `max_frame_size = 64 КБ`, `TCP_NODELAY = true`.
- **Повторное подключение того же узла** завершает предыдущее соединение этого узла (`4003`).

---

## 2. Бинарные аудиофреймы (PCM `s16le`)

### Базовый заголовок (8 байт, little-endian)

| Смещение | Тип | Поле | Описание |
|---:|---|---|---|
| `0` | `u8` | `kind` | `0x01` — голос Джарвиса (`voice`), `0x02` — музыка (`music`), `0x03` — системный сигнал (`cue`), `0x10` — микрофон клиента (`mic`), `0x11` — входящий медиапоток с клиента на колонку (`media_in`) |
| `1` | `u8` | `flags` | Битовая маска (см. ниже) |
| `2` | `u8` | `channels` | `1` (моно) или `2` (стерео, чередование `L, R`) |
| `3` | `u8` | `reserved` | Всегда `0` |
| `4..6` | `u16 LE` | `rate` | Частота дискретизации: `8000`, `16000`, `22050`, `24000`, `32000`, `44100` или `48000` Гц |
| `6..8` | `u16 LE` | `seq` | Порядковый номер пакета (`0..65535`, с переполнением) |

### Расширенный заголовок с меткой времени (16 байт, только downlink)

Если в `flags` выставлен бит `0x02` (`FLAG_TIMESTAMPED`), сразу после 8-байтного заголовка идут ещё **8 байт**:

| Смещение | Тип | Поле | Описание |
|---:|---|---|---|
| `8..16` | `i64 LE` | `at_us` | Целевое время воспроизведения в микросекундах по часам ядра (`core_us`) |
| `16..` | `[u8]` | `pcm` | Сырые сэмплы `i16 LE` |

Если бит `0x02` не выставлен, PCM начинается со смещения `8`.

### Флаги (`flags`)

- **Downlink (колонка → клиент):**
  - `0x01` (`FLAG_STREAM_START`) — первый пакет нового потока (сигнал сбросить старый курсор буфера).
  - `0x02` (`FLAG_TIMESTAMPED`) — присутствует 8-байтный timestamp `at_us` (используется при синхронном воспроизведении на нескольких колонках).
- **Uplink (клиент → колонка, `kind = 0x10` — микрофон):**
  - Обязательные параметры: `channels = 1`, `rate = 16000`, формат `PCM s16le` (типичный чанк — `20 мс` = `320` сэмплов = `640` байт PCM + 8 байт заголовка).
  - **Важно:** плагин **не** активирует диалог по громкости/интенсивности (`RMS`). Кадры микрофона пересылаются в ядро **только** при активном диалоге, начатом командой `trigger` с этого же узла (`active_dialog_node == node_id`).
- **Uplink (клиент → колонка, `kind = 0x11` — медиапоток / звук ПК):**
  - Рекомендуемый формат: `channels = 2`, `rate = 48000`, `PCM s16le` (`20 мс` = `960` стереокадров = `3840` байт PCM + 8 байт заголовка). Другие валидные частоты/моно пересэмплируются на стороне плагина.
  - Работает только при включённой настройке `allow_media_in` и после команды `media_in_start`.
  - Проходит через `music.pcm` и `music.state` ядра (поддерживает мультирум, стереопару, Room EQ, Bluetooth A2DP и приглушение под голос). Отправляющий узел автоматически исключается из downlink `KIND_MUSIC` во избежание эхо-петли.

### Ограничения размера PCM
- `pcm.len() > 0` и `pcm.len() <= 32768`.
- Выравнивание: `pcm.len() % (channels * 2) == 0`.

---

## 3. Что идёт локально, а что — через `audio-bridge`

| Действие на виртуальной колонке | Куда идёт | Как работает |
|---|---|---|
| Громкость **− / +** (короткое нажатие) | **Локально в клиенте** | Меняет громкость воспроизведения только на самой виртуальной колонке (`GainNode` / системный микшер) |
| **Mute** («Звук») | **Локально в клиенте** | Глушит только вывод виртуальной колонки |
| **Play / Pause** (кнопка ▶ / ‖) | **Через `audio-bridge`** | `{"type": "media", "action": "play_pause"}` — отправляет `play_pause` в ядро без автоматической смены устройства вывода |
| **− (долгое нажатие)** | **Через `audio-bridge`** | `{"type": "media", "action": "prev"}` — предыдущий трек (если поддерживается активным плеером) |
| **+ (долгое нажатие)** | **Через `audio-bridge`** | `{"type": "media", "action": "next"}` — следующий трек |
| **Джарвис (✦)** | **Через `audio-bridge`** | `{"type": "trigger", "reply_target": "self"}`. Активирует диалог на ядре и привязывает микрофон и голосовой маршрут ответа к этому узлу (музыкальный маршрут не меняется) |
| **Остановка Джарвиса** | **Через `audio-bridge`** | `{"type": "cancel"}` — отменяет текущий диалог и снимает `active_dialog_node` |
| **Приглушение музыки (ducking)** | **Локально в клиенте** | Во время `voice` / `listening` / `thinking` / `speaking` музыкальная шина плавно приглушается (в веб-клиенте — до `0.22`) |

> Примечание по `prev`: актуальный внешний плагин YouTube `v1.1.17` пока не реализует команду `prev` (возвращает `"Неизвестная команда плеера"`).

---

## 4. Текстовые JSON-сообщения

### От клиента к плагину (uplink)

- **Активация Джарвиса (`trigger`):**
  ```json
  { "type": "trigger", "reply_target": "self" }
  ```
  `reply_target` (необязательно): `"self"` | `"station"` | `"both"` | `"all"`.
- **Отмена диалога (`cancel`):**
  ```json
  { "type": "cancel" }
  ```
- **Управление плеером (`media`):**
  ```json
  { "type": "media", "action": "play_pause" }
  ```
  Допустимые `action`: `"play_pause"`, `"next"`, `"prev"`.
- **Конфигурация сессии (`config`):**
  ```json
  { "type": "config", "reply_target": "self", "mic_mode": "jarvis" }
  ```
- **Выбор устройств вывода музыки (`set_output`):**
  - Один пресет: `{ "type": "set_output", "target": "station" }` (`"station"` | `"all"` | `"node:<id>"` | `"house:<id>"`)
  - Переключить одну галочку: `{ "type": "set_output", "toggle": "node:<id>" }`
  - Точный список: `{ "type": "set_output", "targets": ["station", "house:<id>", "node:<id>"] }`
  - Стереопара (передаётся в ядро): `{ "type": "set_output", "stereo": { "partner_id": "<id>", "side": "left" } }` (`"left"` | `"right"` | `"both"` | `"off"`)
  - Синхронизация громкости: `{ "type": "set_output", "sync_volume": true }`
  - Выход ведомой колонки из группы: `{ "type": "set_output", "leave_follower": true }`
- **Проверить доступность микрофона (`get_mic_status`):**
  ```json
  { "type": "get_mic_status" }
  ```
- **Запросить список колонок (`get_outputs`):**
  ```json
  { "type": "get_outputs" }
  ```
- **Синхронизация часов (`clock_sync`):**
  ```json
  { "type": "clock_sync", "seq": 1, "c0": 123456789 }
  ```
  `c0` — локальное монотонное время клиента в микросекундах.
- **Heartbeat (`ping`):**
  ```json
  { "type": "ping" }
  ```
- **Управление входящим медиапотоком (`media_in_start` / `media_in_meta` / `media_in_stop`):**
  - Начать приём: `{ "type": "media_in_start", "title": "Звук с «ПК»", "artist": "Системный звук" }`
  - Обновить метаданные: `{ "type": "media_in_meta", "title": "...", "artist": "..." }`
  - Остановить приём: `{ "type": "media_in_stop" }`

### От плагина к клиенту (downlink)

- **Приветствие (`hello`)** — отправляется сразу после успешного handshake:
  ```json
  {
    "type": "hello",
    "node_id": "dev_a1b2c3d4",
    "name": "Компьютер",
    "allow_speaker": true,
    "allow_mic": true,
    "default_reply": "self",
    "mic_mode_default": "raw",
    "effective_mic_mode": "jarvis",
    "delay_ms": 0,
    "sync_buffer_ms": 260,
    "core_us": 987654321,
    "music_playing": false,
    "in_dialog": false,
    "outputs": { "...": "..." },
    "audio": {
      "voice_format": "pcm_s16le",
      "music_rate": 48000,
      "music_channels": 2,
      "mic_rate": 16000,
      "mic_channels": 1
    }
  }
  ```
- **Ответ на синхронизацию часов (`clock_sync`):**
  ```json
  { "type": "clock_sync", "seq": 1, "c0": 123456789, "s_us": 987654999, "delay_ms": 0, "buffer_ms": 260 }
  ```
  Смещение часов считается по NTP-формуле (при времени приёма `c1`): `offset ≈ s_us - (c0 + c1) / 2`, целевое локальное время воспроизведения пакета `at_us`: `at_local = at_us - offset + delay_ms * 1000`.
- **Обновление списка колонок (`outputs`):** рассылается всем клиентам при любых изменениях состава, стереопары или маршрута.
- **Статус микрофона (`mic_status`):** `{"type": "mic_status", "available": true | false, "busy": true | false, "in_dialog": true | false, "active_node_id": "..." | "station" | null, "by_name": "..." | null}`.
- **Канал занят (`busy`):** отправляется в ответ на `trigger` / `cancel` от другого узла во время чужого диалога: `{"type": "busy", "reason": "dialog_active", "by_node_id": "...", "by_name": "...", "message": "..."}`.
- **Состояние диалога (`state`):** `{"type": "state", "dialog": "listening" | "thinking" | "speaking" | "ended", "busy": true | false, "active_node_id": "..." | null, "by_name": "..." | null}`. При `dialog: "ended"` (`busy: false`) микрофон снова свободен.
- **Состояние музыки (`music`):** `{"type": "music", "playing": true | false}`.
- **Ошибка (`error`):** `{"type": "error", "message": "..."}`.
- **Heartbeat (`pong`):** `{"type": "pong"}`.
- **Статус входящего медиапотока (`media_in`):** `{"type": "media_in", "active": true | false, "allowed": true | false, "node_id": "..." | null, "by_name": "..." | null, "title": "...", "artist": "..."}`. Также передаётся в `hello` и `/health`.
- **Остановка трансляции со стороны колонки (`media_in_control`):** `{"type": "media_in_control", "action": "stop", "reason": "stop" | "pause" | "disabled" | "timeout"}`.
