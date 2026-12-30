// Serialize all operations for a session, so an old update cannot revive it after stop.
export function createPreview(send, notify, {delay = 180, heartbeat = 10000} = {}) {
  let session = null, timer, pulse, queue = Promise.resolve();
  const enqueue = fn => { const result = queue.then(fn); queue = result.catch(() => {}); return result; };
  function fail(s, e) {
    if (session !== s) return;
    session = null; clearTimeout(timer); clearInterval(pulse);
    notify('error', e);
    // The failed request may have been accepted despite a lost response.
    void enqueue(() => send('preview-stop', {id:s.id})).catch(() => {});
  }
  function schedule(s) {
    clearTimeout(timer);
    timer = setTimeout(() => {
      void enqueue(async () => {
        if (session !== s || !s.pending) return;
        const settings = s.pending; s.pending = null;
        try {
          await send('preview-start', {id:s.id, mode:s.mode, settings});
          if (session === s && !s.pending) notify('accepted', s.mode);
        } catch (e) { fail(s, e); }
      });
    }, delay);
  }
  return {
    async start(id, mode, settings) {
      if (session) throw new Error('Предпросмотр уже запущен');
      const s = session = {id, mode, pending:null};
      try {
        await enqueue(() => send('preview-start', {id, mode, settings}));
        if (session !== s) return;
        notify('accepted', mode);
        pulse = setInterval(() => { void enqueue(async () => {
          if (session !== s) return;
          try { await send('preview-heartbeat', {id}); } catch (e) { fail(s, e); }
        }); }, heartbeat);
      } catch (e) { fail(s, e); throw e; }
    },
    update(settings) { if (!session) return; session.pending = settings; schedule(session); },
    async stop() {
      const s = session; session = null; clearTimeout(timer); clearInterval(pulse);
      if (s) await enqueue(() => send('preview-stop', {id:s.id}));
    },
  };
}
