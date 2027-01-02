import assert from "node:assert/strict";
import { test } from "node:test";
import { BATCH, ROUNDS, badSamples, canRefine, collectLimit, collectStage, guidePath, progress, readSent, roundAt, sentAfter } from "./guide.js";

const clips = (kind, reviewed, count, day = 1) => Array.from({ length: count }, (_, i) => (
  { kind, reviewed, name: `${kind}${reviewed}${day}_${i}.wav`, time: `2027-01-0${day}T12:00:00+00:00` }));
const records = (over = {}) => ({ clips: [], mode: false, limit_mb: 2, max_limit_mb: 100, offload: { connected: false }, ...over });

test("первый вход: выбор решает страница, адрес и прежний вид сильнее", () => {
  assert.equal(guidePath("", ""), "");
  assert.equal(guidePath("", "all"), "all");
  assert.equal(guidePath("", "better"), "better");
  assert.equal(guidePath("#choose", "all"), "choose");
  assert.equal(guidePath("#word", "all"), "word");
  assert.equal(guidePath("#better", "all"), "better");
  assert.equal(guidePath("#all", "better"), "all");
});

test("старые ссылки на карточки открывают полный вид", () => {
  assert.equal(guidePath("#training-records", ""), "all");
  assert.equal(guidePath("#wake-training", "better"), "all");
});

test("незнакомый адрес и мусор в памяти браузера ведут к выбору", () => {
  assert.equal(guidePath("#что-то", "better"), "better");
  assert.equal(guidePath("", "word"), "");
  assert.equal(guidePath("", "42"), "");
});

test("пункт считается по данным колонки", () => {
  assert.equal(collectStage(records()), "disk");
  assert.equal(collectStage(records(), { noDisk: true }), "start");
  assert.equal(collectStage(records({ offload: { connected: true } })), "start");
  assert.equal(collectStage(records({ mode: true })), "wait");
  assert.equal(collectStage(records({ mode: true, clips: clips("pos", false, 19) })), "wait");
  assert.equal(collectStage(records({ mode: true, clips: clips("near", false, 20) })), "sort");
  assert.equal(collectStage(records({ mode: true, clips: [...clips("pos", true, 199), ...clips("near", false, 20)] })), "sort");
  assert.equal(collectStage(records({ mode: true, clips: [...clips("pos", true, 199), ...clips("false", true, 1)] })), "finish");
});

test("фон не разбирают и не считают", () => {
  const data = records({ mode: true, clips: clips("bg", false, 500) });
  assert.deepEqual(progress(data), { sorted: 0, todo: 0, target: 200, percent: 0 });
  assert.equal(collectStage(data), "wait");
});

test("своему слову нужно меньше записей", () => {
  const data = records({ mode: true, clips: clips("pos", true, 30) });
  assert.equal(collectStage(data), "wait");
  assert.equal(collectStage(data, { own: true }), "finish");
});

test("двухсот хватает: сколько бы ни ждало разбора, дальше файл", () => {
  assert.equal(collectStage(records({ mode: true, clips: [...clips("pos", true, 200), ...clips("near", false, 1300)] })), "finish");
});

test("порция короткая и помещается в цель", () => {
  assert.ok(BATCH >= 20 && BATCH <= 40, String(BATCH));
});

test("отправленное второй раз не просим", () => {
  const data = records({ mode: true, clips: clips("pos", true, 210) });
  const sent = sentAfter(data);
  assert.equal(collectStage(data, { sent }), "wait");
  assert.equal(progress(data, { sent }).sorted, 0);
  const more = records({ mode: true, clips: clips("pos", true, 410) });
  assert.equal(collectStage(more, { sent }), "finish");
});

test("старые записи выпали из списка колонки: отправленное не просим снова", () => {
  const sent = sentAfter(records({ clips: clips("pos", true, 410) }));
  const later = records({ mode: true, clips: [...clips("pos", true, 12, 2), ...clips("pos", true, 380)] });
  assert.equal(progress(later, { sent }).sorted, 12);
  assert.equal(collectStage(later, { sent }), "wait");
});

test("записи удалили: считаются новые", () => {
  const sent = sentAfter(records({ clips: clips("pos", true, 210) }));
  assert.equal(progress(records({ clips: clips("pos", true, 5, 2) }), { sent }).sorted, 5);
});

test("память об отправке читается, мусор не мешает", () => {
  const sent = sentAfter(records({ clips: clips("pos", true, 3) }));
  assert.deepEqual(readSent(JSON.stringify(sent)), sent);
  for (const bad of ["", "210", "null", "{", '{"count":"x"}']) assert.equal(readSent(bad), null, bad);
});

test("лимит поднимается до нужного, но не выше места и не вниз", () => {
  assert.equal(collectLimit(records()), 50);
  assert.equal(collectLimit(records({ offload: { connected: true } })), 10);
  assert.equal(collectLimit(records({ max_limit_mb: 18 })), 18);
  assert.equal(collectLimit(records({ limit_mb: 75 })), null);
  assert.equal(collectLimit(records({ limit_mb: 18, max_limit_mb: 18 })), null);
});

test("дообучить можно с пятью обращениями и тремя другими записями", () => {
  const ok = [...clips("pos", true, 5), ...clips("false", true, 1), ...clips("bg", false, 2)];
  assert.equal(canRefine({ can_refine: true, clips: ok }), true);
  assert.equal(canRefine({ can_refine: false, clips: ok }), false);
  assert.equal(canRefine({ can_refine: true, clips: ok.slice(1) }), false);
  assert.equal(canRefine({ can_refine: true, clips: [...clips("pos", true, 5), ...clips("false", false, 9)] }), false);
});

test("номера неудачных записей берутся из ответа колонки", () => {
  const quiet = "«Фраза 1» — не слышно речи. Скажите фразу громче или подойдите ближе к колонке.";
  assert.deepEqual(badSamples(quiet), [0]);
  assert.deepEqual(badSamples(quiet + " Ещё не подошли: 2, 3, 10."), [0, 1, 2, 9]);
  assert.deepEqual(badSamples("В записи 12 слышна речь"), []);
  assert.deepEqual(badSamples("Колонка занята"), []);
});

test("заходы покрывают 10 слов и 3 фразы без дыр", () => {
  assert.equal(ROUNDS[0].from, 0);
  for (const [i, round] of ROUNDS.entries()) if (i) assert.equal(round.from, ROUNDS[i - 1].to);
  assert.equal(ROUNDS.at(-1).to, 13);
  assert.ok(ROUNDS.every((round) => round.to <= 10 || round.from >= 10), "слово и обычные фразы не смешаны");
  assert.equal(roundAt(0), ROUNDS[0]);
  assert.equal(roundAt(9).to, 10);
  assert.equal(roundAt(10).from, 10);
  assert.equal(roundAt(13), null);
});
