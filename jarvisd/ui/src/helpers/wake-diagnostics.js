/**
 * Логика синхронизации локальных полей чувствительности в WakeDiagnostics.
 */
export function isDiagnosticsDirty(data, music, reply) {
  return Boolean(data) && (music !== data.music || reply !== data.reply);
}

export function applyDiagnosticsRefresh(state, current, requestVersion) {
  if (requestVersion !== state.saveVersion) return state;
  const dirty = isDiagnosticsDirty(state.data, state.music, state.reply);
  return {
    ...state,
    data: current,
    music: dirty ? state.music : current.music,
    reply: dirty ? state.reply : current.reply,
    error: "",
  };
}

export function applyDiagnosticsSaved(state, saved) {
  return {
    ...state,
    data: saved,
    music: saved.music,
    reply: saved.reply,
    error: "",
  };
}

export function rollbackDiagnostics(state) {
  if (!state.data) return state;
  return {
    ...state,
    music: state.data.music,
    reply: state.data.reply,
  };
}
