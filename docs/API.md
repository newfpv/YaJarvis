# API колонки

Веб-панель YaJarvis работает через обычный HTTP API, и им же могут пользоваться скрипты и ИИ-агенты. Адрес тот же, что у панели: `http://<ip колонки>:8080`. Если порт 8080 занят прошивкой, панель открывается на 8088, 8081 или 8090.

По умолчанию API отвечает только из домашней сети. Не открывайте порт в интернет: пароль панели даёт полный доступ к колонке.

## Два способа доступа

| | Токен моста | Вход по паролю |
|---|---|---|
| Для чего | Дать агенту управление колонкой без пароля | Настройки, обновления, плагины, журналы |
| Что доступно | Только `/api/ha/*` | Все методы |
| Как передать | `Authorization: Bearer <токен>` | Cookie после `/api/login` и заголовок `X-Jarvis: 1` |

Токен создаётся в панели, в настройках Home Assistant. Сам Home Assistant для этого не нужен. Если агенту хватает разговора, музыки, громкости и таймеров, давайте ему токен, а не пароль.

### Вход по паролю

```bash
curl -c jarvis.cookie -H 'X-Jarvis: 1' -H 'Content-Type: application/json' \
  -d '{"password":"ПАРОЛЬ"}' http://192.168.1.50:8080/api/login

curl -b jarvis.cookie http://192.168.1.50:8080/api/state
```

Cookie действует 30 дней. Заголовок `X-Jarvis: 1` нужен для всех запросов, кроме `GET`. После пяти неверных паролей колонка ненадолго перестаёт принимать вход с этого адреса и отвечает `429`.

## Ответы и ошибки

Тело запроса и ответа в JSON. При ошибке приходит `{"error":"текст"}`.

| Код | Что значит |
|---|---|
| 400 | Неверный запрос или действие сейчас невозможно, причина в `error` |
| 401 | Нет входа или токен не подошёл |
| 403 | Запрос не из домашней сети или нет заголовка `X-Jarvis` |
| 428 | Пароль панели ещё не задан |
| 429 | Слишком много попыток входа |

`GET /healthz` работает без входа и показывает, запущено ли ядро, его версию и состояние микрофона.

## Методы с токеном

### `GET /api/ha/status`

Состояние колонки: громкость, разговор, музыка, таймеры, активный ассистент.

### `POST /api/ha/ask`

Задать вопрос ассистенту и получить ответ текстом. Команды он тоже выполняет.

```json
{"text": "включи музыку", "speak": false}
```

Ответ: `{"ok": true, "answer": "Включил."}`. С `speak: true` колонка ещё и произнесёт ответ. Ответ может идти десятки секунд, ставьте таймаут не меньше минуты.

### `POST /api/ha/announce`

Произнести текст.

```json
{"text": "Стирка закончилась", "volume": 40, "wait": false}
```

Необязательные поля: `profile` (чьим голосом), `chime`, `sound`, `led_color`, `led_seconds`, `respect_night`, `rewrite_as_jarvis`, `force`.

### `POST /api/ha/action`

Одно действие за запрос, поле `action`:

| `action` | Поля |
|---|---|
| `volume` | `level` от 0 до 10 или `delta` |
| `voice_volume` | `level` от 10 до 100 или `delta` |
| `mute` | `muted` |
| `talk`, `stop` | начать разговор, остановить всё |
| `profile` | `profile`: id или название ассистента |
| `music` | `op`: `play`, `enqueue`, `pause`, `resume`, `next`, `prev`, `stop`; для `play` и `enqueue` нужен `query`, `source` необязателен |
| `timer` | `op`: `list`, `add` (`seconds`, `label`), `delete` (`id`), `dismiss` |
| `led` | `mode`: `listening`, `thinking`, `speaking`, `alarm`, `error`, `bluetooth`, `off`; `color`, `brightness`, `seconds` |
| `sound` | `kind`: `turn_on`, `turn_off`, `error`, `volume`, `timer` |
| `night`, `wake` | `enabled` |

```bash
curl -H 'Authorization: Bearer ТОКЕН' -H 'Content-Type: application/json' \
  -d '{"action":"music","op":"play","query":"Кино"}' http://192.168.1.50:8080/api/ha/action
```

## Методы с паролем

### Состояние

