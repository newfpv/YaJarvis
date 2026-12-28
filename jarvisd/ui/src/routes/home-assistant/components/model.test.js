// node --test jarvisd/ui/src/routes/home-assistant/components/model.test.js
import { test } from "node:test";
import assert from "node:assert/strict";
import { effectsOf, hasEffects } from "./model.js";

const lamp = (effect_list) => ({ entity_id: "light.wled", attributes: { effect_list } });

test("одинаковые эффекты показываем один раз и в том же порядке", () => {
  assert.deepEqual(effectsOf(lamp(["Solid", "Blink", "Solid", "RSVD", "RSVD"])), ["Solid", "Blink", "RSVD"]);
});

test("без списка эффектов ничего не ломается", () => {
  for (const e of [undefined, {}, lamp(undefined), lamp(null), lamp([])]) assert.deepEqual(effectsOf(e), []);
  assert.equal(hasEffects(lamp([])), false);
  assert.equal(hasEffects(lamp(["Solid"])), true);
});
