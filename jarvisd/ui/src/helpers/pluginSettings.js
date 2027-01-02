import { optionList } from "./pluginOptions.js";

export const isCollection = (type) => ["table", "repeater", "sequence"].includes(type);

// Условия на сервере проверяются по сохранённым значениям и правкам пользователя.
// Отображаемые плагином статусы в запрос сохранения не входят.
export function conditionValues(fields, saved, draft) {
  const values = { ...draft };
  for (const field of fields) {
    if (!field.readonly || !["bool", "select"].includes(field.type)) continue;
    const value = saved?.[field.key] ?? field.default;
    values[field.key] = field.type === "bool" ? Boolean(value) : value;
  }
  return values;
}

export function displayValue(field, value) {
  if (field.type === "password") return value ? "Задан" : "Не задан";
  if (value == null) return "";
  if (typeof value === "boolean") return value ? "Да" : "Нет";
  if (Array.isArray(value)) return "Записей в списке " + value.length;
  if (field.type === "select") {
    return optionList(field, value).find((item) => item.value === String(value))?.label ?? String(value);
  }
  return typeof value === "object" ? "" : String(value);
}

export function canReset(field) {
  if (field.reset !== true || field.readonly || field.type === "password") return false;
  const raw = field.default;
  if (raw == null) return false;
  if (isCollection(field.type)) return Array.isArray(raw);
  if (field.type === "bool") return typeof raw === "boolean";
  if (field.type === "number" || field.type === "range") {
    return Number.isFinite(raw) && (field.min == null || raw >= field.min) &&
      (field.max == null || raw <= field.max);
  }
  if (field.type === "select" && field.options?.length) {
    return optionList(field).some((o) => o.value === raw);
  }
  return typeof raw === "string";
}

export function resetValue(field) {
  if (!canReset(field)) return undefined;
  return isCollection(field.type) ? JSON.parse(JSON.stringify(field.default)) : field.default;
}

export function atDefault(field, value) {
  if (isCollection(field.type)) return JSON.stringify(value) === JSON.stringify(field.default);
  if ((field.type === "number" || field.type === "range") && value != null && value !== "") {
    return Number(value) === field.default;
  }
  return value === field.default;
}

export function hasReadonlyChild(field) {
  return field.fields?.some((child) => child.readonly || hasReadonlyChild(child)) ?? false;
}
