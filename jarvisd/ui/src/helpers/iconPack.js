// Свои наборы иконок: читаем ZIP, SVG или JSON прямо в браузере и отправляем колонке только подошедшее.
// Проверку содержимого SVG делает колонка (icon_packs.rs).

// Имя иконки панели → как её называют в Lucide, Tabler, Phosphor, Material, Heroicons, Remix, Bootstrap, Font Awesome.
export const ICON_NAMES = {
  home: "house home-2 home-simple home-alt home-smile house-door",
  grid: "layout-grid squares-four grid-view dashboard squares-2x2 grid-2x2 apps category widget widgets",
  music: "music-note music-notes note musical-note music-2 music-note-beamed disc",
  tune: "settings-2 sliders-horizontal adjustments-horizontal adjustments faders-horizontal faders sliders equalizer settings gear gear-six cog cog-6-tooth setting",
  plus: "add plus-lg", minus: "remove subtract dash minus-lg",
  x: "close xmark x-mark times x-lg cancel cross",
  search: "magnifying-glass loupe search-normal magnifer",
  right: "chevron-right caret-right angle-right arrow-right-s keyboard-arrow-right navigate-next alt-arrow-right arrow-right",
  left: "chevron-left caret-left angle-left arrow-left-s keyboard-arrow-left navigate-before alt-arrow-left arrow-left",
  up: "chevron-up caret-up angle-up arrow-up-s keyboard-arrow-up expand-less alt-arrow-up",
  down: "chevron-down caret-down angle-down arrow-down-s keyboard-arrow-down expand-more alt-arrow-down",
  edit: "pencil pen edit-2 square-pen pencil-simple pencil-square pen-to-square mode-edit create",
  trash: "trash-2 delete delete-bin trash-can bin trash-bin",
  play: "play-arrow player-play play-circle", pause: "player-pause", stop: "square player-stop",
  skip: "skip-forward skip-next player-skip-forward player-track-next skip-end forward-step next forward",
  prev: "skip-back skip-previous player-skip-back player-track-prev skip-start backward-step previous backward",
  link: "link-2 chain insert-link link-simple",
  speaker: "volume-1 volume-down volume-low speaker-low speaker-simple-low volume",
  voice: "volume-2 volume-up volume-high speaker-high speaker-simple-high speaker-wave sound",
  mute: "volume-x volume-off volume-mute volume-3 speaker-x speaker-slash speaker-x-mark volume-xmark volume-cross",
  done: "circle-check check-circle circle-check-big tick-circle checkbox-circle",
  todo: "circle radio-button-unchecked checkbox-blank-circle",
  mic: "microphone microphone-2 keyboard-voice",
  read: "check-check checks done-all check-all check-double",
  sent: "check done tick check-lg", check: "done tick check-lg",
  send: "arrow-up paper-plane send-2 paper-plane-tilt send-plane",
  repeat: "arrows-repeat loop", shuffle: "arrows-shuffle random",
  radio: "broadcast antenna radio-tower wifi-tethering signal",
  ext: "external-link arrow-square-out open-in-new arrow-up-right box-arrow-up-right up-right-from-square arrow-top-right-on-square",
  video: "square-play play-circle circle-play smart-display youtube brand-youtube",
  bluetooth: "bluetooth-b", full: "maximize fullscreen corners-out arrows-maximize expand arrows-pointing-out",
  shield: "shield-check security", cloud: "cloudy", wifi: "wifi-high",
  clock: "clock-3 time schedule access-time clock-circle", sun: "light-mode brightness-high wb-sunny sun-2",
  moon: "dark-mode moon-stars bedtime", puzzle: "puzzle-piece extension toy-brick",
  upload: "file-upload upload-simple arrow-up-tray upload-2", download: "file-download download-simple arrow-down-tray download-2",
  bolt: "zap lightning flash lightning-charge", heart: "favorite like",
  ban: "block circle-slash slash-circle prohibit do-not-disturb",
  refresh: "refresh-cw rotate-cw arrows-clockwise arrow-path arrow-clockwise rotate sync",
  list: "list-ul format-list-bulleted queue-list list-bullets list-music menu",
  telegram: "brand-telegram telegram-logo", terminal: "terminal-2 command-line terminal-window console code",
  logout: "log-out sign-out arrow-right-from-bracket exit logout-box",
  pin: "push-pin thumbtack pinned pushpin", eye: "visibility view",
  eyeOff: "eye-off visibility-off eye-slash eye-closed hide",
  palette: "color-lens swatches swatch paint swatchbook", grip: "grip-vertical dots-six-vertical drag-indicator draggable",
  users: "user-group users-2 people group account-group",
  bulb: "lightbulb light-bulb lamp", main: "lamp-ceiling chandelier ceiling-light lamp-pendant",
  thermo: "thermometer temperature device-thermostat thermostat thermometer-simple", fan: "propeller mode-fan wind",
  drop: "droplet water-drop humidity", plug: "power outlet socket", blinds: "curtains window-blinds roller-shades",
  vacuum: "robot-vacuum robot vacuum-cleaner cleaning-services", tv: "monitor television device-tv", lock: "lock-closed",
  camera: "cctv video-camera videocam security-camera", gauge: "speed speedometer", door: "door-open door-front meeting-room",
  motion: "person-standing person-simple-run walk run directions-run person-walking footprints",
  dots: "ellipsis more-horizontal dots-three more-horiz more three-dots", gear: "settings gear-six cog cog-6-tooth settings-3",
  sunrise: "sun-horizon wb-twilight", sensor: "activity pulse heartbeat monitor-heart", arrowDown: "arrow-down",
  sliders: "sliders-vertical adjustments faders tune", sparkles: "sparkle auto-awesome magic stars",
  coffee: "cup-soda mug-hot coffee-maker local-cafe",
  washer: "washing-machine laundry local-laundry-service",
  paw: "paw-print pets pet",
  plant: "sprout flower leaf potted-plant yard",
  monitor: "desktop display computer laptop screen",
  battery: "battery-full battery-charging battery-medium",
  folder: "folder-open directory archive",
};

