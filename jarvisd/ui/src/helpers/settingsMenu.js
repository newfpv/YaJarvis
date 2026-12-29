// Порядок меню настроек: свой хранится на колонке (panel.menu), здесь — раскладка пунктов по разделам.
// Пункт меню — запись из destinations: [раздел, название, ссылка, …].

/** Разделы с пунктами. Новые пункты и плагины встают в свой обычный раздел, удалённые пропадают. */
export function arrangeMenu(entries, menu) {
  const byUrl = new Map(entries.map((entry) => [entry[2], entry]));
  const hidden = new Set(menu?.hidden || []);
  const groups = (menu?.groups || []).map((group) => ({
    key: group.key,
    title: group.title || group.key,
    items: (group.items || []).filter((url) => byUrl.has(url)),
  }));
  const placed = new Set(groups.flatMap((group) => group.items));
  let previous = null;
  for (const [key, , url] of entries) {
    let group = groups.find((item) => item.key === key);
    if (!group) {
      group = { key, title: key, items: [] };
      const after = previous && groups.findIndex((item) => item.key === previous);
      groups.splice(after === null || after < 0 ? groups.length : after + 1, 0, group);
    }
    previous = key;
    if (placed.has(url)) continue;
    // После ближайшего соседа из обычного порядка, который остался в этом разделе.
    const usual = entries.filter((entry) => entry[0] === key).map((entry) => entry[2]);
    const before = usual.slice(0, usual.indexOf(url)).reverse().find((other) => group.items.includes(other));
    group.items.splice(before ? group.items.indexOf(before) + 1 : 0, 0, url);
    placed.add(url);
  }
  return groups.map((group) => ({ ...group, items: group.items.map((url) => ({ entry: byUrl.get(url), hidden: hidden.has(url) })) }));
}

/** Что сохранить на колонке; стандартная раскладка — пустая, чтобы новые версии могли менять порядок. */
export function menuPayload(groups, entries) {
  const menu = {
    groups: groups.map(({ key, title, items }) => ({ key, title: title.trim() || key, items: items.map((item) => item.entry[2]) })),
    hidden: groups.flatMap((group) => group.items.filter((item) => item.hidden).map((item) => item.entry[2])),
  };
  const plain = (list) => JSON.stringify(list.map(({ key, title, items }) => [key, title, items]));
  const usual = arrangeMenu(entries, null).map((group) => ({ ...group, items: group.items.map((item) => item.entry[2]) }));
  return !menu.hidden.length && plain(menu.groups) === plain(usual) ? { groups: [], hidden: [] } : menu;
}

/** Переносит пункт: place — { group, index } среди пунктов без него самого. */
export function moveItem(groups, url, place) {
  let moved;
  const next = groups.map((group) => ({
    ...group,
    items: group.items.filter((item) => item.entry[2] !== url || !(moved = item)),
  }));
  if (!moved || !next[place.group]) return groups;
  next[place.group].items.splice(place.index, 0, moved);
  return next;
}

/** Шаг вверх или вниз с клавиатуры; у края раздела пункт переходит в соседний. */
export function stepItem(groups, url, delta) {
  const group = groups.findIndex((item) => item.items.some(({ entry }) => entry[2] === url));
  if (group < 0) return groups;
  const index = groups[group].items.findIndex(({ entry }) => entry[2] === url) + delta;
  if (index >= 0 && index < groups[group].items.length) return moveItem(groups, url, { group, index });
  const neighbour = group + delta;
  if (!groups[neighbour]) return groups;
  return moveItem(groups, url, { group: neighbour, index: delta > 0 ? 0 : groups[neighbour].items.length });
}

export function stepGroup(groups, key, delta) {
  const from = groups.findIndex((group) => group.key === key);
  const to = from + delta;
  if (from < 0 || !groups[to]) return groups;
  const next = [...groups];
  next.splice(to, 0, ...next.splice(from, 1));
  return next;
}
