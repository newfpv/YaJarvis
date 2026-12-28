import assert from "node:assert/strict";
import test from "node:test";
import { leaves } from "./pullDown.js";

const pull = (over) => leaves({ way: 0, speed: 0, idle: 200, tab: false, height: 500, ...over });

test("the sheet closes by its tab, a long pull or a throw", () => {
  assert.equal(pull({ tab: true }), true, "нажали на язычок");
  assert.equal(pull({ way: 130 }), true);
  assert.equal(pull({ way: 40, speed: 1.2, idle: 10 }), true, "бросили вниз");
  assert.equal(pull({ way: 70, height: 180 }), true, "короткой шторке хватает трети высоты");
});

test("a small or hesitant move brings it back", () => {
  assert.equal(pull({}), false, "нажали на название");
  assert.equal(pull({ way: 40, speed: 0.1, idle: 10 }), false);
  assert.equal(pull({ way: 40, speed: 2, idle: 300 }), false, "остановились и отпустили");
  assert.equal(pull({ way: -60, tab: true }), false, "потянули вверх");
});
