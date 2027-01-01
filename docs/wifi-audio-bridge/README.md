# Wi-Fi Audio Bridge (нативный RFC для ядра YaJarvis)

Документ собирает проверенные наработки протокола, таймингов, защиты и интеграции **двустороннего аудиопотока по Wi-Fi (WebSocket)** — как более быстрой и качественной альтернативы Bluetooth A2DP для вывода звука с ПК / телефона на Яндекс Станцию и подключения виртуальных колонок/микрофонов.

## 1. Зачем это в ядре

- **Качество выше Bluetooth A2DP**: несжатый **PCM `s16le`, 48 кГц, 2 канала (стерео)**, битрейт **1.536 Мбит/с** (без SBC/AAC/aptX-кодека и потерь качества).
- **Задержка ниже Bluetooth**: живой тест на входящей трансляции (`media_in`: телефон/ПК → колонка) дал **`~30 мс`**.
- **Полная совместимость с аудиопайплайном YaJarvis**: входящий поток проходит через `music.pcm` / `music.state`, поэтому работают стереопара (`L/R`), синхронный мультирум, Room EQ, BT-вывод и приглушение под голос (ducking).
- **Основа для виртуального аудиодрайвера Windows / системного захвата Android**: клиенту достаточно слать 20 мс чанки `48 кГц` стерео `s16le` в один WebSocket.

## 2. Готовые части и ссылки

