/** Варианты списка: строки из plugin.json или {value, label} от плагина. Текущее значение не теряем. */
export function optionList(field, current) {
  const names = field?.option_labels || {};
  const list = (field?.options || []).map((o) => (o && typeof o === "object" ? o
    : { value: String(o), label: Object.hasOwn(names, o) ? names[o] : String(o) }));
  if (current == null || list.some((o) => o.value === String(current))) return list;
  if (current === "") return [{ value: "", label: "Не выбрано" }, ...list];
  return [{ value: String(current), label: String(current) }, ...list];
}

/** Поля из plugin.json и то, что плагин подставил в них сейчас. Скрытые поля убираем. */
export function mergeFields(declared, live) {
  return declared.flatMap((field) => {
    const { value: _, fields, ...over } = live?.[field.key] || {};
    if (over.hidden) return [];
    const next = { ...field, ...over };
    if (field.fields) next.fields = mergeFields(field.fields, fields);
    return [next];
  });
}

/** Соседние видимые поля с одним `row` — одна строка. Скрытые уже убраны, их место занимает следующее поле.
 *  Ключ строки не зависит от видимых полей: иначе, когда плагин прячет поле, соседнее теряло бы фокус. */
export function settingRows(fields) {
  const out = [];
  for (const field of fields) {
    const last = out.at(-1);
    if (field.row && last?.row === field.row) last.fields.push(field);
    else out.push({ key: field.row ? "row:" + field.row : field.key, row: field.row || "", fields: [field] });
  }
  return out;
}
