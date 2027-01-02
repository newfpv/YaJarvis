import test from "node:test";
import assert from "node:assert/strict";
import { music, musicData, musicWithReply, subscribeMusic } from "./player.js";
import { readJournal, reload, speaker, savePlayerVolume, S } from "./panelState.js";

test("задержавшиеся ответы не меняют уровень другого профиля и не отменяют запись музыки", async (t) => {
  let state;
  t.after(speaker.subscribe(value => { state = value; }));
  const voice = Promise.withResolvers();
  const old = Promise.withResolvers();
  let polls = 0;
  t.mock.method(globalThis, "fetch", async (url, opts) => {
    if (url === "/api/state") return Response.json({
      settings: { music_volume: 40 }, voice_volume_set: 30, voice_volume_profile: "a", speaker: {},
    });
    if (url === "/api/journal") return ++polls === 1
      ? Response.json({ voice_volume_set: 30, voice_volume_profile: "b" }) : old.promise;
    assert.equal(url, "/api/speaker/volume");
    const body = JSON.parse(opts.body);
    if (body.target === "music") return Response.json({ percent: body.percent });
    assert.deepEqual(body, { target: "voice", percent: 45, profile: "a" });
    return voice.promise;
  });
  await reload();
  const write = savePlayerVolume("voice", 45);
  await readJournal();
  voice.resolve(Response.json({ percent: 45 }));
  await write;
  assert.equal(state.voice_volume_profile, "b");
  assert.equal(state.voice_volume_set, 30);
  const poll = readJournal();
  await savePlayerVolume("music", 55);
  old.resolve(Response.json({ music_volume: 40 }));
  await poll;
  assert.equal(state.settings.music_volume, 55);
  assert.equal(S.settings.music_volume, 55);
  assert.equal(S.voice_volume_set, 30);
});

test("голосовая команда обновляет громкость музыки в открытом плеере отдельно от колонки", async (t) => {
  let state;
  t.after(speaker.subscribe(value => { state = value; }));
  t.mock.method(globalThis, "fetch", async url => {
    if (url === "/api/state") return Response.json({ settings: { music_volume: 40 }, voice_volume_set: 30, speaker: { volume_pct: 20 } });
    assert.equal(url, "/api/journal");
    return Response.json({ music_volume: 35, voice_volume_set: 25, volume_pct: 20 });
  });
  await reload();
  assert.equal(state.settings.music_volume, 40);
  const before = state;
  await readJournal();
  assert.notEqual(state, before);
  assert.equal(state.settings.music_volume, 35);
  assert.equal(state.voice_volume_set, 25);
  assert.equal(state.speaker.volume_pct, 20);
});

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
