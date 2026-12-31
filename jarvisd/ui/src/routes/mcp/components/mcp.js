// Страница «Внешние инструменты»: подписи к тому, что отдаёт /api/mcp.

function plural(n, one, few, many) {
  const tens = n % 100;
  const last = n % 10;
  if (tens >= 11 && tens <= 14) return many;
  if (last === 1) return one;
  return last >= 2 && last <= 4 ? few : many;
}

export const enabledCount = (server) => server.tools.filter((tool) => tool.on).length;

/** Состояние сервера одной строкой. */
export function status(server) {
  const total = server.tools.length;
  if (server.has_url === false) return "Адрес и токен не сохранились: так бывает после копии без ключей. Впишите их ниже";
  if (server.error) return `Нет связи: ${server.error}.${total ? " Ниже — прежний список." : ""}`;
  if (!server.enabled) return "Выключен: ИИ его инструментов не видит";
  if (!server.checked && !total) return "Ещё не проверен";
  if (!total) return "Связь есть, но инструментов сервер не предлагает";
  const on = enabledCount(server);
  return on
    ? `Включено ${on} из ${total} ${plural(total, "инструмента", "инструментов", "инструментов")}`
    : `${plural(total, "Есть", "Есть", "Есть")} ${total} ${plural(total, "инструмент", "инструмента", "инструментов")}, включите нужные`;
}

/** Что показать под названием инструмента. */
export function about(tool) {
  const text = (tool.description || "").trim();
  return text.length > 220 ? text.slice(0, 220).trimEnd() + "…" : text;
}

/** Список включённых после нажатия на один переключатель. */
export function toggled(server, name, on) {
  const names = server.tools.filter((tool) => tool.on).map((tool) => tool.name);
  return on ? [...new Set([...names, name])] : names.filter((known) => known !== name);
}

/** Все сразу или ни одного; `left` — сколько ещё можно включить на всю колонку. */
export function all(server, on, left) {
  return on ? server.tools.slice(0, enabledCount(server) + left).map((tool) => tool.name) : [];
}
