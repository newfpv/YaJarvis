// The station returns JSON encoded in the action's message field.
export function createOrionActions(api) {
  async function send(action, data = {}) {
    const value = JSON.stringify(data);
    if (new TextEncoder().encode(value).length > 1024) throw new Error('Данные больше 1024 байт');
    const result = await api('POST', `/api/ambilight/actions/${action}`, {step: 'data', value});
    if (result?.error) throw new Error(result.error);
    if (typeof result?.message !== 'string') throw new Error('Некорректный ответ колонки');
    return result.message;
  }
  async function json(data) {
    try { return JSON.parse(await send('preset-list', data)); }
    catch (e) { if (e instanceof SyntaxError) throw new Error('Некорректный ответ списка пресетов'); throw e; }
  }
  return {
    send,
    async list() {
      const names = [];
      let offset = 0;
      for (;;) {
        const page = await json(offset ? {offset} : {});
        const legacy = Array.isArray(page);
        const items = legacy ? page : page?.names;
        if (!Array.isArray(items) || items.some(n => typeof n !== 'string')) throw new Error('Некорректный список пресетов');
        names.push(...items);
        if (names.length > 4096) throw new Error('Слишком много пресетов');
        if (!legacy && page.next_offset == null && !page.status) return names;
        const next = legacy ? (items.length === 4 ? offset + items.length : null) : page.next_offset;
        if (next === null && (legacy || page.status === 'complete')) return names;
        if ((!legacy && page.status !== 'more') || !Number.isSafeInteger(next) || next !== offset + items.length || next <= offset) throw new Error('Некорректная страница пресетов');
        offset = next;
      }
    },
    async load(name) { const result = await json({name}); if (!result || typeof result !== 'object' || Array.isArray(result)) throw new Error('Некорректный пресет'); return result; },
  };
}
