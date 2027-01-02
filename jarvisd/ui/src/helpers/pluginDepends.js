// Подсказки по depends: чего не хватает плагину из уже установленного списка.
// Ничего не блокирует — только текст и ссылка, куда сходить.
export function pluginDepends(depends, installed, self) {
  if (!Array.isArray(depends) || !depends.length) return [];
  const byId = new Map((installed || []).map((p) => [p.id, p]));
  return [...new Set(depends)].flatMap((id) => {
    if (typeof id !== "string" || id === self || !/^[a-z0-9][a-z0-9-]{1,31}$/.test(id)) return [];
    const dep = byId.get(id);
    if (!dep) return [{ id, text: `Установите плагин ${id}`, href: "/plugins" }];
    if (dep.enabled === false) {
      const name = dep.name || id;
      return [{ id, text: `Включите плагин ${name}`, href: "/plugins/" + encodeURIComponent(id) }];
    }
    return [];
  });
}
