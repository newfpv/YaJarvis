import test from "node:test";
import assert from "node:assert/strict";
import { cards, period, seconds, share, tipLink } from "./health.js";

test("задержка в секундах по-русски, без замеров — нет данных", () => {
  assert.equal(seconds(1400), "1,4 с");
  assert.equal(seconds(2900), "2,9 с");
  assert.equal(seconds(null), "нет данных");
  assert.equal(seconds(undefined), "нет данных");
});

test("после недавнего запуска — честно «с момента запуска»", () => {
  assert.equal(period(20 * 60), "с момента запуска, 20 мин назад");
  assert.equal(period(3 * 3600 + 5 * 60), "с момента запуска, 3 ч 5 мин назад");
  assert.equal(period(2 * 86400), "за последние 24 часа");
  assert.equal(period(undefined), "");
});

test("доля вызовов", () => {
  assert.equal(share(8, 35), "23% вызовов");
  assert.equal(share(0, 35), "");
  assert.equal(share(3, 0), "");
});

test("карточки: промолчал отдельно от ложных, без ответа — нет данных", () => {
  const list = cards({ wakes: 35, answered: 25, false_wake: 2, not_for_me: 8, errors: 1, near_miss: 0, limits: 0, first_sound_median_ms: 1400, first_sound_p90_ms: 2900 });
  const by = Object.fromEntries(list.map((card) => [card.id, card]));
  assert.deepEqual([by.wakes.value, by.wakes.note], ["35", "ответил: 25, ошибок: 1"]);
  assert.deepEqual([by.false_wake.value, by.not_for_me.value, by.not_for_me.note], ["2", "8", "23% вызовов"]);
  assert.deepEqual([by.first_sound.value, by.first_sound.note], ["1,4 с", "в среднем; медленные: 2,9 с"]);
  const empty = cards(undefined);
  assert.ok(empty.every((card) => card.value === "нет данных"));
  assert.equal(empty.find((card) => card.id === "wakes").note, "");
});

test("ссылка совета на страницу ассистента", () => {
  assert.equal(tipLink({ link: "/speaker#wake" }, "a1"), "/speaker#wake");
  assert.equal(tipLink({ link: "@" }, "мой профиль"), "/profiles/%D0%BC%D0%BE%D0%B9%20%D0%BF%D1%80%D0%BE%D1%84%D0%B8%D0%BB%D1%8C");
  assert.equal(tipLink({ link: "@" }, ""), "");
});