| Компонент | Ссылка / статус |
|---|---|
| Ядровые хуки (`audio.tap`, `audio_outputs`, внешний микрофон) | [PR #504](https://github.com/newfpv/YaJarvis/pull/504) (открыт) |
| Скрытие пассивных приёмников из «Плееров», поиска и настроек | [`feat/hidden-music-providers`](https://github.com/newfpv/YaJarvis/compare/main...Shexovtsoff:feat/hidden-music-providers) (`5e08be1e`) |
| Референс-плагин `audio-bridge v0.6.0` | [`v0.6.0`](https://github.com/Shexovtsoff/yajarvis-plugin-audio-bridge/releases/tag/v0.6.0) ([`src/ws.rs`](https://github.com/Shexovtsoff/yajarvis-plugin-audio-bridge/blob/v0.6.0/src/ws.rs), [`src/hub.rs`](https://github.com/Shexovtsoff/yajarvis-plugin-audio-bridge/blob/v0.6.0/src/hub.rs), [`src/media_player.rs`](https://github.com/Shexovtsoff/yajarvis-plugin-audio-bridge/blob/v0.6.0/src/media_player.rs)) |
| Клиент Android (`AudioPlaybackCapture`, auto-mute `STREAM_MUSIC`, кнопки громкости) | [`yajarvis-hub v0.2.1`](https://github.com/Shexovtsoff/yajarvis-hub/releases/tag/v0.2.1) |
| Клиент Windows (нативный `WASAPI Loopback` / `Capture` через NAudio) | [`yajarvis-hub-pc`](https://github.com/Shexovtsoff/yajarvis-hub-pc) |
| Полная спецификация кадра и JSON-событий | [`PROTOCOL.md`](./PROTOCOL.md) |

## 3. Архитектура и формат потока

- **Один мультиплексированный WebSocket** (`TCP_NODELAY = true`, лимит кадра/сообщения `64 КБ`):
  - `0x01` — голос Джарвиса (`voice`, downlink)
  - `0x02` — музыка (`music`, downlink)
  - `0x03` — системный сигнал (`cue`, downlink)
  - `0x10` — микрофон клиента (`mic`, uplink, строго `16 кГц` моно `s16le`, `20 мс` = `640` байт)
  - `0x11` — входящий медиапоток (`media_in`, uplink, рекомендовано `48 кГц` стерео `s16le`, `20 мс` = `3840` байт)
- **Заголовок**: `8` байт little-endian (`kind`, `flags`, `channels`, `reserved`, `rate: u16`, `seq: u16`), для downlink с `FLAG_TIMESTAMPED = 0x02` — расширенный `16` байт (`+ at_us: i64`).
- **Стереопоток `media_in`**:
  - `48000 * 2 * 16 = 1 536 000 бит/с` (`1.536 Мбит/с`).
  - `20 мс` = `960` сэмплов/канал = `3840` байт PCM + `8` байт заголовка (`3848` байт на фрейм).
  - При паузах между треками клиент шлёт keepalive-тишину, чтобы не срабатывал idle-таймаут (`15 с`).

## 4. Задержки (измерения и как улучшить нативно)

- **Uplink (`media_in`: ПК / телефон → колонка): `~30 мс`**
  - В референс-плагине: очередь `STREAM_QUEUE_CAP = 32` кадра, подрезка backlog при `> 12` до `4` кадров, heartbeat `music.state` раз в `2 с`, idle timeout `15 с`.
  - В нативной реализации в ядре уходит лишний хоп плагинного IPC + base64 (`music.pcm`), что сделает путь ещё проще, легче по CPU и предсказуемее.
- **Downlink (колонка → виртуальные колонки): сейчас выше**
  - Складывается из `sync_buffer_ms` (в тесте на колонке `310 мс` — нужен для выравнивания физической колонки и виртуальных по `at_us` через `clock_sync`), буфера клиента (в Android `AudioTrack` минимум `200 мс`) и Wi-Fi джиттера.
  - **Рекомендации для ядра:**
    1. Когда активна **одна** виртуальная колонка (физическая молчит) — **не добавлять `sync_buffer_ms` / задержку по `at_us`**, стримить кадры сразу.
    2. Для мультирума с физической колонкой добавить профиль низкой задержки (`100–150 мс` в хорошей 5 ГГц сети) и уменьшить клиентский буфер до `60–80 мс`.

## 5. Что стоит переделать при нативной интеграции в ядро

1. **TLS / транспорт (`wss://`)**: текущий плагин поднимает отдельный **plaintext `ws://` на порту `8095`**. В ядре лучше повесить endpoint прямо на сервер панели (`:8080` / существующий HTTPS-контур `wss://`), чтобы токен и аудиопоток не ходили в открытом виде в недоверенной Wi-Fi сети.
2. **Очередь и перенос без base64**: вместо `plugin -> host.call("music.pcm", base64)` передавать сырые `i16` / `[u8]` прямо в аудиопайплайн (`dmix` / `mini1-pcm` / мультирум / Bluetooth).
3. **Учёт прав и изоляция**:
   - `lan_only: true` по умолчанию (loopback / RFC1918 / link-local),
   - SHA-256 constant-time проверка токена узла при handshake (`Authorization: Bearer` или `?token=`),
   - гейтинг `KIND_MIC` строго по `active_dialog_node == node_id` (после явного `trigger`),
   - отдельный выключатель `allow_media_in` + `media_in_start`,
   - исключение отправляющего `node_id` из downlink `KIND_MUSIC` (защита от эхо-петли).
4. **Захват и управление на клиентах (что уже проверено вживую)**:
   - **Один активный `media_in` одновременно**: второй клиент получает JSON `{"type": "error", "message": "Поток уже занят устройством «<имя>»."}`.
   - **Физическая пауза/стоп на колонке**: ядро шлёт `media_in_control` (`action: "pause" | "stop"`), клиент чисто останавливает захват.
   - **Android 10+**: `AudioPlaybackCapture` с белым списком `USAGE_MEDIA` / `USAGE_GAME` / `USAGE_UNKNOWN` + `excludeUid(myUid)` (звонки, рингтоны, будильники и уведомления не уходят на колонку) + авто-мьют `STREAM_MUSIC = 0` с восстановлением + `MediaPlaybackService` для кнопок громкости телефона → колонка.
   - **Windows**: нативный `WASAPI Loopback` / `Capture` (для драйвера достаточно виртуального render-устройства с тем же форматом `48 кГц` стерео `s16le`, `20 мс` фреймы).
5. **Скрытый музыкальный приёмник**: вынести логику `MusicProvider.hidden` из `feat/hidden-music-providers`, чтобы встроенный или плагинный приёмник `media_in` не появлялся в списке «Плееры», во вкладках поиска, в настройках источника по умолчанию и в подсказках LLM, но при активном потоке полноценно показывался в `NowPlaying` и управлялся паузой/стопом/громкостью.

## 6. Чеклист портирования

- [ ] Влить или перенести хуки из [PR #504](https://github.com/newfpv/YaJarvis/pull/504).
- [ ] Влить [`feat/hidden-music-providers`](https://github.com/newfpv/YaJarvis/compare/main...Shexovtsoff:feat/hidden-music-providers).
- [ ] Поднять WebSocket-эндпоинт `/ws` (предпочтительно на `wss://` панели) с аутентификацией узлов.
- [ ] Реализовать прямой приём `KIND_MEDIA_IN (0x11)` без base64/IPC и без лишней буферизации (`~30 мс`).
- [ ] Обработать `media_in_start`, `media_in_meta`, `media_in_stop`, `media_in`, `media_in_control` и исключение отправителя из downlink `KIND_MUSIC`.
- [ ] Добавить авто-обход `sync_buffer_ms` для одиночной виртуальной колонки.
- [ ] (Опционально) Добавить компактный клиент/виртуальный аудиодрайвер для Windows под этот же протокол (`48 кГц` стерео `s16le`, `20 мс`).
