import { androidPanel } from "./platform.js";
import { writable } from "svelte/store";

// Group, label, deep link, icon and additional search terms. Keep pinned URLs stable.
const stationDestinations = [
  ["Колонка", "Алиса и Джарвис", "/speaker#alice", "mic", "алиса алисы алису алисой alice без отключить выключить включить режим штатная заменить автономная работа локальные таймеры офлайн голос распознавание"],
  ["Колонка", "Звук", "/speaker#audio", "speaker", "громкость эквалайзер бас автогромкость плеер акустика комната калибровка коррекция частоты"],
  ["Колонка", "Системные звуки", "/speaker#sounds", "speaker", "мелодии заменить сигнал отмена активация отклик mp3 wav таймер уведомления bluetooth громкость"],
  ["Колонка", "Свет и часы", "/speaker#light", "sun", "led яркость подсветка кольцо экран глаза анимация человечек ночник"],
  ["Колонка", "Колонки дома", "/speaker#house", "home", "имя переименовать назвать звонки передать сообщение колонки музыка дом стереопара стерео пара перенести вместе каналы мультирум синхронизация память факты характеры"],
  ["Колонка", "Сеть", "/speaker#bluetooth", "wifi", "блютуз bluetooth устройства wifi wi-fi вайфай точка доступа локальный домен"],
  ["Колонка", "Режимы", "/speaker#modes", "moon", "ночь ночной не беспокоить кнопки блокировка"],
  ["Колонка", "Микрофоны", "/speaker#wake", "mic", "отклик активация чувствительность диагностика голос биометрия узнавать имя отпечаток звук окончания сигнал"],
  ["Колонка", "Система", "/speaker#system", "tune", "город язык часовой пояс умный дом местоположение время"],
  ["Ассистент", "Характеры", "/characters", "heart", "стиль общения"],
  ["Ассистент", "Память", "/memory", "read", "разговоры история обо мне летопись"],
  ["Ассистент", "Голос и ИИ", "/connections", "radio", "аккаунты ключи chatgpt openai gemini grok elevenlabs подписка"],
  ["Плагины", "Каталог", "/plugins", "puzzle", "маркет магазин установить скачать плагины расширения"],
  ["Обслуживание", "Безопасность", "/security", "shield", "пароль доступ"],
  ["Обслуживание", "Обновления", "/security#updates", "bolt", "версия прошивка знакомство"],
  ["Обслуживание", "Резервная копия", "/security#backup", "read", "данные архив перенос восстановление"],
  ["Обслуживание", "Сброс и продажа", "/security#reset", "shield", "подготовка к продаже передача колонки новому владельцу перепривязать Алису удалить данные"],
  ["Обслуживание", "Графики", "/charts", "bolt", "процессор температура статистика"],
  ["Обслуживание", "Логи", "/logs", "list", "диагностика ошибка журнал отчёт"],
  ["Обслуживание", "Консоль", "/console", "terminal", "консоль ssh терминал shell bash ash sh root командная строка отладка"],
];

export const destinations = androidPanel
  ? [
      ["Ассистент", "Офлайн-команды", "/speaker#offline", "mic", "локальное распознавание таймер музыка громкость Vosk"],
      ["Ассистент", "Язык и регион", "/speaker#system", "tune", "город язык часовой пояс местоположение время"],
      ...stationDestinations.filter(([, , url]) =>
        ["/speaker#audio", "/speaker#sounds", "/speaker#house", "/speaker#modes", "/speaker#wake"].includes(url)),
      ...stationDestinations.filter(([group, , url]) =>
        group !== "Колонка" && !["/security#updates", "/security#reset", "/console"].includes(url)),
    ]
  : stationDestinations;

// Вкладка каждого установленного плагина — в группе «Плагины», сразу под каталогом.
export const pluginNav = writable([]);
let pluginEntries = [];
pluginNav.subscribe((entries) => { pluginEntries = entries; });

export function settingFor(url) {
  const path = "/" + url.pathname.split("/")[1];
  if (path === "/plugins") {
    const id = decodeURIComponent(url.pathname.split("/")[2] || "");
    if (!id) return destinations.find(d => d[2] === "/plugins");
    return pluginEntries.find(d => d[2] === "/plugins/" + encodeURIComponent(id)) ?? ["Плагины", id, "/plugins/" + encodeURIComponent(id), "puzzle", ""];
  }
  if (path === "/connections" && url.hash === "#plugins") return destinations.find(d => d[2] === "/plugins");
  if (androidPanel && (path === "/speaker" || path === "/security")) {
    if (path === "/speaker" && !url.hash) return destinations.find(d => d[2] === "/speaker#system");
    return destinations.find(d => d[2] === path + (url.hash === "#rooms" ? "#audio" : url.hash));
  }
  const hash = url.hash === "#reminders" ? "#alarms" : url.hash === "#rooms" ? "#audio" : url.hash;
  if (path === "/speaker" && !hash) return destinations.find(d => d[2] === "/speaker#audio");
  return destinations.find(d => d[2] === path + hash)
    ?? destinations.find(d => d[2].split("#")[0] === path);
}

export function matches(query, ...terms) {
  const normalize = value => value.toLowerCase().replaceAll("ё", "е").replace(/[-–—]/g," ");
  const text = normalize(terms.join(" "));
  return normalize(query.trim()).split(/\s+/).every(word => text.includes(word) ||
    (word.length > 4 && text.includes(word.replace(/(ами|ями|ую|ой|ом|ов|ый|ая|ия|ие|а|у|е|ы|и)$/, ""))));
}
