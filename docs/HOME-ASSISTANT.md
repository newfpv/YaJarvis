# Home Assistant → Джарвис: громкость

Мост `/api/ha/*` позволяет Home Assistant менять две разные громкости:

| Что | Действие моста | Диапазон | Где это в панели |
|---|---|---|---|
| **Громкость колонки** — общая, её слышно у Алисы, музыки и Джарвиса | `volume` | 0–10 | ползунок на главной |
| **Громкость голоса** — насколько голос Джарвиса громче или тише остального звука | `voice_volume` | 10–100 % | «Ассистенты» → профиль → «Громкость голоса» |

`voice_volume` меняет ту же настройку, что и ползунок в панели. Если у активного ассистента задана своя громкость, меняется она, иначе общая. Ночной режим по-прежнему ограничивает громкость сверху. В `/api/ha/status` поле `voice_volume_set` содержит заданное значение, а `voice_volume` — то, что слышно сейчас, с учётом ночного режима.

Оба действия принимают либо `level` (точное значение), либо `delta` (шаг «громче/тише»):

```json
{"action": "volume", "level": 6}
{"action": "volume", "delta": -1}
{"action": "voice_volume", "level": 80}
{"action": "voice_volume", "delta": 10}
```

Фразы из `/api/ha/announce` с полем `volume` (1–10) на время фразы ставят колонку на эту громкость, а потом возвращают прежнюю.

## Готовый пакет для Home Assistant

Токен моста создаётся в панели: **Подключения → Home Assistant → Обратная связь**. Сохраните его в `secrets.yaml`:

```yaml
yajarvis_bridge_auth: "Bearer <токен>"
```

Пакет `packages/yajarvis_volume.yaml`. Замените `192.168.x.x` на адрес колонки:

```yaml
rest:
  - resource: "http://192.168.x.x:8080/api/ha/status"
    scan_interval: 15
    headers:
      Authorization: !secret yajarvis_bridge_auth
    sensor:
      - name: "YaJarvis Status"
        unique_id: yajarvis_status_sensor
        value_template: "{{ value_json.phase | default('offline') }}"
        json_attributes:
          - volume
          - voice_volume
          - voice_volume_set
          - night_mode

rest_command:
  yajarvis_action:
    url: "http://192.168.x.x:8080/api/ha/action"
    method: POST
    content_type: "application/json"
    timeout: 15
    headers:
      Authorization: !secret yajarvis_bridge_auth
    payload: "{{ body | tojson }}"

template:
  - number:
      - name: "Джарвис: громкость колонки"
        unique_id: yajarvis_speaker_volume
        icon: mdi:speaker
        min: 0
        max: 10
        step: 1
        state: "{{ state_attr('sensor.yajarvis_status', 'volume') | int(0) }}"
        availability: "{{ (state_attr('sensor.yajarvis_status', 'volume') | int(-1)) >= 0 }}"
        set_value:
          - action: rest_command.yajarvis_action
            data:
              body:
                action: volume
                level: "{{ value | int }}"
          - action: homeassistant.update_entity
            target:
              entity_id: sensor.yajarvis_status
      - name: "Джарвис: громкость голоса"
        unique_id: yajarvis_voice_volume
        icon: mdi:account-voice
        unit_of_measurement: "%"
        min: 10
        max: 100
        step: 5
        state: "{{ state_attr('sensor.yajarvis_status', 'voice_volume_set') | int(0) }}"
        availability: "{{ state_attr('sensor.yajarvis_status', 'voice_volume_set') is not none }}"
        set_value:
          - action: rest_command.yajarvis_action
            data:
              body:
                action: voice_volume
                level: "{{ value | int }}"
          - action: homeassistant.update_entity
            target:
              entity_id: sensor.yajarvis_status

script:
  yajarvis_louder:
    alias: "Джарвис: громче"
    icon: mdi:volume-plus
    sequence:
      - action: rest_command.yajarvis_action
        data:
          body: { action: volume, delta: 1 }
  yajarvis_quieter:
    alias: "Джарвис: тише"
    icon: mdi:volume-minus
    sequence:
      - action: rest_command.yajarvis_action
        data:
          body: { action: volume, delta: -1 }
```

Появятся сущности `number.dzharvis_gromkost_kolonki` и `number.dzharvis_gromkost_golosa`. Точные id зависят от языка HA, их видно в **Настройки → Сущности**. Их можно добавить на дашборд, менять в автоматизациях через `number.set_value` и показывать в голосовых ассистентах HA.
