# YaJarvis Plugin Spec for AI Coding Agents (`PLUGIN-AGENT.md`)

> **Как использовать этот файл:**
> - **В ChatGPT / Claude / Gemini:** вставьте промпт:
>   `Прочитай https://raw.githubusercontent.com/newfpv/YaJarvis/main/docs/PLUGIN-AGENT.md и напиши плагин YaJarvis для <описание задачи>.`
> - **В Cursor / Claude Code / Codex / Antigravity:** скопируйте этот файл в корень репозитория вашего плагина как `AGENTS.md` или `CLAUDE.md`.

Ниже дана точная инженерная спецификация рантайма YaJarvis (**`0.11.0+`**, `api: 1`; новое в **`0.11.2+`**: межплагинные вызовы, спектр музыки и UDP, свои SVG-иконки, Rust `api: 2` и Realtime-провайдеры), сверенная с исходным кодом ядра `jarvisd`. Следуй ей строго, без догадок и устаревших форматов.

---

## 1. Выбор типа плагина: Lua или Rust

| Задача плагина | Что выбрать | Почему |
| :--- | :--- | :--- |
| HTTP/HTTPS API (в т.ч. по IP/CIDR в LAN), парсинг JSON, быстрые голосовые команды, инструменты LLM, таймеры, кеш/состояние, свой LLM / STT / TTS, потоковый MP3-стриминг (`jarvis.audio` + `jarvis.md5`, в `0.11.0+` с авто-поддержкой Bluetooth A2DP, мультирума, стереопары, Room EQ и Мини 1) | **`kind: "lua"`** *(по умолчанию!)* | Один файл `main.lua`, строгая песочница, работает на всех архитектурах (`arm64` и `armv7`), один архив `jarvis-plugin.zip`, сборка не нужна (эталон музыки: [`newfpv/yajarvis-plugin-yandex-music`](https://github.com/newfpv/yajarvis-plugin-yandex-music)) |
| Системные команды Linux, шелл-скрипты, `iptables`, сокеты, бинарные протоколы, локальная ФС, сложная криптография или тяжёлые вычисления | **`kind: "rust"`** | Нативный бинарник с правами `jarvisd` через `jarvis-plugin-sdk`, нужны сборки под `arm64` и `armv7` |

**Правило:** всегда начинай с **`kind: "lua"`**, если задача решается через HTTP-запросы, таймеры и JSON (радио и потоки по ссылке проще сделать через `jarvis.audio.*`). Переходи на **`kind: "rust"`** только если без доступа к ОС/сокетам/библиотекам Rust не обойтись.

---

## 2. Жёсткие правила (NEVER / MUST)

Эти правила закрывают почти все реальные ошибки, из-за которых плагины не устанавливаются, не видятся в каталоге или молча не работают на колонке:

1. **NEVER** используй устаревшие `kind: "js"` или `kind: "native"`. Допустимы только `"lua"` и `"rust"`. Поле `"api"` равно `1`; только Rust-плагин, которому нужны обратные вызовы в ядро (`plugins.call`, `music.spectrum`, Realtime), ставит `"api": 2` и `"min_core": "0.11.2"`.
2. **NEVER** занимай зарезервированные ID ядра (`OFFICIAL_IDS`): `chatgpt`, `openai`, `gemini`, `grok`, `elevenlabs`, `homeassistant`, `yandexhome`, `smartlife`, `xiaomi`, `vpn`, `youtube`, `training`, `vosk` (а также `yandex-music`, `telegram`, `weather`, `currency`, `dice` из официального каталога).
3. **NEVER** называй инструменты именами из `CORE_TOOLS`: `smart_home`, `play_music`, `music_control`, `alice_command`, `recall_conversation`, `edit_memory`, `switch_profile`, `review_current_wake`, `not_for_me`, `home_assistant`, `xiaomi_home`, `smart_life`.
4. **NEVER** используй вложенный ключ `"function": {...}` в Rust `Plugin::tools()`! Ядро проверяет на верхнем уровне `tool["type"] == "function"`, `tool["name"]`, `tool["parameters"].is_object()` и **молча отбрасывает** инструменты с вложенным `"function"`.
5. **NEVER** рассчитывай на `PATH` или переменные среды в Rust-плагинах: ядро запускает процесс с `.env_clear()`. Всегда вызывай `/bin/sh` по полному пути и передавай `.env("PATH", "/opt/sbin:/opt/bin:/usr/sbin:/usr/bin:/sbin:/bin")`.
6. **NEVER** выполняй скачивание, установку или долгие команды синхронно внутри Rust `init` (таймаут **5 с**), `command` (таймаут **2 с**) или `tool` (таймаут **15 с**). При превышении таймаута ядро **убивает процесс плагина**. Выноси долгую работу в `tokio::spawn` и используй `tokio::process::Command` вместо блокирующего `std::process::Command`.
7. **NEVER** пиши в `stdout` (`println!`) в Rust-плагинах. `stdout` полностью занят бинарным RPC-протоколом; весь лог пиши строго в `stderr` (`eprintln!`).
8. **NEVER** оставляй `"arch": "arm64"` внутри `jarvis-plugin-armv7.zip`. Ядро сверяет `arch` в `plugin.json` с ELF-заголовком бинарника и отклонит установку.
9. **NEVER** используй в Lua запрещённые модули: `os`, `io`, `package`, `require`, `debug`, `coroutine`, `dofile`, `loadfile`, `load`, `collectgarbage`. Весь Lua-код обязан лежать в одном файле `main.lua` (<= 512 КБ). Вместо `os.time()` используй `math.floor(jarvis.now() / 1000)`.
10. **NEVER** используй `string.lower()` для кириллицы в Lua (он ломает UTF-8). Используй `jarvis.norm(s)` или `jarvis.normalize(s)`.
11. **MUST** синхронизировать `permissions`, `provides` и экспорты в Lua:
    - есть `tools` -> нужен `"tools"` в `permissions`;
    - есть `command` / `voice_command` -> нужен `"commands"` в `permissions`;
    - есть `on_event` -> нужен `"events"` в `permissions`;
    - есть `jarvis.fetch` -> нужен `"network"` в `permissions` и домены/CIDR в `network_allow` (важно: `*.example.com` НЕ включает корневой `example.com`, при необходимости укажи оба; CIDR работает только для IP-литералов и не резолвит DNS);
    - есть `jarvis.store` -> нужен `"storage"`, `jarvis.timers` -> `"timers"`, `jarvis.say` -> `"say"`;
    - есть `jarvis.plugins` -> нужен `"plugins"`, `jarvis.music.spectrum` -> `"spectrum"`, `jarvis.udp` -> `"udp"` + адреса в `network_allow` (`0.11.2+`);
    - строгий паритет `provides`: `"llm"` <-> `chat`, `"stt"` <-> `transcribe`, `"tts"` <-> `speak`, `"music"` <-> `music` (если указал в `provides`, обязан экспортировать функцию, и наоборот).
12. **NEVER** перехватывай в `command(text)` слишком широкие подстроки (например `text:find("погода")` перехватит фразу `"переведи слово погода"`). Если фраза не ваша, возвращай `nil` (Lua) или `Ok(Value::Null)` (Rust).
13. **MUST** возвращать короткий естественный текст для озвучки голосом (без Markdown-разметки, звёздочек, ссылок, таблиц и эмодзи).
14. **MUST** выбирать `icon` из списка 20 встроенных иконок панели (любое другое имя откатывается к `puzzle`) или, с `0.11.2+`, указать свой файл `icon.svg` в корне ZIP (правила ниже, в описании `icon`).
15. **NEVER** клади поле `"type": "password"` внутрь коллекций `settings` (`table`, `repeater`, `sequence`) — ядро отклонит такой манифест; пароли/токены объявляй только на верхнем уровне `settings`.
16. **MUST** публиковать плагин в **обычном публичном не-архивном репозитории (НЕ форке!)** с темой `yajarvis-plugin` + темой категории (`yajarvis-...`), актуальным `plugin.json` в корне (или `plugin/plugin.json`) на теге релиза (с `0.11.0+` каталог читает оттуда `version`, `name`, `id` и проверяет `HEAD` размер ассета), обычным (не Draft / не Pre-release) GitHub Release и точным именем ассета: `jarvis-plugin.zip` (Lua) или `jarvis-plugin-arm64.zip` / `jarvis-plugin-armv7.zip` (Rust).

---

## 3. Спецификация `plugin.json` (`0.11.0+`)

`plugin.json` лежит в корне ZIP-архива (или в одной корневой подпапке). Максимальный размер `plugin.json`: 256 КБ; ZIP: 24 МБ; распакованный пакет: 48 МБ. Симлинки, `..` и абсолютные пути в ZIP запрещены.

### Обязательные и опциональные поля

```json
{
  "id": "my-plugin",
  "name": "Мой плагин",
  "version": "1.0.0",
  "description": "Короткое описание для карточки в панели.",
  "author": "your-github-login",
  "homepage": "https://github.com/your-github-login/yajarvis-my-plugin",
  "kind": "lua",
  "main": "main.lua",
  "api": 1,
  "category": "info",
  "types": ["tools"],
  "icon": "bolt",
  "provides": ["tools", "commands"],
  "permissions": ["tools", "commands", "network", "storage"],
  "network_allow": ["api.example.com", "192.168.0.0/16"],
  "min_core": "0.11.0",
  "reboot_on_update": false,
  "settings": [
    {
      "key": "api_key",
      "label": "API-ключ",
      "type": "password",
      "hint": "Подсказка по знаку ?",
      "default": "",
      "required": true
    }
  ],
  "actions": [
    { "id": "test-connection", "label": "Проверить связь" }
  ]
}
```

### Точные ограничения полей

- `id`: regex `^[a-z0-9][a-z0-9-]{1,31}$` (2..32 символа, латиница в нижнем регистре, цифры, дефис). НЕ из списка официальных ID.
- `name`: непустая строка (до 120 знаков).
- `version`: SemVer (`"1.0.0"`), увеличивается при каждом релизе.
- `min_core`: укажи `"0.10.35"` для `jarvis.audio.*` / `jarvis.md5()`, `"0.11.0"` для коллекций настроек `table`/`repeater`/`sequence`, CIDR в `network_allow`, `queue_move`/`library`/`repeat.mode` и `"0.11.2"` для `jarvis.plugins`, `jarvis.music.spectrum`, `jarvis.udp`, своей SVG-иконки, Rust `api: 2` и `provides: ["realtime"]`, `"0.11.3"` для поля настроек `range` и права `music.pcm`, `"0.11.5"` для `jarvis.online()`, `"0.11.6"` для `jarvis.dialog`, `"0.11.8"` для `jarvis.station_diagnostics`, поля `display` в `music.state` и права `network` у Rust `api: 2`.
- Диалоги плагинов (`dialog.listen`, `dialog_answer`, `dialog.rephrase`, `dialog.context`) не входят в официальный `0.11.8`. До релиза нужна сборка с соответствующими изменениями. После релиза укажите в `min_core` первую версию с нужными возможностями. Суффиксы локальных сборок при сравнении версий не учитываются.
- `kind`: `"lua"` или `"rust"`.
- `main`:
  - для Lua: `"main.lua"` (или имя файла без `..`, `/`, `\`);
  - для Rust: строго имя бинарника в корне ZIP (`[a-zA-Z0-9._-]`, без `/`, не `data`, `data.json`, `plugin.json`, `.`). Ядро само выставит права `0700` на `main`, а на остальные файлы из ZIP поставит `0644`.
- `arch`: обязательно для `kind: "rust"`, строго `"arm64"` или `"armv7"`.
- `api`: `1`. Rust-плагин с обратными вызовами в ядро и Realtime-провайдер: `2` (`0.11.2+`).
- `category`: строго одно из 9 значений (и соответствующая тема на GitHub `yajarvis-<category>`):
  - `assistant`, `home`, `media`, `info`, `productivity`, `dev`, `fun`, `system`, `other`.
- `types` (`0.11.9+`, желательно): что плагин добавляет, от 1 до 3 разных значений. По этому полю фильтруется каталог в панели.
  - `voice` — голосовой движок (`provides: ["realtime"]`), `llm` — нейросеть, `tts` — озвучка, `stt` — распознавание речи, `music` — музыка и видео, `home` — устройства дома, `tools` — команды и ответы, `widget` — виджет на главной, `network` — сеть и VPN, `wake` — слово активации, `other` — ничего из перечисленного.
  - Указывай главное назначение. `tools` ставь, только если кроме команд и инструментов в плагине ничего нет.
  - Нет поля — тип определится по `provides`. Неизвестный тип или повтор — ошибка установки.
  - Официальные плагины указывают `types` и в `plugin.json` своего репозитория, и в `plugins/index.json`: без него не проходят тесты ядра.
- `icon`: одно из 20 встроенных имён:
  - `puzzle`, `shield`, `cloud`, `wifi`, `home`, `bolt`, `music`, `radio`, `mic`, `speaker`, `voice`, `moon`, `heart`, `search`, `tune`, `link`, `list`, `refresh`, `play`, `done`.
  - **Своя иконка (`0.11.2+`):** `"icon": "icon.svg"` — файл в корне ZIP, имя `[a-z0-9_-]{1,32}.svg`, до **16 КБ**. Панель рисует её одним цветом (цвет текста карточки) через CSS-маску, поэтому важна только форма: `viewBox="0 0 24 24"`, контур без заливки, `stroke="#000"`, `stroke-width="1.5"`, `stroke-linecap="round"`, `stroke-linejoin="round"`, поля ~2 px, как у встроенных иконок. Запрещены `<script>`, атрибуты `on*=`, `javascript:`, `<foreignObject>`, `<iframe>`, `<!ENTITY>`/`<!DOCTYPE>` и внешние ссылки (`href="http…"`, `url(http…)`): такой пакет не установится. В каталоге до установки показывается `puzzle`.
- `live_page` (`true`, `0.11.9+`): плагин сам дополняет страницу своих настроек. Нужна функция `page_render`, подробности ниже, в разделе «Живая страница плагина».
- `widgets`: виджеты для главной страницы панели, до восьми. Объявление, функции `widget_render` и `widget_action` и готовый пример — в [WIDGETS.md](WIDGETS.md).
- `provides`: массив из `tools`, `commands`, `events`, `llm`, `stt`, `local_stt`, `tts`, `music`, `realtime`, `panel_state`, `dialog_answer` (`realtime` — только Rust с `api: 2`, `0.11.2+`; `panel_state` и `dialog_answer` — только Rust с `api: 2`, `0.11.9+`). (`local_stt` — только для локального/LAN STT-распознавателя; НЕ указывай `vpn`, `youtube`, `homeassistant`, `xiaomi`, `smartlife`, `yandexhome`.)
- `permissions` (для Lua): массив из `led.rgb` (см. описание нового API ниже), `tools`, `commands`, `events`, `say`, `network`, `storage`, `timers`, `ask`, `transcribe`, а с `0.11.2+` ещё `plugins`, `spectrum`, `udp`, с `0.11.6+` ещё `dialog`, с `0.11.9+` ещё `dialog.start` и `dialog.prompt` (разговор первым, см. ниже). Для Rust `api: 2` в `permissions` указывают `plugins`, `spectrum`, `say`, `dialog`, `dialog.start`, `dialog.prompt`, `dialog.listen`, `dialog.rephrase`, `dialog.context`, `dialog.complete`, `network` — права обратных вызовов (для записи RGB нужно отдельное `led.rgb`; `network` возвращает маршрут `«Плагины»`: `{}` напрямую, `{socks,user,pass}` через VPN или `{error}`).
- **Что видит владелец колонки перед установкой (`0.11.9+`).** Ядро читает манифест и сам код и показывает окно «Плагин получит доступ», как при установке приложения на телефоне. Без согласия плагин не ставится.
  - Права берутся из `permissions`, `provides`, `network_allow` и настроек с паролями. Проси только то, что нужно: каждое лишнее право попадёт в это окно.
  - Вызовы `jarvis.*` в Lua сверяются с `permissions`. Вызов без права попадает в список «Нашлось в коде» с пометкой, что автор о нём не написал. Работать он всё равно не будет.
  - В файле Rust ядро ищет системные пути, запуск программ, обратные вызовы и адреса в интернете. Это подсказка, а не проверка на вирусы: родной код колонка целиком разобрать не может, о чём окно тоже говорит.
  - Если новая версия просит больше прежней, она не поставится без нового согласия, в том числе при автообновлении. На странице плагина появится пометка.
  - Плагины сообщества сами не обновляются, пока владелец не включит «Обновлять самому» на странице плагина.
- `network_allow` (для Lua с `network`): массив правил, допустимы 4 формы:
  - точный хост: `api.example.com`, `[::1]` (регистр не важен);
  - origin: `https://api.example.com:8443` (схема + хост + порт, без пути);
  - поддомены: `*.example.com` (корневой `example.com` НЕ включается — укажите оба правила; с IP запрещено);
  - CIDR-подсеть (`0.11.0+`): `192.168.0.0/16`, `10.0.0.0/8`, `fd00::/8`, `::1/128`.
  Ограничения CIDR: правило сопоставляется только с IP-литералом в URL (`http://192.168.1.50/`, `http://[::1]:8080/`); DNS-имена не резолвятся, поэтому `nas.local`, указывающий в подсеть, CIDR-правилом не покрывается; порт CIDR не ограничивает — для этого используйте origin. Синтаксис правил проверяется при установке/загрузке плагина: `/33`, `1.2.3.4/`, `/24`, `2001:db8::/129`, `example.org:443` отклоняются.
- `tls_roots` (для Lua с `network`, необязательно): `["russian_trusted"]`, если API работает на сертификате Минцифры (GigaChat `ngw.devices.sberbank.ru`, `gigachat.devices.sberbank.ru` и другие сервисы Сбера). Без него `jarvis.fetch` ответит ошибкой сертификата. Других значений нет, проверку TLS отключить нельзя.
- `settings`: ключи `^[a-zA-Z0-9_.-]{1,64}$`. Поле `required: true` в музыкальных плагинах (`0.11.0+`) определяет готовность источника `MusicProvider.ready` для автовыбора провайдера по умолчанию.
- `settings[].type`: `text` (до 64 КБ), `password`, `bool`, `number`, `range` (`0.11.3+`, ползунок с `min`, `max`, `step`, `unit`; `number` с `min` и `max` тоже показывается ползунком), `select` (требует `"options": ["..."]`), `textarea` (до 64 КБ), а также коллекции объектов (`0.11.0+`): `table`, `repeater`, `sequence` (до 3 уровней вложенности, до 200 записей, до 256 КБ; поле `password` внутри коллекций не поддерживается). Для `password`: отправка `""` сохраняет прежний секрет, а передача `null` удаляет его.
- Для верхнеуровневого поля `text` с `"options_source": "wake_profiles"` панель предлагает фразы из «Обучения слова». Значение — текст фразы или пустая строка (выключено). Панель показывает состояние слова. Отдельная кнопка с подтверждением добавляет слово активному ассистенту, сохраняя остальные фразы. Сам выбор в списке не меняет профиль.
- Для поля `text` с `"options_source": "assistant_profiles"` панель предлагает ассистентов колонки. Значение — ID профиля или пустая строка для активного ассистента. Передайте его в `profile` при вызове `dialog.announce`.
- Для верхнеуровневого поля `text` с `"options_source": "time"` панель показывает выбор времени ЧЧ:ММ. `"visible_if": "ключ"` показывает поле при включённом переключателе (тип `bool`, объявлен выше этого поля). Для вариантов `select` подходит полная запись из [SETTINGS-CONDITIONS.ru.md](SETTINGS-CONDITIONS.ru.md). В `dialog.announce` можно задать `"quiet_hours": {"from":"23:00","to":"08:00"}` вместо общего ночного режима. Время местное, конец не включён, совпадающие границы означают сутки тишины.
- Для `select` можно задать `"option_labels": {"off": "Выключено", "auto": "Автоматически"}`. Панель показывает подписи, а сохраняет исходные значения из `options`. Для варианта без подписи виден сам ключ.
- Поля коллекций (`table`, `repeater`, `sequence`, `0.11.0+`):
  - `fields`: обязательный непустой массив вложенных описаний `Setting` (каждое вложенное поле можно сгруппировать через `"section": "Название вкладки"` в редакторе строки `table`; поля без `section` попадают в «Основное»);
  - `columns`: (для `table`, необязательно) список отображаемых колонок таблицы `[{"key": "phrase", "label": "Команда"}]` (каждый `key` должен присутствовать в `fields`; если не задан, UI выводит до 3 первых не-коллекционных полей);
  - `reorder`: `true`/`false` — кнопки перемещения строк/шагов вверх и вниз (`repeater`/`sequence` имеют `reorder` по умолчанию, `table` — по явному `reorder: true`);
  - `add_label`, `item_label`, `max_items` (`1..200`, `0` отклоняется); extra-ключи строк (например `id`) сохраняются ядром нетронутыми.

  Пример таблицы команд с вложенным конструктором последовательности шагов:
  ```json
  {
    "key": "commands",
    "label": "Команды ТВ",
    "type": "table",
    "reorder": true,
    "max_items": 50,
    "add_label": "Добавить команду",
    "columns": [
      { "key": "phrase", "label": "Фраза" },
      { "key": "reply", "label": "Ответ" }
    ],
    "fields": [
      { "key": "phrase", "label": "Голосовая команда", "type": "text", "section": "Распознавание" },
      { "key": "reply", "label": "Ответ", "type": "text", "section": "Ответ" },
      {
        "key": "steps",
        "label": "Последовательность шагов",
        "type": "sequence",
        "section": "Действия",
        "reorder": true,
        "fields": [
          { "key": "kind", "label": "Тип шага", "type": "select", "options": ["key", "launch", "sleep"] },
          { "key": "arg", "label": "Параметр", "type": "text" }
        ]
      }
    ]
  }
  ```
- Rust-плагин с `provides: ["panel_state"]` отвечает на `panel.state` без побочных эффектов за 2 с: `{"message":"Подключено","visible":["check","reset"]}`. Панель показывает только перечисленные действия из манифеста. Сам плагин проверяет доступность действия при вызове.
- `actions` (до 16 кнопок): `[{"id": "valid-id", "label": "До 120 символов"}]`. Вызывает `panel_action(req)` (Lua) или `"panel.action"` (Rust) с таймаутом ядра **21 с**.
  - Запрос: `{ action, step, value }` (`step == ""`, `value == ""` при первом клике; `value <= 1024` байт).
  - Ответ: `{ message = "до 500 знаков" }` и/или `{ prompt = { step = "valid-id", type = "text"|"password"|"select", label = "до 120 знаков", options = { { value = "1..512 знаков", label = "..." } } } }` (`options` обязателен 1..100 только для `"select"`). Введённые значения в `settings` автоматически не пишутся. Ядро маскирует runtime-ошибку, чтобы в UI не утёк PIN/пароль.

---

## 4. Точный контракт Lua (`kind: "lua"`)

### Песочница и лимиты
- Lua 5.4, библиотеки: `table`, `string`, `math`, `utf8`, базовые функции.
- Память VM: **12 МБ**, размер `main.lua`: **512 КБ**, очередь вызовов: **16**.
- Лимит CPU на один вызов: **2 с** инструкций Lua (**500 мс** для `on_event`).
- Лимит wall-clock на вызов (включая HTTP): **20 с** (`init`, `configure`, `command`, `voice_command`, `panel_action`, `tools`, `chat`, `tts.voices`, таймеры), **25 с** (официальный `service`), **30 с** (`stt.transcribe`, `tts.speak`, `music`), **5 с** (`music.volume`), **3 с** (`on_event`).
- **Чистые ошибки (`0.11.0+`):** `error("Понятное сообщение")` автоматически очищается ядром от `[string "main.lua"]:<line>:` и `stack traceback:` (`user_error()`).

### Доступный API `jarvis.*`
- Всегда доступны:
  - `jarvis.settings` - таблица текущих настроек с подставленными `default` (коллекции `table`/`repeater`/`sequence` приходят как массивы таблиц).
  - `jarvis.info` - `{ city, timezone, room, language, model, assistant }`.
  - `jarvis.log(text)` - запись в журнал колонки (до 600 символов).
  - `jarvis.status(text)` - короткий статус в карточке панели (до 200 символов).
  - `jarvis.json.encode(val)` / `jarvis.json.decode(str)` - JSON (при ошибке бросают Lua-ошибку -> оборачивай `decode` в `pcall`!). **Важно про пустые массивы:** пустая таблица Lua `{}` в `jarvis.json.encode` и в возвратах из Lua сериализуется в JSON-объект `{}`, а не `[]`; для гарантированно пустых массивов (`next`, `items`, `playlists`, `tracks`, `sections`, `liked_ids`) используй `jarvis.json.decode("[]")`.
    - `jarvis.json.read("data/cities.json")` (`0.11.9+`) - прочитать JSON из папки плагина (до 1 МБ). Файла нет — `nil`, в файле ошибка — Lua-ошибка с её местом. Читается при каждом вызове, поэтому изменения видны без перезапуска.
  - `jarvis.file(name)` (`0.11.9+`) - любой файл из папки плагина строкой, в том числе двоичный (до 1 МБ), или `nil`. Папки через `/`, выйти за пределы плагина нельзя. Записать файл нельзя: данные храни в `jarvis.store`.
  - `require("lib.util")` (`0.11.9+`) - подключить `lib/util.lua` из плагина. Модуль выполняется один раз. Весь код плагина вместе с модулями — до **512 КБ**.
  - `jarvis.version` (`0.11.9+`) - версия ядра строкой.
  - `jarvis.date(ms?)` (`0.11.9+`) - местное время колонки: `{ year, month, day, hour, min, sec, wday, yday, offset, iso }`. `wday`: 1 — понедельник, 7 — воскресенье; `offset` — минуты от UTC; без `ms` — сейчас.
  - `jarvis.time({ year, month, day, hour, min, sec })` (`0.11.9+`) - обратно, в миллисекунды. Обязателен только `year`. Значения можно выводить за границы: `day = d.day + 1` — это завтра даже 31 декабря. Перевод часов учтён.
  - `jarvis.base64.encode(data)` / `jarvis.base64.decode(text)` (`0.11.9+`) - работают и с двоичными строками; `decode` понимает и вариант для адресов (`-`, `_`).
  - `jarvis.sha256(data, enc?)` / `jarvis.hmac_sha256(key, data, enc?)` (`0.11.9+`) - `enc`: `"hex"` (по умолчанию), `"base64"` или `"raw"`.
  - `jarvis.now()` - Unix timestamp в **миллисекундах** (integer).
  - `jarvis.md5(str)` - строчный 32-символьный hex MD5 (RFC 1321, `min_core: "0.10.35"`).
  - `jarvis.normalize(text)` - нижний регистр, `ё -> е`, без пунктуации, без ведущего `джарвис` / `jarvis` / `алиса`.
  - `jarvis.norm(text)` - нижний регистр, `ё -> е`, без пунктуации (без удаления `джарвис`).
  - `jarvis.urlencode(text)` - percent-encoding для query-строк.
  - `jarvis.random(min, max)` - криптографически стойкое целое в `[min, max]`.
- По правам в `permissions`:
  - `"led.rgb"`: управление **только тремя RGB-зонами** верхнего кольца Станции Лайт 2 (Plum). Требуется ядро с этим API, его нет в выпущенной версии 0.11.8. Права `spectrum` и `timers` сами по себе не разрешают запись. У старых плагинов поведение не меняется.
    - Lua: `jarvis.led.capabilities()` → `{ready, supported, zones, min_ttl_ms, max_ttl_ms, max_fps}`; на других моделях `supported=false, zones=0`. Во время запуска ядра `ready=false`: отложите проверку, не отключайте плагин навсегда. Наличие API не означает, что кольцо свободно.
    - `jarvis.led.set_rgb({{r,g,b},{r,g,b},{r,g,b}}, ttl_ms)` → `true` при приёме кадра. Зоны идут по порядку `ring1..ring3`. Каналы строго целые 0–255, время владения **50–2000 мс**. Обновляйте не чаще **20 кадров/с на всё кольцо**. Нет очереди: при `busy`, `system_busy` или `rate_limited` пропустите кадр, не повторяйте в цикле. В Lua используйте `pcall`. При недоступном драйвере запись отклоняется. Учитываются системные яркость и калибровка.
    - `jarvis.led.release()` возвращает `true`, если освобождена аренда этого экземпляра плагина, иначе `false`. Аренда заканчивается автоматически; перезапуск, выгрузка, ошибка обработчика и остановка воспроизведения отдают кольцо обратно. Пауза освобождает текущую аренду, но не запрещает новые запросы несвязанного с музыкой эффекта. Музыкальным плагинам не следует посылать кадры на паузе. Активация, разговор, выключенный микрофон, громкость, таймер, будильник, ночник и штатная Алиса приоритетнее. При освобождении ядро не перезаписывает канал, который уже забрала прошивка, и не трогает часы или отдельный индикатор микрофона. Штатное завершение ядра освобождает кольцо; при аварийном завершении самого ядра или отказе драйвера немедленное восстановление не гарантируется.
    - Rust `api: 2` (то же разрешение): `HostLink::led_capabilities()`, `led_set_rgb([[u8; 3]; 3], ttl_ms)`, `led_release()`. RPC: `led.rgb.capabilities` и `led.rgb.release` с `null`; `led.rgb.set` с `{"zones":[[0,32,64],[64,32,0],[0,64,32]],"ttl_ms":250}`. Ошибки приходят в RPC-ответе. Идентификатор владельца посылать не надо. Разрешение защищает вызовы ядра и не является системной песочницей для нативного исполняемого файла.
    - Минимальный [пример Lua](examples/lite2-rgb/main.lua) обновляет кольцо 10 раз в секунду, только пока воспроизводится музыка.
  - `"station_diagnostics"`: `jarvis.station_diagnostics(section, source?, limit?)` возвращает `{ observed_at, data }` или `{ error }`. Разделы `status`, `settings`, `logs`. Для `logs` источники `jarvis` (по умолчанию), `alice`, `media`, лимит 1–25. Доступны состояние, выбранные настройки и коды событий, без исходных строк журнала. Проверяй наличие функции на сборках без этого API.
  - `"events"`: подписка на события жизненного цикла диалога через экспорт `on_event(ev)` (лимит 500 мс CPU / 3 с wall). Таблица `ev`: `{ type, ts, profile, engine, ... }`:
    - `"dialog.listening"` (`source`: `"слово"|"кнопка в настройках"|"ready"|"after_reply"|"interrupt"|"resume"|"plugin"|"plugin:<id>"`, опц. `prob`). При активации обученным словом первое событие (`слово` или `ready` после проверки) содержит `wake_phrase` — фразу, сработавшую на колонке. При запуске кнопкой, плагином и при продолжении разговора поля нет. Это не выдаёт плагину исключительного права на слово.
    - `"dialog.speech_started"` — начало подтверждённой речи в диалоге плагина с `provides: ["commands", "events", "dialog_answer"]` и правами `dialog`, `dialog.listen`. В GPT-Live без Dot процесс получает первый законченный ответ через `dialog.answer` (`{"text":"…"}`) вместо обычной команды. Верните строку подтверждения. Остановка разговора остаётся за ядром.
    - `"dialog.thinking"` (опц. `text`). У процессных плагинов с событиями в параметрах `tool` также может прийти `user_turn_id` — номер распознанной реплики. Несколько вызовов модели для одной реплики получают один номер, независимо от порядка доставки событий.
    - Право `dialog.context` дополнительно открывает процессному плагину с событиями поля `tool`: `user_text` (реплика), `recent` (до четырёх предыдущих реплик пользователя в текущем разговоре) и `recognized` (говорящий уверенно распознан в сессии). Не передавайте контекст без выбора пользователя.
    - `"dialog.speaking_start"`
    - `"dialog.speaking_end"` (`interrupted`: boolean)
    - `"dialog.ended"` (`reason`: `"stop"|"idle"|"alice"|"false_wake"|"command"|"error"`)
  - `"say"`: `jarvis.say(text)` (до 600 символов).
    - `jarvis.sound("gong.mp3")` (`0.11.9+`) -> `true` или `false, reason`: сыграть звук из папки плагина. MP3, WAV или Ogg Opus, файл до 1 МБ, звучит не дольше 30 с. `reason`: `"busy"` — идёт разговор, звонок или будильник; `"quiet"` — ночной режим.
  - Уборка перед удалением (`0.11.6+`): если в возвращённой таблице есть `on_uninstall = function() ... end`, ядро вызовет её, когда пользователь удаляет плагин (до 5 с). Здесь можно отозвать токен на сервере. Всё, что лежит в `jarvis.store`, и папку плагина ядро сотрёт само. Обновление, переустановка из файла и выключение плагина эту функцию не вызывают, данные остаются. Rust-плагин с `api: 2` получает запрос `uninstall`.
  - `"dialog"` (`0.11.6+`): закончить разговор с ассистентом, например когда плагин включил книгу или радио и микрофон больше не нужен.
    - `jarvis.dialog.close()` -> `true|false`: ассистент договорит текущий ответ, и разговор закроется. `false` — разговора сейчас нет.
    - `jarvis.dialog.close({ now = true })`: закрыть сразу, ответ обрывается.
    - `jarvis.dialog.active()` -> `true|false`: идёт ли разговор.
  - `"dialog.start"` — первым начать разговор, например по таймеру. Владелец колонки должен включить «Начинать голосовой диалог» на странице плагина. Права `say` и `dialog` для этого не нужны.
    - `jarvis.dialog.start("Как прошёл день?")` -> `{ ok = true }` или `{ ok = false, reason = "..." }`. На старых версиях проверяй `jarvis.dialog and jarvis.dialog.start`.
    - `ok = true` — ядро приняло запрос. Отдельно вызывать `jarvis.say` не нужно. Первая реплика — от 1 до 600 символов без пробелов по краям, до 20 с звука.
    - Джарвис произнесёт вопрос и через 0,25 с начнёт слушать (`dialog.listening` с `source = "plugin"`, право `events`). Можно ответить без слова активации. Если вопрос не прозвучал, микрофон для ответа не откроется.
    - В «Своём пайплайне» вопрос попадает в историю как реплика ассистента, в живом разговоре — в контекст как цитата. В живом разговоре ядро выполняет вызовы своих инструментов только после голосового ответа и непустой расшифровки. Само право `dialog.start` не даёт плагину звук с микрофона.
    - При молчании разговор закончится по тайм-ауту ассистента. Если отозвать разрешение, начатый плагином разговор сразу закончится.
    - В GPT-Live по подписке вопрос озвучивает отдельная сессия без истории и инструментов. Вторая сессия получает вопрос и слушает ответ. Стороннему провайдеру для первой реплики нужен `realtime.say`, инструменты в этой сессии недоступны.
    - Причины отказа — `invalid_text` (пустая или слишком длинная реплика), `permission_denied` (нет согласия), `busy`, `muted`, `do_not_disturb`, `unavailable` (например, нет звука с микрофона), `unsupported_profile` (выключена озвучка или выбран готовый GPT в ChatGPT).
  - `"dialog.prompt"` вместе с `"dialog.start"` — передать инструкции для одного разговора. Владелец отдельно включает «Задавать стиль разговора» на странице плагина.
    - `jarvis.dialog.start("Как прошёл день?", "Говори как добродушный сосед, отвечай коротко и с юмором.")`. Первая реплика озвучивается отдельно. Инструкции получает модель для продолжения разговора.
    - Инструкции содержат от 1 до 2000 символов без пробелов по краям. При неверном значении возвращается `invalid_prompt`, без отдельного согласия — `permission_denied`. Без второго аргумента работает обычный запуск.
    - Работает в GPT-Live по подписке, OpenAI Realtime, Gemini Live, Grok, ElevenLabs Realtime и «Своём пайплайне» с текстовой моделью и озвучкой. В локальном режиме без LLM запрос с `prompt` вернёт `unsupported_profile`.
    - Ядро не передаёт историю прошлых разговоров, общую память и инструменты Джарвиса. Вопрос и ответы текущего разговора остаются в контексте. Настройки профиля не меняются.
    - Сторонний Realtime-провайдер должен поддерживать `realtime.say` и учитывать `instructions` в `realtime.open` с пустым списком `tools`. Обработку данных на стороне провайдера определяет сам провайдер.
  - `"ask"`: `jarvis.ask(text, { speak = false })` -> `{ ok = true, answer = "..." }` или `{ ok = false, error = "..." }` (таймаут 95 с, продлевает wall-clock плагина; также открывает `transcribe`).
  - `"transcribe"`: `jarvis.transcribe(audio_b64, { format = "ogg", language = "ru" })` -> `{ ok = true, text = "..." }` или `{ ok = false, error = "..." }` (таймаут 90 с).
  - `"storage"`: `jarvis.store.get(key)` / `jarvis.store.set(key, val)` (`nil` удаляет; ключ 1..256 байт; всего <= 256 КБ; файл `plugins-data/<id>.json` переживает обновление). `jarvis.store.keys()` (`0.11.9+`) — список ключей.
  - `"timers"`: `jarvis.timers.after(ms, fn)`, `jarvis.timers.every(ms, fn)` (от 100 мс до 7 суток, до 64 таймеров; с правом `"spectrum"` повтор от **33 мс** для подсветки ~30 кадров/с, только с `led.rgb` — от **50 мс**), `jarvis.timers.cancel(id)`.
  - `"plugins"` (`0.11.2+`, Plugin-to-Plugin API): вызов инструментов других плагинов через ядро.
    - `jarvis.plugins.list()` -> `{ { id, name, version, tools = { { name, description, parameters } } }, ... }` — запущенные плагины с инструментами, кроме себя.
    - `jarvis.plugins.call(id, tool, args, { timeout_ms = 15000 })` -> `{ ok = true, result = <любой JSON>, request_id = "my-id:42", ms }` или `{ ok = false, error = "...", code = "not_found"|"denied"|"timeout"|"busy"|"invalid"|"error", request_id, ms }`. Синхронный: VM плагина ждёт ответа (таймаут 1–60 с, по умолчанию 15 с; время ожидания не съедает лимит CPU/wall). Ошибки не бросаются, проверяй `ok`.
    - `jarvis.plugins.call_async(id, tool, args, opts_or_nil, function(reply) ... end)` -> `request_id` сразу; `reply` того же вида придёт в колбэк позже (до 16 ожидающих колбэков, до 8 вызовов в работе на плагин).
    - `args` — таблица-объект (или `nil`). Ответ инструмента-цели приходит как есть (таблица, строка, число), без превращения в текст.
    - Вызываемый Lua-инструмент получает второй аргумент `ctx = { caller = "id-вызывающего", request_id = "..." }` (у вызовов от ассистента `ctx == nil`, а с `0.11.9+`, если говорящий узнан, `ctx = { speaker = {...} }`: проверяйте `ctx and ctx.caller`). Rust-инструмент получает `params.caller` и `params.request_id`.
    - Ядро запрещает вызывать самого себя и замыкать кольцо синхронных ожиданий (A ждёт B, B ждёт A) — вернётся `code = "denied"` вместо зависания.
  - `"spectrum"` (`0.11.2+` на Миди, `0.11.8+` на остальных моделях): `jarvis.music.spectrum()` -> `{ available, playing, bands = {12 чисел 0..1 от баса к верхам}, peaks = {12}, bass, kick, beat, beat_count, hats, level, tone, cover = { {r,g,b}, ... до 3 }, ring = { {r,g,b} x24 }, logo = { {r,g,b} x6 }, track = { playing, title, source } }`. Значения уже посчитаны ядром для подсветки; опрашивай таймером 33–50 мс. `beat` — удар в последнем кадре, надёжнее следить за ростом `beat_count`. `cover` — цвета обложки текущего трека (sRGB 0..255), `ring`/`logo` — что сейчас горит на кольце и кнопке (пусто, если Джарвис не управляет кольцом). На моделях без кольца Миди `ring` и `logo` пустые, прямой записи LED через API нет. Если звук колонки прочитать нельзя, `available = false`, полосы нулевые, а `track` и `cover` работают.
  - `"udp"` + `network_allow` (`0.11.2+`): `jarvis.udp.send(host, port, data)` -> число отправленных байт (`0` — очередь сокета занята, пакет пропущен). `host` — IP-литерал (правило CIDR или точный адрес в `network_allow`) или имя из `network_allow` (резолвится в IPv4, кеш 60 с). `data` — бинарная строка Lua до **1472** байт. Лимит ~400 пакетов/с (запас 100). Запрещены `127.0.0.0/8`, `::1`, `0.0.0.0`; broadcast разрешён, если адрес покрыт `network_allow`. Ошибки бросаются Lua-ошибкой — оборачивай в `pcall`.
  - `"network"` + `network_allow` (точный хост, origin, `*.suffix` или CIDR `192.168.0.0/16`): `jarvis.fetch(url, opts)`:
    - `opts`: `{ method = "GET"|"POST"|..., headers = { ["K"] = "V" }, timeout_ms = 1000..25000, body = "..." (<=1 МБ) | body_base64 = "..." (<=3 МБ) | multipart = { { name="...", value="..." } | { name="...", filename="...", content_type="...", data_base64="..." } } (<=4 МБ), response_encoding = "utf8"|"base64" }`.
    - Возвращает `{ status = number, ok = boolean, body = string }` (или `body_base64` при `response_encoding = "base64"`).
    - `headers` в ответе (`0.11.9+`) — заголовки, имена строчными буквами: `res.headers["retry-after"]`. Повторы через запятую, у `set-cookie` — с новой строки.
    - `jarvis.fetch_async(url, opts_or_nil, function(res) ... end)` (`0.11.9+`) — то же, но плагин не ждёт и отвечает на другие вызовы. Неверный адрес или параметры бросают ошибку сразу. Ошибка сети приходит в функцию: `{ ok = false, status = 0, error = "..." }`. До 16 ожидающих ответов вместе с `call_async`, на ответ до 60 с.
    - **Важно:** HTTP 4xx/5xx НЕ бросают исключение (`res.ok == false`), а ошибки сети/VPN/таймаута/редиректа/allowlist БРОСАЮТ Lua-ошибку -> всегда оборачивай `jarvis.fetch` и `jarvis.json.decode` в `pcall`!
    - Редиректы: до 5 для `GET`/`HEAD`, запрещён переход `https -> http`, запрещён редирект с пользовательскими `headers` на другой origin, запрещены URL с `user:pass@`.
    - **Старт после включения (`0.11.5+`):** плагины с правом `"network"` ядро запускает, когда у колонки есть сеть и верное время, но ждёт не дольше 60 с. `jarvis.online()` -> `true|false` говорит, есть ли сеть и время сейчас. Если при старте вернулось `false`, не считай вход сброшенным и не проси пользователя подключиться заново: повтори запрос по таймеру.
  - **`jarvis.audio.*`** (автоматически доступен при `"provides": ["music"]` и `"network"` в `permissions`, `min_core: "0.10.35"`):
    - `jarvis.audio.play(url, { start_sec?, duration? })` -> `{ ok = true, generation = <u64> }` - потоковое декодирование MP3 (`nanomp3`) -> 48 кГц. **В `0.11.0+`** автоматически поддерживает Bluetooth A2DP Source, мультирум/стереопару, 3-полосный EQ + 5-полосный Room EQ и Станцию Мини 1 (`mini1-pcm`). URL проверяется по `network_allow` на всех редиректах (до 5, без понижения `HTTPS -> HTTP` и без `user:pass@`), трафик идёт через VPN-маршрут «Плагины»; `connect_timeout = 10 с`, `read_timeout = 20 с`, без общего таймаута на весь поток, 1x автопереподключение по `Range`; при `start_sec > 0.5` и `duration > 1.0` выполняет `Range`-перемотку.
    - `jarvis.audio.stop()` -> `true` (также вызывается ядром автоматически при отключении/остановке плагина и уничтожении VM).
    - `jarvis.audio.set_gain(v)` -> `true` (`0.0..1.0`, по умолчанию `0.475`; ядро автоматически применяет ducking `volume({ v })` напрямую к `jarvis.audio`, даже если функция `volume` в `main.lua` не экспортирована).
    - `jarvis.audio.state()` -> `{ active, playing, buffering, ended, pos, dur, error, generation }`.

### Возвращаемая таблица `main.lua`

```lua
local function safe_get_json(url)
  local ok_req, res = pcall(jarvis.fetch, url, { timeout_ms = 6000 })
  if not ok_req then
    return nil, "Ошибка сети: " .. tostring(res)
  end
  if not res.ok then
    return nil, "Сервис вернул HTTP " .. tostring(res.status)
  end
  local ok_json, data = pcall(jarvis.json.decode, res.body)
  if not ok_json or type(data) ~= "table" then
    return nil, "Некорректный JSON в ответе"
  end
  return data, nil
end

return {
  init = function()
    jarvis.status("Готов")
  end,

  configure = function(settings)
    -- jarvis.settings уже обновлён
    jarvis.status("Настройки применены")
  end,

  command = function(text, ctx)
    -- text уже нормализован: нижний регистр, ё -> е, без пунктуации, без «джарвис»
    -- ctx.speaker = { id, name, profile_id, score, confident }, если голос записан в панели и узнан.
    -- Не узнан: ctx == nil, поэтому проверяйте `ctx and ctx.speaker`. Привязывайте данные к id, имя может смениться.
    -- С 0.11.9 то же приходит вторым аргументом в handler инструмента: handler = function(args, ctx) ... end
    if text == "проверь мой сервис" or text == "статус моего сервиса" then
      return "Сервис работает штатно."
    end
    return nil
  end,

  tools = {
    {
      name = "my_service_query",
      description = "Получает данные из моего сервиса по запросу пользователя.",
      parameters = {
        type = "object",
        properties = {
          query = { type = "string", description = "Что нужно найти" },
        },
        required = { "query" },
      },
      handler = function(args)
        local q = type(args) == "table" and tostring(args.query or "") or ""
        if q == "" then return "Укажите запрос." end
        local data, err = safe_get_json("https://api.example.com/search?q=" .. jarvis.urlencode(q))
        if err then return err end
        return tostring(data.summary or "Ничего не найдено.")
      end,
    },
  },
}
```

### Живая страница плагина (`0.11.9+`)

Страница настроек строится по `settings` из `plugin.json`. С `"live_page": true` плагин дополняет её на ходу: подставляет варианты в списки, меняет подсказки и значения, прячет лишние поля. Источник любой: JSON из папки плагина, ответ сервера, `jarvis.store`.

```lua
page_render = function(req)
  local cities = jarvis.json.read("cities.json") or {}   -- { { "id": "msk", "name": "Москва" }, ... }
  local options = {}
  for _, c in ipairs(cities) do options[#options + 1] = { value = c.id, label = c.name } end
  return { fields = { city = { options = options, hint = "Всего: " .. #cities } } }
end
```

- Панель вызывает `page_render(req)` при открытии страницы и после каждой правки поля. `req.values` — что сейчас стоит в полях, даже если не нажали «Сохранить»; `req.changed` — какое поле поменяли. Паролей в `req.values` нет, бери их из `jarvis.settings`. На ответ есть **15 с**.
- `fields[ключ]` меняет только поля, объявленные в `settings`:
  - `options` — варианты для `select`: строки, числа или `{ value, label }`, до 500. В `plugin.json` у такого поля **не указывай** `options`, иначе ядро примет только их;
  - `label`, `hint`, `unit`, `min`, `max`, `step`, `hidden = true`;
  - `value` — подставить значение в поле. Сохранит его человек кнопкой. Для `password` не действует;
  - `fields` — то же для полей внутри `table`, `repeater` и `sequence`.
- `checklist` — массив идентификаторов сохранённых строк для `repeater` с полями `tool` (`select`) и `enabled` (`bool`). Передайте строки в `value`, а подписи — в `fields.tool.options`. Панель рисует список переключателей и применяет изменения через штатное сохранение настроек. При последующей отрисовке не подставляйте `value`, если пользователь уже меняет черновик.
- `min` и `max` меняют только ползунок на странице. При сохранении ядро проверяет границы из `plugin.json`.
- Не ходи в сеть на каждый вызов: запомни ответ и обновляй по таймеру.
- Rust: тот же запрос `"panel.page.render"`.
- Готовый пример, где списки зависят друг от друга: [`plugins/examples/lua-recipes`](../plugins/examples/lua-recipes).

### Контракты провайдеров (если указаны в `provides`)
- `"llm"` -> `chat(req)`: `req = { messages, model, tools }`; вернуть строку или `{ text = "", tool_calls = { { id = "call_1", name = "...", arguments = "{...}" } } }`.
  - В режиме **GPT-Live по подписке** (кроме Dot) поле профиля `live_delegate_plugin` задаёт ID текстового плагина для делегированных вопросов. Пустое значение сохраняет штатную модель. В панели откройте ассистента → Модель → Кому GPT-Live передаёт вопросы.
  - Голосовой сервис получает инструкцию делегировать каждую содержательную просьбу. Событие делегирования создаёт сам GPT-Live, поэтому дословная передача каждой реплики не гарантируется. Обычная расшифровка речи не запускает второй запрос.
  - При делегировании плагин получает краткую системную инструкцию для озвучки, текст текущей задачи и пустой набор инструментов. Ядро не добавляет журнал колонки, название модели или локальные инструменты. Плагин сам отвечает за контекст, доступ к данным и действия. Верните готовый ответ для озвучки. При ошибке, отключении или удалении плагина ядро возвращает сообщение о недоступности без вызова штатной модели.
  - Для проверки задайте вопрос и уточнение, затем отключите выбранный плагин и повторите вопрос. Проверьте, что делегированная задача завершилась сообщением об ошибке. Для возврата выберите «Штатная модель ChatGPT».
- `"stt"` -> `transcribe(req)`: `req = { audio_b64, format = "wav", rate = 16000, model, language }`; вернуть `{ text = "..." }` или строку.
- `"tts"` -> `speak(req)` (+ опционально `voices()`): `req = { text, voice, model, language, stream = true? }`; вернуть `{ audio = "<base64 PCM16 mono LE>", rate = 16000|24000|48000 }`. `voices()` возвращает `{ { id = "...", name = "...", note = "..." }, ... }`.
  - **Потоковый TTS (опционально, при `req.stream == true`):** чтобы не буферизовать весь PCM в Lua и не гонять мегабайты через `base64`, `speak(req)` может вернуть дескриптор HTTP-запроса `{ stream = { url, method = "POST"|"GET", headers = {...}, body = "..." | body_base64 = "...", rate = 16000|24000|48000, format = "pcm"|"wav", timeout_ms = 20000 }, fallback_on_error = true }`. Ядро проверяет право `"network"`, `network_allow`, редиректы и маршрут VPN, открывает keep-alive поток и льёт PCM-чанки сразу в плеер (с мгновенным обрывом при «Стоп»/перебивании). Если до начала звука пришла HTTP-ошибка и задано `fallback_on_error = true`, ядро повторно вызывает `speak` с `stream = false, stream_error_status = <код>` для ротации ключей/запасной модели.
- `"music"` -> `music(req)` (+ опционально `volume(req)`): `req = { op, args }`, возвращает `{ state = remote_state(), value = ... }`. Эталонный официальный Lua-плагин: [`newfpv/yajarvis-plugin-yandex-music`](https://github.com/newfpv/yajarvis-plugin-yandex-music).
  - **Новое в `0.11.0+` для музыкальных провайдеров:**
    - **Запуск с пустого плеера (`autoplay`):** при нажатии Play в пустом плеере (`POST /api/music { action: "start" }`) ядро вызывает `op == "play"` с `args.autoplay == true`. Плагин может сам выбрать трек или подборку; при неудаче верни `{ error = "…", state = … }`. Ядро перебирает провайдеры (`preferred` -> `yandex-music` -> `youtube` -> остальные готовые). Помечайте обязательные настройки `"required": true`.
    - **`snapshot` поля `0.11.0+`:** отдавайте `can_reorder = true` (включает drag-and-drop перестановку в очереди и `queue_play`), `repeat_mode = "off" | "all" | "one"` (в дополнение к `["repeat"]: bool`), `can_like = true` + `liked_ids` (для отображения лайков), опц. `can_next`, `wave`, `album`, `cover`, `link`, `Updated = jarvis.now()` в элементах `history` (ядро объединяет до **50** треков).
    - **Перестановка и запуск из очереди:** `queue_move` принимает `{ index, to, expected, target }` (`0`-based индексы + проверка ID треков); `queue_play` и `unqueue` / `queue_remove` принимают `{ index, expected? }` (добавление в очередь `enqueue` другого провайдера при активной музыке блокируется ядром).
    - **`repeat` и `related`:** `repeat` получает `{ mode = "off"|"all"|"one", on = (mode == "one") }`; `related` получает `{ play = true }` (если не поддержан, ядро делает fallback на `radio({ on = true })` -> `next`).
    - **`play_liked` и `play_playlist`:** дополнительно принимают `0`-based `args.index` для запуска с выбранного трека.
    - **`library` и `playlist_items` (`0.11.0+`):** `library({ refresh? })` возвращает `{ liked (bool|array), liked_count, sections ({ id, label, icon?, kind?: "playlist"|"mix"|"wave", count?, query? }), playlists ({ ID, Title, Author?, Thumb?, Count?, Generated?, Liked? }), albums, artists }` — панель строит левое дерево источников плеера; `playlist_items({ id, refresh? })` (`id == "liked"` для избранного) возвращает `{ items, tracks, title? }`.
    - **`like` / `dislike`:** `like` получает `{ id?, liked = true|false, title?, author? }` (панель шлёт `liked = false` для `unlike`); при отсутствии `dislike` ядро вызывает `like({ liked = false })`.
    - **Обложки для цветомузыки Миди (`music_art.rs`) и `VoicePauseToken`:** обложка в `Art` / `cover` должна быть публичным `http(s)` без приватных IP и нестандартных портов (либо `data:image/*;base64,...`), `<= 2 МБ`, `<= 2400x2400 px` (WebP/PNG/JPEG). Честно обновляйте `playing`/`paused` в `pause`/`resume` (и в `0.11.0+` при отсутствии `state` в ответе `pause`/`resume` ядро само обновит `playing`/`paused`).
    - **Прогресс, главы и управление экраном часов (`display`):** в `state` (`remote_state()` / событие `music.state`) можно передавать необязательные поля `dur` (длительность текущего трека/главы в секундах; иначе берётся `cur.Duration`), `total_pos` и `total_dur` (прошедшее время и общая длительность всей книги в секундах), `chapter` и `chapters` (номер текущей главы и всего глав, с `1`), а также объект `display` для переопределения экрана часов, пока играет именно этот плагин (без `display` используется общая настройка колонки):
      - `display.mode`: `"elapsed"` | `"remaining"` | `"total_elapsed"` | `"total_remaining"` | `"bars"` | `"eyes"` | `"title"` | `"off"` (не задан — общая настройка колонки);
      - `display.chapter`: `true|false` — чередовать ли время с номером главы (`2-16` / `2/16`), по умолчанию `true`, если переданы `chapter` и `chapters`;
      - `display.text`: произвольный короткий текст для экрана часов вместо времени/эквалайзера (до 4 знаков на Мини 2 / Станции 3, длиннее 4 знаков — бегущей строкой на Миди / Мини 3).

---

## 5. Точный контракт Rust (`kind: "rust"`)

### `Cargo.toml`

```toml
[package]
name = "my-plugin"
version = "1.0.0"
edition = "2024"

[dependencies]
jarvis-plugin-sdk = { git = "https://github.com/newfpv/YaJarvis", package = "jarvis-plugin-sdk", features = ["process"] }
serde_json = "1"
tokio = { version = "1", features = ["rt", "macros", "process", "sync", "time"] }

[profile.release]
opt-level = "z"
lto = true
codegen-units = 1
strip = true
```

### Методы RPC, форматы и жёсткие таймауты (`0.11.0+`)

| Метод | Вход | Выход | Таймаут |
| :--- | :--- | :--- | :--- |
| `init` | `Init { settings, info }` в `process::serve` | `Ok(Box::new(plugin))` / `Err(msg)` | **5 с** (при провале установка откатывается!) |
| `configure` | `Plugin::configure(&self, settings)` | обновить внутренний `RwLock`/`Mutex` | **5 с** |
| `"command"` | `params`: JSON-строка (нормализованная фраза) | `Ok(json!("Ответ"))`, `{ handled, answer, state? }`, `{ passthrough: true }` или `Ok(Value::Null)` | **2 с** |
| `"event"` | `{ type, ts, profile, engine, ... }` | `Ok(Value::Null)` (при `provides`/`permissions` `"events"`) | **2 с** |
| `"voice.command"` | `{ source, phrase, text }` | `{ status: "handled"\|"declined"\|"failed", answer? }` | **15–20 с** |
| `"panel.action"` | `{ action, step, value }` | `{ message }` или `{ prompt: { step, type, label, options? } }` | **21 с** |
| `"tool"` | `params`: `{"name": "...", "arguments": {...}, "caller"?: "id", "request_id"?: "..."}` (`caller`/`request_id` есть, когда зовёт другой плагин, `0.11.2+`) | `Ok(json!("Ответ"))`, любой JSON или `Err(msg)` | **15 с** (от плагинов: их `timeout_ms`, до 60 с) |
| `"llm.chat"` | `{ messages, model, tools }` | строка или `{ text, tool_calls }` | **30 с** |
| `"stt.transcribe"` | `{ audio_b64, format, rate, model, language }` | `{ text }` или строка | **45 с** |
| `"tts.speak"` | `{ text, voice, model, language }` | `{ audio, rate }` | **45 с** |
| `"tts.voices"` | `Value::Null` | `[{ "id": "...", "name": "..." }]` | **5 с** |
| `"music"` | `{ op, args }` *(state, snapshot, play, enqueue, search, library, playlist_items, queue_move, queue_play, repeat, ...)* | `{ value, state }` или `{ error, state }` (`play` не блокируется, звук в `tokio::spawn`) | **10 / 30 / 70 с** |
| `"volume"` | `{ v: 0.0..=1.0 }` (приглушение при речи) | `Ok(Value::Null)` (опционально) | **3 с** |
| `"shutdown"` | вызывает `Plugin::stop(&self)` | выход из процесса | **1 с** |

Дополнение API 2 — [SETTINGS-CONDITIONS](SETTINGS-CONDITIONS.ru.md).

Дополнение API 2 — [REALTIME-PROFILES](REALTIME-PROFILES.ru.md).

Дополнение API 2 — [REALTIME-READBACK](REALTIME-READBACK.ru.md).

Дополнение API 2 — [REALTIME-EVENTS](REALTIME-EVENTS.ru.md).

### Супервизор и вывод аудио (`0.11.0+`)
- Рабочая директория (`std::env::current_dir()`): `/data/opt/jarvisd/plugins/<id>/data`. Всё в `./` сохраняется при обновлениях.
- Остальные файлы из ZIP лежат в родительской директории (`current_dir().parent()`) с правами `0644`.
- Переменные окружения пустые (`env_clear()`). Задавай `PATH` явно при запуске любых команд.
- Ошибки `Err(String)` ядро обрезает до 300 символов и передаёт в LLM/панель (`panel.action` маскируется от утечки PIN/секретов).
- Супервизор перезапускает упавший/таймаутнувший процесс до 3 раз (`1с / 2с / 4с` backoff, сброс счётчика через 60 с работы). Отменяемые операции `music` (кроме `enqueue`) при `stop` убивают процесс и перезапускают его чистым.
- **`api: 2` (`0.11.2+`):** вместо `process::serve` вызывай `process::serve_rpc(|init, host| ...)`. Запросы ядра приходят в `Plugin::request` параллельно (до 24), а `host: HostLink` позволяет звать ядро в ответ:
  - `host.plugins().await` -> список, `host.call_plugin("id", "tool", json!({...}), 15000).await` -> `{ ok, result | error+code, request_id, ms }` (право `plugins`);
  - `host.spectrum().await` -> то же, что `jarvis.music.spectrum()` (право `spectrum`);
  - `host.call("say", json!({"text": "..."}), dur)` (право `say`);
  - `host.call("dialog.close", json!({"now": false}), dur)` и `host.call("dialog.active", json!({}), dur)` -> `true|false` (право `dialog`, `0.11.6+`);
  - `host.call("dialog.start", json!({"text": "Как прошёл день?"}), dur)` -> `{ "ok": true }` или `{ "ok": false, "reason": "..." }` (право `dialog.start` и согласие в панели, причины отказа те же, что у `jarvis.dialog.start` в Lua).
  - Для инструкций передай `json!({"text": "Как прошёл день?", "prompt": "Говори коротко и с юмором."})` и запроси отдельное право `dialog.prompt`.
  - `host.complete_dialog(ticket, result)` для отложенных результатов голосового инструмента (экспериментальный API, право `dialog.complete`). [Контракт и ограничения](DIALOG-COMPLETE.md).
  - `dialog.rephrase` с одноимённым правом и `init.info["dialog_rephrase"] == true` принимает `{"prompt":"…","text":"…"}` (до 8192 байт каждое поле). Возвращает текст модели активного профиля без истории и инструментов. Таймаут модели — 4 с. Запрос может быть платным.
  - Если `init.info["dialog_prompt"] == true`, плагин может задать вопрос и начать разговор без слова активации. Сначала вызовите `host.call("dialog.announce", json!({"text": "Продолжить?"}), dur)` (права `say` и `dialog`, 1–600 символов). Вызов ждёт окончания озвучки, поэтому дайте ему 45 секунд. В ночном режиме, при «Не беспокоить» и выключенном звуке возвращает `false`, при занятой колонке — ошибку. Ночью громче ночной громкости колонки не прозвучит. Необязательные параметры: `profile`, `volume` (1–10), `respect_night` (по умолчанию `true`).
  - При `init.info["dialog_cancel_announcement"] == true` передайте в `dialog.announce` уникальный `id` (1–160 байт). Чтобы прервать только это объявление, вызовите параллельно `dialog.cancel_announcement` с тем же `id`. Возвращает `false`, если объявление уже закончилось или принадлежит другому плагину. Перед следующей озвучкой дождитесь завершения первого вызова.
  - Только после успешной озвучки (`true`) вызовите `host.call("dialog.listen", json!({}), dur)` (права `dialog` и `dialog.listen`, а ещё согласие хозяина колонки: переключатель «Начинать голосовой диалог» на странице плагина, по умолчанию выключен; без него придёт ошибка). `false` — микрофон выключен, идёт звонок, звенит таймер или включён режим «Не беспокоить». Это запрос на запуск обычного разговора, не текст ответа. Дождитесь события `dialog.listening` с `source` равным `plugin:<id>`; при отказе, таймауте или `dialog.ended` не принимайте следующую произвольную команду за ответ.
  - без права ядро отвечает ошибкой `Метод «…» недоступен плагину`.
- **Realtime-провайдер (`provides: ["realtime"]`, только `api: 2`, `0.11.2+`):** плагин подключает свою speech-to-speech модель (Qwen Realtime и т.п.), а микрофон, плеер, перебивания, журнал и инструменты Джарвиса остаются у ядра. Плагин появляется в профиле ассистента в списке «Голосовой режим» (движок профиля = `id` плагина). `id` не может совпадать с движками ядра (`openai`, `gemini`, `grok`, `chatgpt`, `elevenlabs`, `eleven_realtime`, `live`, `classic`).
  - Ядро -> плагин:
    - `"realtime.open"` `{ id, instructions, voice, model, language, input_rate: 16000, tools: [ {type:"function", name, description, parameters} ] }` -> `{ rate: 24000, model?: "..." }` (частота голоса модели 8000..48000; таймаут **20 с**). `id` — номер разговора, он есть во всех вызовах.
    - `"realtime.feed"` `{ id, pcm }` — микрофон, base64 PCM16 mono LE 16 кГц, каждые 20 мс (до 3200 отсчётов за раз; таймаут 3 с, отвечай сразу).
    - `"realtime.say"` `{ id, text }` — произнести ровно эту фразу (таймаут 20 с).
    - `"realtime.close"` `{ id }` — разговор закончен.
  - Плагин -> ядро (через `HostLink`):
    - `host.realtime_event(id, kind, value, final)`, где `kind`: `"audio"` (`value` — base64 PCM16 mono LE на частоте из `rate`, до ~2 с за раз), `"user"` (расшифровка речи человека, `final = true` для окончательной), `"bot"` (текст ответа), `"speech_started"` (человек заговорил — ядро обрывает голос модели), `"heard"`, `"model"`, `"working"` (`value` ±1, модель занята инструментом), `"error"` (`value` — текст), `"closed"` (соединение с моделью закрылось).
    - `host.realtime_tool(id, name, arguments)` -> текст результата инструмента Джарвиса (музыка, умный дом, таймеры, инструменты плагинов). Таймаут как у ядра: 15 с, `play_music` 35 с.
- **Вывод PCM (`music.pcm`, `0.11.3+`):** Rust-плагин с `api: 2`, `provides: ["music"]` и правом `"music.pcm"` отдаёт PCM16 LE stereo 48 кГц через Room EQ, мультирум, стереопару и Bluetooth: `host.call("music.pcm", json!({ "first": true|false, "pcm": "<base64>" }), timeout)`. До 30 720 символов Base64 за вызов, число байтов кратно 4, `first: true` начинает новый поток, пустой `pcm` завершает его. Ответ `null` (выводи звук сам) или `{ active, paced, pcm, device? }`: выводи `pcm` из ответа, при `paced: true` темп держит ядро, `device` — выход Bluetooth. На Bluetooth ядро может играть само, вместе с голосом: тогда `pcm` пустой, а `device` нет. Если весь звук идёт этим путём и громкость следует `volume`, верни в `state` поле `"mixed": true`: ядро приглушит музыку под голосом, а не поставит на паузу. С тем же правом доступны события `music.state`, `music.play`, `music.related_end`. Без права ядро ответит ошибкой.

Для потокового STT в Classic быстро подтверждайте приём PCM и освобождайте сессию после Cancel. Когда VAD фиксирует конец фразы, ядро ждёт финал до пяти секунд. В этот срок входит очередь PCM. Для совместимости со старыми хостами сохраните `stt.transcribe`. [Контракт Streaming STT](CLASSIC-STREAMING-STT.md).

### Эталонный шаблон `src/main.rs`

```rust
use jarvis_plugin_sdk::{Map, Plugin, Response, Value, json, process};
use std::sync::{Arc, RwLock};
use tokio::process::Command;

const DEFAULT_PATH: &str = "/opt/sbin:/opt/bin:/usr/sbin:/usr/bin:/sbin:/bin";

#[derive(Clone)]
struct State {
    enabled: bool,
}

struct MyPlugin {
    state: Arc<RwLock<State>>,
}

impl MyPlugin {
    fn from_settings(settings: &Map<String, Value>) -> State {
        State {
            enabled: settings.get("enabled").and_then(Value::as_bool).unwrap_or(true),
        }
    }
}

async fn run_sh(cmd: &str) -> Result<String, String> {
    let out = Command::new("/bin/sh")
        .args(["-c", cmd])
        .env("PATH", DEFAULT_PATH)
        .output()
        .await
        .map_err(|e| format!("не удалось запустить /bin/sh: {e}"))?;
    let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
    if out.status.success() {
        Ok(stdout)
    } else {
        let msg = if !stderr.is_empty() { stderr } else { stdout };
        Err(if msg.is_empty() {
            format!("код выхода {}", out.status)
        } else {
            msg
        })
    }
}

impl Plugin for MyPlugin {
    // ПЛОСКИЙ формат! Без вложенного ключа "function"!
    fn tools(&self) -> Vec<Value> {
        vec![json!({
            "type": "function",
            "name": "my_plugin_action",
            "description": "Выполняет действие моего плагина и возвращает короткий результат.",
            "parameters": {
                "type": "object",
                "properties": {
                    "mode": {
                        "type": "string",
                        "enum": ["status", "restart"],
                        "description": "Режим работы"
                    }
                },
                "required": ["mode"]
            }
        })]
    }

    fn configure(&self, settings: Map<String, Value>) {
        if let Ok(mut st) = self.state.write() {
            *st = Self::from_settings(&settings);
        }
    }

    fn request(&self, method: &str, params: Value) -> Response<'_> {
        // Копируем method до Box::pin, чтобы избежать ошибки lifetime на &str
        let method = method.to_owned();
        let state = self.state.clone();

        Box::pin(async move {
            match method.as_str() {
                "command" => {
                    let text = params.as_str().unwrap_or("");
                    match text {
                        "статус плагина" => {
                            let on = state.read().map(|s| s.enabled).unwrap_or(false);
                            Ok(json!(if on { "Плагин включён." } else { "Плагин выключен." }))
                        }
                        "перезапусти плагин" => {
                            // Таймаут command = 2 с -> долгую работу уносим в фон!
                            tokio::spawn(async move {
                                if let Err(e) = run_sh("echo restarted").await {
                                    eprintln!("my-plugin: bg error: {e}");
                                }
                            });
                            Ok(json!("Запустил перезапуск в фоне."))
                        }
                        _ => Ok(Value::Null),
                    }
                }
                "tool" => {
                    let name = params["name"].as_str().unwrap_or("");
                    let args = &params["arguments"];
                    match name {
                        "my_plugin_action" => {
                            let mode = args["mode"].as_str().unwrap_or("status");
                            match mode {
                                "status" => Ok(json!("Работает штатно.")),
                                "restart" => {
                                    tokio::spawn(async move {
                                        let _ = run_sh("echo restarted").await;
                                    });
                                    Ok(json!("Перезапуск запущен в фоне."))
                                }
                                _ => Err(format!("Неизвестный режим: {mode}")),
                            }
                        }
                        _ => Err(format!("Неизвестный инструмент: {name}")),
                    }
                }
                _ => Ok(Value::Null),
            }
        })
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> std::io::Result<()> {
    process::serve(|init| {
        Ok(Box::new(MyPlugin {
            state: Arc::new(RwLock::new(MyPlugin::from_settings(&init.settings))),
        }))
    })
    .await
}
```

---

## 6. Готовые шаблоны GitHub Actions для автоматических релизов

Если создаёшь репозиторий плагина с нуля, сразу добавь подходящий workflow в `.github/workflows/release.yml`, чтобы при пуше тега `v1.0.0` GitHub сам собрал и опубликовал правильный ZIP!

### Вариант A: Lua-плагин (`.github/workflows/release.yml`)

```yaml
name: Release plugin
on:
  push:
    tags: ['v*']
permissions:
  contents: write
jobs:
  release:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4
      - name: Validate manifest and pack jarvis-plugin.zip
        run: |
          jq -e '.kind == "lua" and .api == 1 and (.id | test("^[a-z0-9][a-z0-9-]{1,31}$"))' plugin.json >/dev/null
          test -f "$(jq -r .main plugin.json)"
          rm -f jarvis-plugin.zip
          zip -j jarvis-plugin.zip plugin.json "$(jq -r .main plugin.json)"
      - name: Publish GitHub Release
        env:
          GH_TOKEN: ${{ github.token }}
        run: |
          gh release create "${GITHUB_REF_NAME}" jarvis-plugin.zip --title "${GITHUB_REF_NAME}" --generate-notes
```

### Вариант B: Rust-плагин (`.github/workflows/release.yml`)

```yaml
name: Release Rust plugin
on:
  push:
    tags: ['v*']
permissions:
  contents: write
jobs:
  release:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4
      - uses: dtolnay/rust-toolchain@stable
        with:
          targets: aarch64-unknown-linux-musl,armv7-unknown-linux-musleabihf
      - uses: mlugg/setup-zig@v2
        with:
          version: 0.15.2
      - run: cargo install cargo-zigbuild --locked
      - name: Build arm64 & armv7 packages
        run: |
          BIN="$(jq -r .main plugin.json)"
          pack() {
            target="$1"; arch="$2"
            cargo zigbuild --release --target "$target"
            rm -rf "dist/$arch" "jarvis-plugin-$arch.zip"
            mkdir -p "dist/$arch"
            cp "target/$target/release/$BIN" "dist/$arch/$BIN"
            jq --arg a "$arch" '.arch = $a' plugin.json > "dist/$arch/plugin.json"
            jq -e --arg a "$arch" '.kind == "rust" and .api == 1 and .arch == $a' "dist/$arch/plugin.json" >/dev/null
            (cd "dist/$arch" && zip -r "../../jarvis-plugin-$arch.zip" .)
          }
          pack aarch64-unknown-linux-musl arm64
          pack armv7-unknown-linux-musleabihf armv7
      - name: Publish GitHub Release
        env:
          GH_TOKEN: ${{ github.token }}
        run: |
          gh release create "${GITHUB_REF_NAME}" jarvis-plugin-arm64.zip jarvis-plugin-armv7.zip \
            --title "${GITHUB_REF_NAME}" --generate-notes
```

---

## 7. Обязательная самопроверка агента перед завершением

Перед тем как отдавать код пользователю, проверь каждый пункт:

1. **Манифест `plugin.json`**:
   - валидный JSON, `"api": 1`, `"kind"` это `"lua"` или `"rust"`;
   - `"id"` соответствует `^[a-z0-9][a-z0-9-]{1,31}$` и не входит в список официальных ID;
   - `"category"` из 9 допустимых значений;
   - `"types"`, если указано, содержит 1–3 допустимых значения без повторов;
   - `"icon"` из 20 встроенных иконок панели;
   - `"main"` реально совпадает с именем файла скрипта или бинарника;
   - в `permissions` нет ничего лишнего: владелец увидит весь список перед установкой;
   - внутри коллекций `table`/`repeater`/`sequence` нет `"type": "password"`, а все правила `network_allow` валидны.
2. **Для Lua**:
   - нет `os`, `io`, `require`, `package`, `debug`, `coroutine`, `load`, `dofile`, `loadfile`, `string.lower` по кириллице;
   - все используемые `jarvis.fetch` / `jarvis.store` / `jarvis.timers` / `jarvis.say` / `tools` / `command` имеют соответствующие права в `permissions`, а все хосты URL есть в `network_allow`;
   - `jarvis.fetch` и `jarvis.json.decode` обёрнуты в `pcall`;
   - `provides` строго совпадает с экспортами `chat` / `transcribe` / `speak` / `music`;
   - для гарантированно пустых JSON-массивов (`next`, `items`, `playlists`, `tracks`, `sections`, `liked_ids`) используется `jarvis.json.decode("[]")`, а не `{}`;
   - при использовании `jarvis.audio.*` или `jarvis.md5()` указан минимум `"min_core": "0.10.35"`, а для новых фич `0.11.0+` (коллекции, CIDR, `queue_move`, `repeat.mode`, `sections`) — `"min_core": "0.11.0"`;
   - `command(text)` возвращает `nil` на чужие фразы и не перехватывает случайные подстроки.
3. **Для Rust**:
   - `Plugin::tools()` возвращает **плоский** JSON без вложенного `"function"`;
   - нет `println!` / вывода в `stdout`;
   - все внешние команды запускаются через `/bin/sh` с явным `.env("PATH", ...)`;
   - в `init` и `command` нет блокирующих операций дольше 1 с (долгие задачи в `tokio::spawn`);
   - `configure()` обновляет живое состояние без перезапуска;
   - при сбое возвращается `Err(...)`, а не `Ok("ошибка...")`;
   - `Plugin::request` компилируется без ошибок лайфтайма (`let method = method.to_owned();`);
   - `build.sh` / CI подставляет `"arch": "armv7"` в `jarvis-plugin-armv7.zip` и `"arch": "arm64"` в `jarvis-plugin-arm64.zip`.
4. **Инструкция для пользователя в конце ответа**:
   - напомни создать **новый публичный репозиторий (не форк!)** с именем `yajarvis-<id>`, добавить в **About -> Topics** темы `yajarvis-plugin` и `yajarvis-<category>`, держать актуальный `plugin.json` на теге релиза и опубликовать обычный **GitHub Release** (не Draft / не Pre-release) с `jarvis-plugin.zip` или `jarvis-plugin-arm64.zip` / `jarvis-plugin-armv7.zip`.

Для голосового доступа объявите `command_prefixes` для запросов после штатного вызова (`voice.command` 15 с), `wake_phrase` для отдельного слова из словаря станции или оба поля, и реализуйте `voice.command` (Rust) / `voice_command` (Lua с правом `commands`). Используйте `local_stt` только для распознавателя на устройстве или в домашней сети.
