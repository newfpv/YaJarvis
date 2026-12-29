// Несохранённые правки открытых редакторов: каждый сообщает о себе, а переходы по панели и закрытие
// вкладки спрашивают здесь.
import { ask } from "./ask.js";

export const askLeave = () => ask({ text: "Есть несохранённые изменения. Уйти без сохранения?", ok: "Уйти" });
const editors = new Set();

/** changed — есть ли правки; stays(url) — переход, при котором редактор не закрывается. Возвращает отмену. */
export function trackDraft(changed, stays) {
  const editor = { changed, stays };
  editors.add(editor);
  return () => void editors.delete(editor);
}

export function hasDrafts(url) {
  return [...editors].some((editor) => !(url && editor.stays?.(url)) && editor.changed());
}