const STYLES = "regular outlined outline line linear rounded round light thin sharp bold filled fill solid duotone twotone broken bulk".split(" ");
const STYLE_WORD = new RegExp(`^(${STYLES.join("|")})$`);

/** «Icons/ic_home-24px_outlined.svg» → { name: "home", style: "outlined" }. Папка со стилем тоже учитывается. */
export function parsePath(path) {
  const parts = path.replace(/\\/g, "/").toLowerCase().split("/");
  const words = parts.pop().replace(/\.svg$/, "").split(/[-_\s.]+/).filter(Boolean);
  while (words.length > 1 && /^(ic|icon|icons|fluent|baseline|materialicons)$/.test(words[0])) words.shift();
  const style = parts.filter((part) => STYLE_WORD.test(part)).slice(-1);
  while (words.length > 1 && (STYLE_WORD.test(words.at(-1)) || /^\d+(px|dp)?$/.test(words.at(-1)) && Number.parseInt(words.at(-1), 10) >= 10)) {
    const word = words.pop();
    if (STYLE_WORD.test(word)) style.push(word);
  }
  return { name: words.join("-"), style: style.join(" ") };
}

/**
 * Подбирает файлы под иконки панели. В наборе бывает несколько начертаний: берём одно, где нашлось больше всего,
 * чтобы линии не мешались с заливкой. Возвращает { имя иконки: путь }.
 */
export function matchIcons(paths) {
  const styles = new Map();
  for (const path of paths) {
    const { name, style } = parsePath(path);
    if (!styles.has(style)) styles.set(style, new Map());
    const files = styles.get(style);
    if (!files.has(name) || files.get(name).length > path.length) files.set(name, path);
  }
  const rank = (style) => (style === "" ? 0 : STYLES.indexOf(style.split(" ").at(-1)) + 1);
  let best = {};
  for (const [, files] of [...styles].sort(([a], [b]) => rank(a) - rank(b))) {
    const found = {};
    for (const [icon, aliases] of Object.entries(ICON_NAMES)) {
      const name = [icon.replace(/[A-Z]/g, (c) => "-" + c.toLowerCase()), ...aliases.split(" ")].find((alias) => files.has(alias));
      if (name) found[icon] = files.get(name);
    }
    if (Object.keys(found).length > Object.keys(best).length) best = found;
  }
  return best;
}

