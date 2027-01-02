// Кто отвечает на какое имя: один выбор задаёт и слова ассистентов, и слышит ли Алиса.
const MODES = [
  ["separate", "«Алиса» вызывает Алису, «Джарвис» - Джарвиса", "Каждый отвечает на своё имя, «Яндекс» Джарвиса не вызывает."],
  ["jarvis", "Отвечает только «Джарвис»", "На «Алиса» и «Яндекс» никто не откликается. Голосом и кнопкой Алису не вызвать, её будильники выключайте кнопкой, а в звонках через Яндекс вас не слышно."],
  ["together", "«Алиса» вызывает Алису, «Яндекс» и «Джарвис» - Джарвиса", "Слово «Яндекс» ловит та же модель, что у самой Алисы. В приложении «Дом с Алисой» она должна откликаться на «Алиса»."],
];

/** Варианты для панели; `off` - на этой колонке выбрать нельзя. */
export function namesOptions(standalone = {}) {
  const missing = {
    together: !standalone.yandex_wake_available,
    jarvis: !standalone.alice_deaf || standalone.alice_deaf === "no",
  };
  return MODES.map(([id, title, hint]) => ({ id, title, hint, off: !!missing[id] && standalone.names !== id }));
}

/** [слово, кто ответит] по тому, что настроено сейчас. */
export function whoAnswers(state) {
  const settings = state.settings || {};
  const owner = (word) => (state.profiles || []).find((p) => (p.wake_words || []).includes(word))?.name;
  const assistant = (word) => owner(word) || "никто";
  const rows = [
    ["Алиса", settings.alice_deaf ? assistant("alice") : "Алиса"],
    ["Яндекс", assistant("yandex")],
    ["Джарвис", assistant("jarvis")],
  ];
  for (const { id, phrase } of state.wake_profiles || []) {
    if (owner("profile:" + id)) rows.push([phrase, assistant("profile:" + id)]);
  }
  return rows;
}
