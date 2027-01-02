import test from "node:test";
import assert from "node:assert/strict";
import {
  applyPanelEvent, artOf, isStation, music, musicData, musicWithReply, playbackClock,
  pollMusic, setVolume, startPlayerSession, subscribeMusic, useHttpPlayback,
} from "./player.js";
import { journal, readJournal, reload, speaker, savePlayerVolume, S } from "./panelState.js";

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

const song = {
  source: "jellyfin-music", source_name: "Jellyfin",
  track: { ID: "123", Title: "Название", Author: "Исполнитель" },
  playing: true, paused: false, loading: false, pos: 0, dur: 180, queue_rev: 0,
};

const flush = () => new Promise(resolve => setImmediate(resolve));

async function player(t) {
  const session = new AbortController();
  const requests = [];
  let state;
  t.mock.method(globalThis, "fetch", async (url, opts) => {
    const { promise, resolve } = Promise.withResolvers();
    requests.push({ url, opts, reply: data => resolve(Response.json(data)) });
    return promise;
  });
  const init = reload();
  requests.shift().reply({ speaker: { volume_pct: 10 } });
  await init;
  startPlayerSession(session.signal);
  const unsubscribe = subscribeMusic(value => { state = value; });
  t.after(() => { unsubscribe(); session.abort(); });
  return { requests, current: () => state, send: (type, music, volume_pct = 45) => applyPanelEvent({ music, volume_pct }, type) };
}

test("событие общей громкости не отменяет независимые уровни музыки и голоса из journal", async t => {
  const { requests, send } = await player(t);
  S.settings = { music_volume: 40 };
  send("snapshot", null, 20);
  const poll = readJournal();
  send("volume_changed", null, 55);
  requests.at(-1).reply({ volume_pct: 20, music_volume: 35, voice_volume_set: 25 });
  await poll;
  assert.equal(S.speaker.volume_pct, 55);
  assert.equal(S.settings.music_volume, 35);
  assert.equal(S.voice_volume_set, 25);
});

test("признак эфира из подробностей сохраняется при паузе и сбрасывается при смене источника", async t => {
  const { requests, current, send } = await player(t);
  const radio = { ...song, source: "radio", dur: 0 };
  send("snapshot", radio);
  requests.shift().reply({ ...radio, live: true });
  await flush();
  send("playback_changed", { ...radio, playing: false, paused: true });
  assert.equal(isStation(current()), true);
  send("source_changed", song);
  assert.equal(isStation(current()), false);
});

test("эфир с URL вместо ID уточняется один раз, адрес не попадает в снимок", async t => {
  const { requests, current, send } = await player(t);
  let now = 0;
  t.mock.method(performance, "now", () => now);
  const radio = { ...song, source: "radio", dur: 0, track: { ...song.track, ID: "" } };
  const full = { ...radio, track: { ...radio.track, ID: "https://example.invalid/stream" } };
  send("snapshot", radio);
  requests.shift().reply({ ...full, live: false });
  await flush();
  now = 2000;
  pollMusic();
  assert.equal(requests.length, 0);
  now = 4000;
  pollMusic();
  requests.shift().reply({ ...full, pos: 4, live: true });
  await flush();
  assert.equal(isStation(current()), true);
  assert.equal(current().track.ID, "");
  now = 8000;
  pollMusic();
  assert.equal(requests.length, 0);
});

test("детали не переставляют локальные часы, паузу и перемотку, очередь обновляется по queue_rev", async t => {
  const { requests, current, send } = await player(t);
  let now = 0;
  t.mock.method(performance, "now", () => now);
  send("snapshot", song);
  now = 2500;
  send("volume_changed", song, 50);
  assert.equal(playbackClock().pos, 2.5);
  requests.shift().reply({ ...song, pos: 100, cover: "/art" });
  await flush();
  assert.equal(playbackClock().pos, 2.5);
  assert.equal(artOf(current().track, true, current()), "/art");
  pollMusic();
  assert.equal(requests.length, 0);
  const write = music({ action: "seek", sec: 35 });
  send("position_changed", { ...song, pos: 35 });
  now += 1000;
  assert.equal(playbackClock().pos, 36);
  const paused = { ...song, pos: 36, paused: true };
  send("playback_changed", paused);
  requests.shift().reply({ ...song, pos: 4, cover: "/art" });
  await write;
  now += 3000;
  assert.deepEqual(playbackClock(), { id: "123", pos: 36, playing: false });
  send("queue_changed", { ...paused, queue_rev: 1 });
  send("queue_changed", { ...paused, queue_rev: 2 });
  requests[1].reply({ ...song, next: [{ ID: "B" }, { ID: "A" }] });
  requests[0].reply({ ...song, next: [{ ID: "A" }, { ID: "B" }] });
  await flush();
  assert.deepEqual(current().next.map(t => t.ID), ["B", "A"]);
  assert.equal(playbackClock().pos, 36);
});

