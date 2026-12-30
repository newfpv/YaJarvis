// Keep edits optimistic until the server acknowledges each field.
export function createAutosave(write, notify, interval = 100) {
  const local = {};
  let pending = {}, running = false;

  async function drain() {
    if (running) return;
    running = true;
    notify(true, "");
    while (Object.keys(pending).length) {
      const patch = pending;
      pending = {};
      try {
        // Leading edge is immediate. Bound the slider request rate even on a fast LAN.
        const start = Date.now();
        await write(patch);
        const remaining = interval - (Date.now() - start);
        if ("brightness" in patch && remaining > 0) {
          await new Promise(resolve => setTimeout(resolve, remaining));
        }
      } catch (error) {
        pending = { ...patch, ...pending };
        running = false;
        notify(false, error.message || "Ошибка сохранения");
        return;
      }
    }
    running = false;
    notify(false, "");
  }

  return {
    retry: drain,
    edit(patch) {
      Object.assign(local, patch);
      Object.assign(pending, patch);
      return drain();
    },
    merge(values) {
      if (!running) {
        for (const key of Object.keys(local)) {
          if (!(key in pending) && JSON.stringify(values[key]) === JSON.stringify(local[key])) delete local[key];
        }
      }
      return { ...values, ...local };
    },
  };
}
