import test from "node:test";
import assert from "node:assert/strict";
import { music, musicData, musicWithReply, subscribeMusic } from "./player.js";

test("отложенный опрос плеера не затирает исключение, отмена сохраняет контракт music", async (t) => {
  let snapshot;
  const unsubscribe = subscribeMusic(state => { snapshot = state; });
  t.after(unsubscribe);
  const old = Promise.withResolvers();
  const track = { id: "17", title: "Трек" };
  const empty = { source: "yandex-music", blocked: { tracks: [], artists: [] } };
  const body = { action: "dont_recommend", kind: "track", id: "17", account: "fixture" };
  t.mock.method(globalThis, "fetch", async (url, opts) => {
    assert.equal(url, "/api/music");
    if (opts.method === "GET") return old.promise;
    const sent = JSON.parse(opts.body);
    if (sent.action === "allow_recommend") return Response.json(empty);
    assert.deepEqual(sent, body);
    return Response.json({ ...empty, blocked: { tracks: [track], artists: [] }, message: "Готово" });
  });
  const read = musicData();
  const reply = await musicWithReply(body);
  assert.equal(reply.message, "Готово");
  old.resolve(Response.json(empty));
  await read;
  assert.deepEqual(snapshot.blocked.tracks, [track]);
  assert.equal(await music({ ...body, action: "allow_recommend" }), true);
  assert.deepEqual(snapshot.blocked.tracks, []);
});

test("при отказе сервиса плеер сохраняет исключение и разрешает повторить отмену", async (t) => {
  let snapshot;
  const unsubscribe = subscribeMusic(state => { snapshot = state; });
  t.after(unsubscribe);
  globalThis.document = { querySelector: () => null };
  t.after(() => { delete globalThis.document; });
  const saved = { source: "yandex-music", blocked: { artists: [{ id: "9", name: "Группа" }] } };
  t.mock.method(globalThis, "fetch", async (_, opts) => opts.method === "GET"
    ? Response.json(saved)
    : Response.json({ error: "Нет связи" }, { status: 400 }));
  await musicData();
  const button = { disabled: false };
  const reply = await musicWithReply({ action: "allow_recommend", kind: "artist", id: "9" }, button);
  assert.equal(reply, null);
  assert.equal(button.disabled, false);
  assert.deepEqual(snapshot.blocked, saved.blocked);
});