test("быстрые переходы, одинаковые ID у разных источников и пустое состояние", async t => {
  const { requests, current, send } = await player(t);
  send("snapshot", song);
  requests.shift().reply({ ...song, cover: "/old", link: "/old-link" });
  await flush();
  const write = music({ action: "next" });
  const other = { ...song, source: "yandex-music", source_name: "Яндекс Музыка", paused: true, pos: 7 };
  send("source_changed", other);
  assert.equal(current().cover, undefined);
  assert.equal(current().link, undefined);
  assert.equal(current().pos, 7);
  const last = { ...other, track: { ...song.track, Title: "Другой" }, pos: 0 };
  send("track_changed", last);
  requests[2].reply({ ...other, cover: "/wrong-title" });
  requests[1].reply({ ...other, cover: "/late" });
  requests[0].reply(song);
  await write;
  await flush();
  assert.equal(current().track.Title, "Другой");
  assert.equal(current().cover, undefined);
  assert.equal(playbackClock().pos, 0);
  pollMusic();
  requests[3].reply({ ...last, cover: "/new" });
  await flush();
  assert.equal(current().cover, "/new");
  send("track_changed", { ...other, track: null, loading: true, pos: 0 });
  assert.equal(current().track.ID, undefined);
  assert.equal(current().cover, undefined);
  send("source_changed", null, null);
  requests.at(-1).reply({ ...song, cover: "/old", sources: [{ id: song.source }] });
  await flush();
  assert.equal(current().playing, false);
  assert.equal(current().source, "");
  assert.equal(current().sources[0].id, song.source);
  assert.equal(S.speaker.volume_pct, 45);
});

test("поздние journal, state и POST не откатывают громкость, при обрыве HTTP снова основной", async t => {
  const { requests, send, current } = await player(t);
  const journalRead = readJournal();
  const stateRead = reload();
  setVolume(30);
  send("snapshot", song, 0);
  requests[0].reply({ volume_pct: 55, items: ["запись"], mic: true });
  requests[1].reply({ speaker: { volume_pct: 70 }, version: "fixture" });
  requests[2].reply({ volume: 3, percent: 30 });
  await Promise.all([journalRead, stateRead]);
  await flush();
  assert.equal(S.speaker.volume_pct, 0);
  assert.deepEqual(journal, ["запись"]);
  assert.equal(S.version, "fixture");
  useHttpPlayback();
  requests[3].reply(song);
  pollMusic();
  requests[4].reply({ ...song, paused: true, pos: 42 });
  const next = readJournal();
  requests[5].reply({ volume_pct: 25, mic: true });
  await next;
  await flush();
  assert.equal(current().pos, 42);
  assert.equal(S.speaker.volume_pct, 25);
  assert.equal(S.speaker.mic, true);
});

test("при открытом SSE свежий замер исправляет пропущенную громкость, трек её не откатывает", async t => {
  const { requests, send } = await player(t);
  send("snapshot", song, 40);
  const poll = readJournal();
  send("position_changed", { ...song, pos: 25 }, 40);
  requests.at(-1).reply({ volume_pct: 55 });
  await poll;
  assert.equal(S.speaker.volume_pct, 55);
  assert.equal(S.speaker.volume, 6);
  send("track_changed", { ...song, track: { ...song.track, ID: "b" } }, 40);
  assert.equal(S.speaker.volume_pct, 55);
  send("volume_changed", song, 40);
  assert.equal(S.speaker.volume_pct, 40);
  const state = reload();
  requests.at(-1).reply({ speaker: { volume_pct: 0, volume: 0 } });
  await state;
  assert.equal(S.speaker.volume_pct, 0);
  send("playback_changed", song, 35);
  assert.equal(S.speaker.volume_pct, 35);
});

test("ответы state и journal в обратном порядке не перетирают более свежий замер", async t => {
  const { requests, send } = await player(t);
  send("snapshot", null, 40);
  for (const [first, second] of [[reload, readJournal], [readJournal, reload]]) {
    const old = first();
    const fresh = second();
    const reply = (r, pct) => r.reply({ speaker: { volume_pct: pct }, volume_pct: pct });
    reply(requests.at(-1), 55);
    await fresh;
    reply(requests.at(-2), 20);
    await old;
    assert.equal(S.speaker.volume_pct, 55);
    assert.equal(S.speaker.volume, 6);
  }
  setVolume(35);
  const poll = readJournal();
  requests.at(-1).reply({ volume_pct: 55 });
  await poll;
  requests.at(-2).reply({ volume: 4, percent: 35 });
  await flush();
  send("track_changed", song, 40);
  assert.equal(S.speaker.volume_pct, 35);
});
