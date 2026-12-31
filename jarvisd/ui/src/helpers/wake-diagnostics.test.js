import test from "node:test";
import assert from "node:assert/strict";
import {
  applyDiagnosticsRefresh,
  applyDiagnosticsSaved,
  isDiagnosticsDirty,
  rollbackDiagnostics,
} from "./wake-diagnostics.js";

test("failed PUT rolls back local values so subsequent refresh restores server state", () => {
  let state = { data: null, music: 0, reply: 0, error: "", saveVersion: 0 };
  state = applyDiagnosticsRefresh(state, { base: 5, music: 5, reply: 0, peaks: [] }, 0);
  assert.equal(state.music, 5);
  assert.equal(isDiagnosticsDirty(state.data, state.music, state.reply), false);

  // User changes music sensitivity to 8, PUT starts and fails
  state = { ...state, music: 8, saveVersion: state.saveVersion + 1 };
  assert.equal(isDiagnosticsDirty(state.data, state.music, state.reply), true);

  state = rollbackDiagnostics(state);
  assert.equal(state.music, 5);
  assert.equal(isDiagnosticsDirty(state.data, state.music, state.reply), false);

  // Re-fetch after failed PUT reconciles even if server actually persisted 8
  state = applyDiagnosticsRefresh(state, { base: 5, music: 8, reply: 0, peaks: [] }, state.saveVersion);
  assert.equal(state.music, 8);
});

test("stale GET from before PUT is ignored", () => {
  let state = { data: { base: 5, music: 5, reply: 0, peaks: [] }, music: 7, reply: 0, error: "", saveVersion: 1 };
  state = applyDiagnosticsSaved(state, { base: 5, music: 7, reply: 0, peaks: [] });
  // Stale GET with version 0 returns old value 5 -> must be ignored
  const afterStale = applyDiagnosticsRefresh(state, { base: 5, music: 5, reply: 0, peaks: [] }, 0);
  assert.equal(afterStale.music, 7);
  assert.equal(afterStale.data.music, 7);
});
