import test from "node:test";
import assert from "node:assert/strict";
import { listenPanelEvents } from "./panelEvents.js";

function fixture(t) {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  const streams = [];
  class Stream extends EventTarget {
    constructor(url) {
      super();
      assert.equal(url, "/api/events");
      streams.push(this);
    }
    emit(type, rev, overrides) {
      const data = JSON.stringify({ v: 1, rev, volume_pct: 45, music: null, ...overrides });
      this.dispatchEvent(new MessageEvent(type, { data }));
    }
    close() { this.closed = true; }
  }
  const doc = new EventTarget();
  const win = new EventTarget();
  const original = globalThis.EventSource;
  Object.assign(globalThis, { document: doc, window: win, EventSource: Stream });
  const events = [];
  const fallback = t.mock.fn();
  const login = () => {
    const controller = new AbortController();
    t.after(() => controller.abort());
    listenPanelEvents(controller.signal, (data, type) => events.push([type, data.rev]), fallback);
    return controller;
  };
  t.after(() => {
    delete globalThis.window;
    delete globalThis.document;
    if (original) globalThis.EventSource = original;
    else delete globalThis.EventSource;
  });
  return { streams, doc, win, events, fallback, login };
}

test("только после snapshot, без повторов и старых ревизий, после обрыва отсчёт новый", t => {
  const { streams, events, fallback, login } = fixture(t);
  login();
  const [first] = streams;
  first.emit("volume_changed", 1);
  first.emit("snapshot", 7);
  first.emit("volume_changed", 8);
  first.emit("track_changed", 8);
  first.emit("source_changed", 5);
  assert.deepEqual(events, [["snapshot", 7], ["volume_changed", 8]]);
  first.onerror();
  assert.ok(first.closed);
  assert.equal(fallback.mock.callCount(), 1);
  t.mock.timers.tick(2000);
  assert.equal(streams.length, 2);
  first.emit("track_changed", 10);
  first.onerror();
  streams[1].emit("snapshot", 1);
  streams[1].emit("queue_changed", 3);
  assert.deepEqual(events.slice(2), [["snapshot", 1], ["queue_changed", 3]]);
});

test("скрытие, возврат, кэш истории и повторный вход оставляют максимум одно подключение", t => {
  const { streams, win, doc, login, events } = fixture(t);
  const session = login();
  streams[0].emit("snapshot", 1);
  doc.hidden = true;
  doc.dispatchEvent(new Event("visibilitychange"));
  assert.ok(streams[0].closed);
  win.dispatchEvent(new Event("online"));
  t.mock.timers.tick(30000);
  assert.equal(streams.length, 1);
  doc.hidden = false;
  doc.dispatchEvent(new Event("visibilitychange"));
  win.dispatchEvent(new Event("pageshow"));
  assert.equal(streams.length, 2);
  win.dispatchEvent(new Event("pagehide"));
  assert.ok(streams[1].closed);
  win.dispatchEvent(new Event("pageshow"));
  streams[2].onerror();
  session.abort();
  t.mock.timers.tick(30000);
  win.dispatchEvent(new Event("online"));
  assert.equal(streams.length, 3);
  const next = login();
  streams[3].emit("snapshot", 0);
  next.abort();
  streams[3].emit("track_changed", 1);
  assert.ok(streams.every(s => s.closed));
  assert.deepEqual(events, [["snapshot", 1], ["snapshot", 0]]);
});

test("поток без снимка, повреждённые данные и неизвестная версия не отключают HTTP", t => {
  const { streams, events, fallback, login } = fixture(t);
  login();
  t.mock.timers.tick(8000);
  assert.ok(streams[0].closed);
  t.mock.timers.tick(2000);
  streams[1].emit("snapshot", 1, { v: 2 });
  assert.ok(streams[1].closed);
  t.mock.timers.tick(4000);
  streams[2].emit("snapshot", 1);
  streams[2].dispatchEvent(new MessageEvent("position_changed", { data: "{" }));
  assert.ok(streams[2].closed);
  assert.equal(fallback.mock.callCount(), 1);
  assert.deepEqual(events, [["snapshot", 1]]);
});