| Метод | Что возвращает |
|---|---|
| `GET /api/state` | Все настройки и состояние, ключи скрыты |
| `GET /api/journal` | Последние разговоры |
| `GET /api/logs` | Журнал ядра |
| `GET /api/logs/hardware` | Микрофоны, подсветка, звук |
| `GET /api/logs/report` | Отчёт для разработчика, ключи и адреса вырезаны |

### Обновление

| Метод | Тело |
|---|---|
| `GET /api/update` | Текущая и доступная версии |
| `POST /api/update/check` | Проверить сейчас |
| `POST /api/update/install` | Установить найденное обновление |
| `PUT /api/update` | `auto`, `auto_official`, `check` |

Во время разговора или музыки обновление не ставится, придёт `400`. После установки ядро перезапускается, соединение на несколько секунд пропадает. Дождитесь новой версии в `/healthz`.

### Настройки

`PUT /api/settings` меняет только переданные поля. Названия полей те же, что в `GET /api/state`. Сначала прочитайте состояние, потом отправьте одно изменённое поле:

```bash
curl -b jarvis.cookie -X PUT -H 'X-Jarvis: 1' -H 'Content-Type: application/json' \
  -d '{"music_source":"youtube"}' http://192.168.1.50:8080/api/settings
```

Ночник по расписанию (`0.11.10+`): `{"lamp_schedule": {"enabled": true, "lamp": "night", "from": "22:00", "to": "07:00"}}`. `lamp` — `night`, `lava` или `candle` (какие есть на колонке, видно в `GET /api/leds/lamp`). Как и у `night`, меняются только переданные поля. Лампа загорается в `from` и гаснет в `to`; если её выключить или сменить посреди окна, расписание до следующей границы её не трогает. После перезапуска ядра внутри окна лампа загорится снова.

`POST /api/speaker/volume` ставит громкость: `{"percent": 40}`.

### Разговор и музыка

| Метод | Тело |
|---|---|
| `POST /api/say` | `text`, `speak`, `wait`. С `wait: true` ответ придёт в поле `reply` |
| `POST /api/talk`, `POST /api/stop` | Без тела |
| `GET /api/music` | Что играет, очередь и источники |
| `POST /api/music` | `action`: `play` и `queue` с `query`, `pause`, `resume`, `next`, `prev`, `stop`, `seek` с `sec`, `repeat` с `mode`. Необязательное `source` выбирает сервис |
| `GET /api/music/search?q=` | Поиск |

### Таймеры и будильники

| Метод | Тело |
|---|---|
| `GET /api/timers` | Список |
| `POST /api/timers` | Таймер: `{"kind":"timer","seconds":300,"label":"чай"}`. Будильник: `{"kind":"alarm","time":"07:30","repeat_days":[0,1,2,3,4]}` |
| `PUT /api/timers/{id}` | Таймер: `{"action":"pause"}`, `resume`, `restart`. Будильник: изменённые поля |
| `DELETE /api/timers/{id}` | Без тела |
| `POST /api/timers/dismiss` | Выключить сигнал |

### Плагины

| Метод | Тело |
|---|---|
| `GET /api/plugins` | Установленные |
| `GET /api/plugins/catalog` | Каталог |
| `POST /api/plugins/install` | `{"id":"weather","repo":"newfpv/YaJarvis"}`, для обновления ещё `"update": true`. Плагин сообщества сначала вернёт `consent`: список доступа и `archive`. Чтобы согласиться, повторите запрос с `"approved": "<archive>"` |
| `POST /api/plugins/upload?approved=` | Плагин из zip, согласие такое же |
| `GET /api/plugins/{id}/access` | Что плагин получил: `access` и найденное в коде `found` |
| `POST /api/plugins/{id}/auto-update` | `{"on": true}`: обновлять этот плагин сообщества ночью |
| `POST /api/plugins/{id}/enable` | `{"on": true}` |
| `POST /api/plugins/{id}/settings` | Поля настроек плагина |
| `DELETE /api/plugins/{id}` | Удалить |

## Что может измениться

Методы `/api/ha/*` рассчитаны на внешние программы, их формат мы не меняем без причины. Остальные сделаны для панели, поэтому между версиями в них могут появляться и меняться поля. Проверяйте версию в `/healthz` и не падайте на незнакомых полях.

Полный список методов: [`jarvis/core/src/web/mod.rs`](../jarvis/core/src/web/mod.rs), функция `router`.

Запросы для тем, шрифтов и иконок описаны в [THEMES.md](THEMES.md#api), для раскладки главной и виджетов — в [WIDGETS.md](WIDGETS.md#api).
