// Keep edits optimistic until the server acknowledges each field.
export function createAutosave(write, notify, interval = 100) {
  let pending = {}, inFlight = {}, failed = {}, running = false, message = "";

  async function drain() {
    if (running) return;
    running = true;
    notify(true, message);
    while (Object.keys(pending).length) {
      const patch = inFlight = pending;
      pending = {};
      try {
        // Leading edge is immediate. Bound the slider request rate even on a fast LAN.
        const start = Date.now();
        await write(patch);
        inFlight = {};
        const remaining = interval - (Date.now() - start);
        if ("brightness" in patch && remaining > 0) {
          await new Promise(resolve => setTimeout(resolve, remaining));
        }
      } catch (error) {
        inFlight = {};
        // Park only the fields that haven't already been replaced by newer edits.
        const unsaved = Object.entries(patch).filter(([key]) => !Object.hasOwn(pending, key));
        if (unsaved.length) {
          Object.assign(failed, Object.fromEntries(unsaved));
          message = error?.message || "Ошибка сохранения";
          if (Object.keys(pending).length) notify(true, message);
        }
      }
    }
    running = false;
    if (!Object.keys(failed).length) message = "";
    notify(false, message);
  }

  return {
    retry() {
      if (running || !Object.keys(failed).length) return;
      pending = failed;
      failed = {};
      return drain();
    },
    edit(patch) {
      for (const key of Object.keys(patch)) delete failed[key];
      Object.assign(pending, patch);
      return drain();
    },
    merge(values) {
      return { ...values, ...failed, ...inFlight, ...pending };
    },
  };
}
