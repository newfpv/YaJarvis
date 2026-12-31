// Вопросы панели: своё окно вместо браузерного, которого нет у ярлыка на рабочем столе (#297).
// Само окно — components/Ask.svelte.
import { writable } from "svelte/store";

export const question = writable(null);
const queue = [];

function next() {
  question.set(queue[0]?.request ?? null);
}

/** Задать вопрос. Возвращает true, только если человек согласился; второй вопрос ждёт ответа на первый. */
export function ask(request) {
  return new Promise((resolve) => {
    queue.push({ request: typeof request === "string" ? { text: request } : request, resolve });
    if (queue.length === 1) next();
  });
}

export function answer(yes) {
  const asked = queue.shift();
  if (!asked) return;
  next();
  asked.resolve(yes === true);
}

/** Подпись кнопки по самому вопросу: «Удалить», а не «ОК». */
export function askLabels({ text = "", ok, no, danger }) {
  const verb = /^(Удалить|Убрать|Выйти|Очистить|Забыть|Отключить|Выключить|Перезагрузить|Восстановить|Заменить|Скрыть|Вернуть|Сбросить|Разрешить|Включить|Открыть|Перенести|Добавить|Сгенерировать)(?=[\s?])/.exec(text)?.[1];
  return {
    ok: ok || verb || "Да",
    no: no || "Отмена",
    danger: danger ?? /^(Удалить|Убрать|Очистить|Забыть|Восстановить|Перезагрузить)$/.test(verb || ""),
  };
}
