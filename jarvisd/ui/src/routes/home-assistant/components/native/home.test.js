// node --test jarvisd/ui/src/routes/home-assistant/components/native/home.test.js
import { test } from "node:test";
import assert from "node:assert/strict";
import { canIdentify } from "./home.js";

const dev = (...inputs) => ({ endpoints: inputs.map((list, i) => ({ id: i + 1, inputs: list })) });

test("«Найти» есть у устройства с кластером Identify на любой точке", () => {
  assert.equal(canIdentify(dev([0, 6], [0, 3, 6])), true);
});

test("без Identify кнопки нет: включение мигать не заставит", () => {
  assert.equal(canIdentify(dev([0, 6, 0xef00])), false);
  assert.equal(canIdentify({}), false);
  assert.equal(canIdentify(null), false);
  assert.equal(canIdentify({ endpoints: [{ id: 1 }] }), false);
});
