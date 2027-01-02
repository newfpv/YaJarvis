// Group only the view. Edits and exports keep the original array indexes.
export function tableRows(rows, key) {
  const groups = new Map();
  rows.forEach((row, index) => {
    const group = key ? (row?.[key] ?? "") : "";
    if (!groups.has(group)) groups.set(group, []);
    groups.get(group).push({ index, row });
  });
  return [...groups].flatMap(([group, items]) => items.map((item, i) => ({
    ...item, group, heading: Boolean(key) && i === 0,
    prev: items[i - 1]?.index, next: items[i + 1]?.index,
  })));
}

// Malformed or repeated identifiers must not disable the ordinary editor.
export function canCheckRows(field, rows) {
  if (field.type !== "repeater" || !Array.isArray(field.checklist)) return false;
  if (field.fields?.some((f) => f.key === "enabled" && f.readonly)) return false;
  const keys = new Set();
  return rows.every((row) => {
    if (typeof row?.tool !== "string" || !row.tool.trim() || keys.has(row.tool)) return false;
    keys.add(row.tool);
    return typeof row.enabled === "boolean";
  });
}

export function checkedRows(rows, mode) {
  const saved = Array.isArray(mode) ? new Set(mode) : null;
  return rows.map((row) => ({ ...row, enabled: saved ? saved.has(row.tool) : mode }));
}