/** Оглавление ZIP и чтение отдельных файлов: распаковываем только нужное. */
export function openZip(buffer) {
  const view = new DataView(buffer);
  const text = new TextDecoder();
  let end = buffer.byteLength - 22;
  while (end >= 0 && view.getUint32(end, true) !== 0x06054b50) end--;
  if (end < 0) throw new Error("Это не ZIP-архив");
  const files = new Map();
  let at = view.getUint32(end + 16, true);
  for (let left = view.getUint16(end + 10, true); left > 0 && at + 46 <= end && view.getUint32(at, true) === 0x02014b50; left--) {
    const [nameSize, extra, comment] = [28, 30, 32].map((offset) => view.getUint16(at + offset, true));
    const name = text.decode(new Uint8Array(buffer, at + 46, nameSize));
    files.set(name, { method: view.getUint16(at + 10, true), size: view.getUint32(at + 20, true), full: view.getUint32(at + 24, true), start: view.getUint32(at + 42, true) });
    at += 46 + nameSize + extra + comment;
  }
  async function read(name) {
    const file = files.get(name);
    if (!file || file.full > 1024 * 1024) throw new Error(`Не прочитать ${name}`);
    const start = file.start + 30 + view.getUint16(file.start + 26, true) + view.getUint16(file.start + 28, true);
    const bytes = new Uint8Array(buffer, start, file.size);
    if (file.method === 0) return text.decode(bytes);
    if (file.method !== 8) throw new Error("Архив сжат неизвестным способом");
    const stream = new Blob([bytes]).stream().pipeThrough(new DecompressionStream("deflate-raw"));
    return new Response(stream).text();
  }
  return { names: [...files.keys()].filter((name) => !name.startsWith("__MACOSX/")), read };
}

const wrap = (body, w = 24, h = 24, attrs = "") => `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 ${w} ${h}"${attrs}>${body}</svg>`;

/** JSON панели `{icons: {home: "<svg…>"}}` или набор Iconify. */
export function readIconJson(data) {
  if (!data || typeof data.icons !== "object" || !data.icons) throw new Error("В файле нет списка icons");
  const names = Object.keys(data.icons);
  const info = { name: String(data.info?.name || data.name || data.prefix || ""), author: String(data.info?.author?.name || (typeof data.author === "string" ? data.author : "")) };
  const iconify = names.some((name) => typeof data.icons[name]?.body === "string");
  const icons = {};
  if (iconify) {
    for (const [icon, name] of Object.entries(matchIcons(names))) {
      const item = data.icons[name];
      icons[icon] = wrap(item.body, item.width || data.width || 16, item.height || data.height || 16);
    }
    return { ...info, icons };
  }
  const own = names.filter((name) => /<svg[\s>]/i.test(data.icons[name]));
  const found = matchIcons(own);
  for (const name of own) if (Object.hasOwn(ICON_NAMES, name)) found[name] = name;
  for (const [icon, name] of Object.entries(found)) icons[icon] = data.icons[name];
  return { ...info, icons };
}

const title = (file) => file.replace(/\.(zip|json|svg)$/i, "").replace(/([-_ ]?(icons?|main|master|v?\d+(\.\d+)*))+$/i, "").replace(/[-_]+/g, " ").trim();

/** Набор из выбранных файлов: один ZIP или JSON либо несколько SVG. */
export async function readPack(files) {
  const list = [...files];
  const first = list[0];
  if (!first) throw new Error("Файлы не выбраны");
  let pack;
  if (/\.json$/i.test(first.name)) {
    let data;
    try { data = JSON.parse(await first.text()); } catch { throw new Error("JSON повреждён"); }
    pack = readIconJson(data);
  } else if (/\.zip$/i.test(first.name)) {
    const zip = openZip(await first.arrayBuffer());
    const icons = {};
    for (const [icon, path] of Object.entries(matchIcons(zip.names.filter((name) => /\.svg$/i.test(name))))) icons[icon] = await zip.read(path);
    const about = zip.names.find((name) => /(^|\/)pack\.json$/i.test(name));
    const info = about ? JSON.parse(await zip.read(about).catch(() => "{}")) : {};
    pack = { name: String(info.name || ""), author: String(info.author || ""), icons };
  } else {
    const svg = list.filter((file) => /\.svg$/i.test(file.name));
    const found = matchIcons(svg.map((file) => file.name));
    const icons = {};
    for (const [icon, name] of Object.entries(found)) icons[icon] = await svg.find((file) => file.name === name).text();
    pack = { name: "", author: "", icons };
  }
  if (!Object.keys(pack.icons).length) throw new Error("Не нашлось иконок с подходящими именами. Скачайте образец, в нём есть все имена.");
  return { ...pack, name: pack.name || (list.length === 1 ? title(first.name) : "") || "Свои иконки" };
}

/** Файл-образец или копия набора: SVG под именами панели, его же можно загрузить обратно. */
export function packFile(name, shapes, author = "", attrs = "") {
  const icons = Object.fromEntries(Object.entries(shapes).map(([icon, body]) => [icon, wrap(body, 24, 24, attrs)]));
  return JSON.stringify({ name, author, icons }, null, 2);
}
/** Фигуры с колонки уже несут все свойства; без fill="none" линии при загрузке обратно залились бы цветом. */
export const SHAPE_ATTRS = ' fill="none"';
export const LINE_ATTRS = ' fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"';
