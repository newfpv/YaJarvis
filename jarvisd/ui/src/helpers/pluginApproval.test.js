import assert from "node:assert/strict";
import { test } from "node:test";
import { approved } from "./pluginApproval.js";

const consent = (archive, extra) => ({ consent: { archive, plugin: { name: "Кубик" }, access: [], ...extra } });

test("nothing is installed until the owner agrees", async () => {
  const sent = [];
  const send = async (archive) => { sent.push(archive); return archive === "aa" ? { ok: true, plugin: { id: "dice" } } : consent("aa"); };
  assert.equal(await approved(send, async () => false), null);
  assert.deepEqual(sent, [""]);
  sent.length = 0;
  assert.equal((await approved(send, async () => true)).plugin.id, "dice");
  assert.deepEqual(sent, ["", "aa"]);
});

test("a changed archive asks again", async () => {
  const shown = [];
  const answers = { "": consent("aa"), aa: consent("bb", { update_from: "1.0" }), bb: { ok: true } };
  const r = await approved(async (archive) => answers[archive], async (request) => { shown.push([request.access.archive, request.ok]); return true; });
  assert.deepEqual(shown, [["aa", "Установить"], ["bb", "Обновить"]]);
  assert.equal(r.ok, true);
});

test("an official update goes through without questions", async () => {
  assert.equal((await approved(async () => ({ ok: true, changed: true }), async () => assert.fail("вопрос не нужен"))).changed, true);
});
