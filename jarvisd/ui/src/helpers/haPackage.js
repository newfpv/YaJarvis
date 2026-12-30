// Готовый пакет YAML для Home Assistant: колонка появляется в HA как набор сущностей.
// Ходит только в мост /api/ha/* (jarvis/core/src/web/ha_bridge.rs) с Bearer-токеном.
// Токен в текст не попадает: только ссылка !secret, сам токен человек кладёт в secrets.yaml.

const TRANSLIT = {
  а: "a", б: "b", в: "v", г: "g", д: "d", е: "e", ё: "e", ж: "zh", з: "z", и: "i", й: "i",
  к: "k", л: "l", м: "m", н: "n", о: "o", п: "p", р: "r", с: "s", т: "t", у: "u", ф: "f",
  х: "kh", ц: "ts", ч: "ch", ш: "sh", щ: "shch", ъ: "", ы: "y", ь: "", э: "e", ю: "iu", я: "ia",
};

const clean = (s, max) => s.replace(/[^a-z0-9]+/g, "_").replace(/^_+|_+$/g, "").slice(0, max).replace(/_+$/, "");

// Короткая метка из адреса колонки: последний байт IPv4, последняя группа IPv6
// или первое слово имени хоста. Неверный адрес — пустая строка.
function hostTag(host) {
  const h = haHost(host);
  if (!h) return "";
  const name = (h.startsWith("[") ? h.slice(1, h.indexOf("]")) : h.replace(/:\d+$/, "")).toLowerCase();
  if (/^\d+(\.\d+){3}$/.test(name)) return name.split(".").pop();
  if (name.includes(":")) return clean(name.split(":").pop(), 8);
  return clean(name.split(".")[0], 12);
}

/**
 * Часть id из названия комнаты: латиница, цифры и «_».
 * Пустая комната — «kolonka» с меткой из адреса («kolonka_50»), чтобы пакеты двух колонок
 * без комнаты не совпали. Без адреса — просто «kolonka».
 */
export function haSlug(room, host = "") {
  const raw = [...String(room ?? "").toLowerCase()].map((c) => TRANSLIT[c] ?? c).join("");
  const slug = clean(raw, 32);
  if (slug) return slug;
  const tag = hostTag(host);
  return tag ? `kolonka_${tag}` : "kolonka";
}

/** Адрес колонки «хост[:порт]» без схемы и пути; иначе пустая строка. */
export function haHost(host) {
  const h = String(host ?? "").trim();
  if (/^[A-Za-z0-9.-]+(:\d{1,5})?$/.test(h) || /^\[[0-9A-Fa-f:.]+\](:\d{1,5})?$/.test(h)) return h;
  return "";
}

/** Имя строки в secrets.yaml. В ней лежит весь заголовок: «Bearer <токен>». */
export const haSecretName = (slug) => `yajarvis_${slug}_auth`;

// Строка YAML в двойных кавычках: JSON-строка — правильная строка YAML.
const q = (s) => JSON.stringify(String(s));

