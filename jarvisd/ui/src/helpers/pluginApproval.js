import { ask } from "./ask.js";

/**
 * Колонка не ставит плагин, пока владелец не увидел список доступа и не согласился именно с этим архивом.
 * send получает SHA-256 одобренного архива. Возвращает ответ установки или null, если человек передумал.
 */
export async function approved(send, confirmAccess = ask) {
  let archive = "";
  for (;;) {
    const r = await send(archive);
    if (!r.consent) return r;
    if (!await confirmAccess({ access: r.consent, ok: r.consent.update_from ? "Обновить" : "Установить" })) return null;
    archive = r.consent.archive;
  }
}
