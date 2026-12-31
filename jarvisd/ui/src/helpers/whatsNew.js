// «Новое» после обновления (#253): точка у раздела настроек и пометка у самой настройки.
// Версию, в которой настройка появилась, хранит пятое поле записи settingsIndex.

/** «0.11.9-fix5» → [0, 11, 9]; сборка без номера → null. */
function parts(version) {
  const found = /^v?(\d+(?:\.\d+)*)/.exec(version || "");
  return found ? found[1].split(".").map(Number) : null;
}

/** Версия a новее b. Если одну из них не разобрать — нет. */
export function newer(a, b) {
  const [x, y] = [parts(a), parts(b)];
  if (!x || !y) return false;
  for (let i = 0; i < Math.max(x.length, y.length); i++) {
    if ((x[i] || 0) !== (y[i] || 0)) return (x[i] || 0) > (y[i] || 0);
  }
  return false;
}

/**
 * Что человек уже видел: `seen` — запись из памяти браузера или null.
 * После первой установки новым не считается ничего. Давнему владельцу, у которого записи ещё нет,
 * показываем новое только этой версии: какой была прошлая, узнать неоткуда.
 */
export function seenNow(seen, version, onboarded) {
  if (!parts(version)) return seen;
  if (!seen?.last) return { base: onboarded ? "" : version, last: version, opened: {} };
  if (seen.last === version) return seen;
  // Откат на прошлую версию новым ничего не делает.
  return newer(version, seen.last) ? { base: seen.last, last: version, opened: seen.opened || {} } : { ...seen, last: version };
}

const sectionOf = (url) => url.split("?")[0];

/**
 * Подписи новых настроек раздела. `has` — что умеет колонка: настройку, которой на этой модели нет
 * (шестое поле записи), новой не считаем, иначе точка горела бы у раздела, где отметить нечего.
 */
export function newLabels(index, seen, version, section, has) {
  if (!seen?.last) return [];
  const opened = seen.opened?.[section];
  return index
    .filter((entry) => !entry[5] || !has || has[entry[5]])
    .filter(([, url, , , since]) => since && sectionOf(url) === section && !newer(since, version)
      && (seen.base ? newer(since, seen.base) : !newer(version, since))
      && !(opened && !newer(since, opened)))
    .map(([label]) => label);
}

/** Разделы, в которых есть новое. */
export function newSections(index, seen, version, has) {
  const sections = index.filter((entry) => entry[4]).map(([, url]) => sectionOf(url));
  return new Set(sections.filter((section) => newLabels(index, seen, version, section, has).length));
}

/** Раздел открыли: его настройки больше не новые. */
export function openSection(seen, section, version) {
  return { ...seen, opened: { ...seen.opened, [section]: version } };
}