// Название попадает в шаблон HA, поэтому фигурные скобки и % убираем.
// У колонки без комнаты в названии та же метка из адреса, что и в id: две такие колонки в HA не спутать.
const label = (room, tag = "") =>
  String(room ?? "").replace(/[{}%#\r\n\t]/g, " ").replace(/\s+/g, " ").trim().slice(0, 40) || (tag ? `Колонка ${tag}` : "Колонка");

/**
 * Текст пакета или пустая строка, если адрес не подходит.
 * host — «192.168.1.50:8080», https — панель открыта по https (самоподписанный сертификат),
 * room — комната колонки из настроек.
 */
export function haPackage({ host, https = false, room = "" } = {}) {
  const addr = haHost(host);
  if (!addr) return "";
  const slug = haSlug(room, addr);
  const id = `yajarvis_${slug}`;
  const name = label(room, hostTag(addr));
  const base = `${https ? "https" : "http"}://${addr}/api/ha`;
  const secret = haSecretName(slug);
  const status = `sensor.${id}`;
  const act = `rest_command.${id}_action`;
  const ssl = https ? ["    verify_ssl: false"] : [];
  const auth = ["    headers:", `      Authorization: !secret ${secret}`];
  const attr = (key) => `state_attr('${status}', '${key}')`;
  const music = `(${attr("music")} or {})`;
  const available = q(`{{ has_value('${status}') }}`);
  const refresh = [
    "          - action: homeassistant.update_entity",
    "            target:",
    `              entity_id: ${status}`,
  ];
  // Вызов /api/ha/action: поля payload уходят в JSON как есть.
  const call = (indent, fields) => [
    `${indent}- action: ${act}`,
    `${indent}  data:`,
    `${indent}    payload:`,
    ...Object.entries(fields).map(([k, v]) => `${indent}      ${k}: ${typeof v === "string" ? v : JSON.stringify(v)}`),
  ];
  const command = (key, path, timeout, payload) => [
    `  ${id}_${key}:`,
    `    url: ${base}/${path}`,
    "    method: post",
    "    content_type: application/json",
    `    timeout: ${timeout}`,
    ...ssl,
    ...auth,
    `    payload: ${q(payload)}`,
  ];
  const binary = (key, title, state, icon) => [
    `      - name: ${q(`YaJarvis ${name}: ${title}`)}`,
    `        unique_id: ${id}_${key}`,
    `        icon: ${icon}`,
    `        availability: ${available}`,
    `        state: ${q(`{{ ${state} }}`)}`,
  ];
  // Переключатель: field — поле в /api/ha/status, param — поле запроса /api/ha/action.
  const toggle = (key, title, field, param, icon) => [
    `      - name: ${q(`YaJarvis ${name}: ${title}`)}`,
    `        unique_id: ${id}_${key}`,
    `        icon: ${icon}`,
    `        availability: ${available}`,
    `        state: ${q(`{{ ${attr(field)} == true }}`)}`,
    "        turn_on:",
    ...call("          ", { action: key, [param]: true }),
    ...refresh,
    "        turn_off:",
    ...call("          ", { action: key, [param]: false }),
    ...refresh,
  ];
  const button = (key, title, icon, fields) => [
    `      - name: ${q(`YaJarvis ${name}: ${title}`)}`,
    `        unique_id: ${id}_${key}`,
    `        icon: ${icon}`,
    "        press:",
    ...call("          ", fields),
    ...refresh,
  ];

  return [
    `# YaJarvis: колонка «${name}» в Home Assistant.`,
    `# 1. Сохраните этот текст в config/packages/${id}.yaml.`,
    "#    В configuration.yaml должны быть подключены пакеты:",
    "#      homeassistant:",
    "#        packages: !include_dir_named packages",
    "# 2. В secrets.yaml добавьте строку с токеном моста из панели колонки",
    "#    (Умный дом → Мост). Слово Bearer и пробел обязательны:",
    `#      ${secret}: "Bearer ВАШ_ТОКЕН"`,
    "# 3. Перезапустите Home Assistant.",
    "# Токен даёт доступ ко всему мосту, в том числе к вопросам ассистенту. Не публикуйте его.",
    "# Если поменять комнату колонки, поменяются и id сущностей.",
    "",
    "rest:",
    `  - resource: ${base}/status`,
    "    scan_interval: 15",
    "    timeout: 10",
    ...ssl,
    ...auth,
    "    sensor:",
    `      - name: ${q(`YaJarvis ${slug}`)}`,
    `        unique_id: ${id}_status`,
    "        icon: mdi:speaker",
    `        value_template: ${q("{{ value_json.phase }}")}`,
    "        json_attributes:",
    ...["version", "model", "speaker_room", "talking", "mic_online", "muted", "volume", "voice_volume",
      "night_mode", "wake_enabled", "active_profile_name", "music", "timers_count", "timers_ringing"]
      .map((k) => `          - ${k}`),
    "",
    "rest_command:",
    ...command("announce", "announce", 30, "{{ {'text': message} | to_json }}"),
    ...command("ask", "ask", 90, "{{ {'text': text, 'speak': speak | default(false) | bool} | to_json }}"),
    ...command("action", "action", 30, "{{ payload | to_json }}"),
    "",
    "script:",
    `  ${id}_say:`,
    `    alias: ${q(`YaJarvis ${name}: сказать`)}`,
    "    icon: mdi:bullhorn",
    "    fields:",
    "      message:",
    "        name: Текст",
    "        required: true",
    "        selector:",
    "          text: {}",
    "    sequence:",
    `      - action: rest_command.${id}_announce`,
    "        data:",
    `          message: ${q("{{ message }}")}`,
    "",
    "template:",
    "  - binary_sensor:",
    ...binary("talking", "говорит", `${attr("talking")} == true`, "mdi:account-voice"),
    ...binary("music_playing", "играет музыка", `${music}.playing | default(false) == true`, "mdi:music"),
    ...binary("timer_ringing", "звенит таймер", `${attr("timers_ringing")} == true`, "mdi:timer-alert"),
    ...binary("night", "ночной режим", `${attr("night_mode")} == true`, "mdi:weather-night"),
    "  - sensor:",
    `      - name: ${q(`YaJarvis ${name}: трек`)}`,
    `        unique_id: ${id}_track`,
    "        icon: mdi:music-note",
    `        availability: ${available}`,
    `        state: ${q(`{% set m = ${music} %}{{ ([m.author | default(''), m.title | default('')] | select | join(' — '))[:250] }}`)}`,
    `      - name: ${q(`YaJarvis ${name}: ассистент`)}`,
    `        unique_id: ${id}_assistant`,
    "        icon: mdi:robot",
    `        availability: ${available}`,
    `        state: ${q(`{{ ${attr("active_profile_name")} }}`)}`,
    "  - number:",
    `      - name: ${q(`YaJarvis ${name}: громкость`)}`,
    `        unique_id: ${id}_volume`,
    "        icon: mdi:volume-high",
    "        min: 0",
    "        max: 10",
    "        step: 1",
    `        availability: ${q(`{{ ${attr("volume")} | int(-1) >= 0 }}`)}`,
    `        state: ${q(`{{ ${attr("volume")} | int(0) }}`)}`,
    "        set_value:",
    ...call("          ", { action: "volume", level: q("{{ value | int }}") }),
    ...refresh,
    "  - switch:",
    ...toggle("mute", "микрофон выключен", "muted", "muted", "mdi:microphone-off"),
    ...toggle("wake", "слово активации", "wake_enabled", "enabled", "mdi:account-voice"),
    "  - button:",
    ...button("talk", "начать разговор", "mdi:microphone", { action: "talk" }),
    ...button("stop", "стоп", "mdi:stop", { action: "stop" }),
    ...button("pause", "пауза", "mdi:pause", { action: "music", op: "pause" }),
    ...button("resume", "продолжить", "mdi:play", { action: "music", op: "resume" }),
    ...button("next", "дальше", "mdi:skip-next", { action: "music", op: "next" }),
    ...button("timer_dismiss", "выключить таймер", "mdi:timer-off", { action: "timer", op: "dismiss" }),
    "",
  ].join("\n");
}
