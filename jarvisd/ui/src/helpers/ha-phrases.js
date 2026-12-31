/**
 * Объединение свежего списка фраз Home Assistant с локальными черновиками,
 * включая защиту правок, сделанных пользователем во время выполнения запроса сохранения/TTS.
 */
export function mergeLoadedPhrases({ fresh, current, savedJsonList, valueOf, replacedId = "", sentJson = null }) {
  const idOf = (p) => String(p.id || "").trim().toLowerCase();
  const targetId = String(replacedId || "").trim().toLowerCase();
  const isEdited = (p, i) => {
    if (p.isNew) return true;
    return JSON.stringify(valueOf(p)) !== savedJsonList[i];
  };

  const kept = current.filter((p, i) => {
    const pid = idOf(p);
    if (targetId && pid === targetId) {
      // Если пользователь успел изменить поля уже ПОСЛЕ отправки запроса — сохраняем его новые правки.
      return sentJson !== null && JSON.stringify(valueOf(p)) !== sentJson;
    }
    return isEdited(p, i);
  });

  const nextSaved = fresh.map((phrase) => JSON.stringify(valueOf(phrase)));
  const merged = [
    ...fresh.map((phrase) => {
      const pid = idOf(phrase);
      const mine = kept.find((p) => idOf(p) === pid && (!p.isNew || (targetId && pid === targetId)));
      if (!mine) return phrase;
      const { ready, duration_ms, profile_name } = phrase;
      return { ...mine, ready, duration_ms, profile_name, isNew: false };
    }),
    ...kept.filter((p) => p.isNew && (!targetId || idOf(p) !== targetId)),
  ];

  return { phrases: merged, savedPhrases: nextSaved };
}
