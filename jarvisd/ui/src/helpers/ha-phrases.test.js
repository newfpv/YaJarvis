import test from "node:test";
import assert from "node:assert/strict";
import { mergeLoadedPhrases } from "./ha-phrases.js";

const valueOf = (p) => ({
  id: p.id.trim().toLowerCase(),
  name: (p.name || "").trim(),
  text: p.text.trim(),
  profile_id: p.profile_id || "",
});

test("in-flight edits to the phrase being saved are preserved after server response", () => {
  const sent = { id: "door", name: "", text: "Входная дверь открыта", profile_id: "" };
  const sentJson = JSON.stringify(valueOf(sent));

  // User edited text while POST/TTS was in flight
  const current = [
    { ...sent, text: "Входная дверь открыта больше минуты", isNew: false },
    { id: "other", name: "", text: "Черновик другой фразы", profile_id: "", isNew: true },
  ];
  const fresh = [
    { ...sent, ready: true, duration_ms: 1400, profile_name: "Активный" },
  ];

  const { phrases, savedPhrases } = mergeLoadedPhrases({
    fresh,
    current,
    savedJsonList: [sentJson],
    valueOf,
    replacedId: "door",
    sentJson,
  });

  assert.equal(phrases.length, 2);
  assert.equal(phrases[0].text, "Входная дверь открыта больше минуты");
  assert.equal(phrases[0].ready, true);
  assert.equal(phrases[0].isNew, false);
  // Save button remains enabled because live values differ from server-saved JSON
  assert.notEqual(JSON.stringify(valueOf(phrases[0])), savedPhrases[0]);
  // Other draft is also preserved
  assert.equal(phrases[1].id, "other");
  assert.equal(phrases[1].isNew, true);
});

test("unchanged saved phrase adopts server record cleanly", () => {
  const sent = { id: "door", name: "", text: "Кто тут?", profile_id: "" };
  const sentJson = JSON.stringify(valueOf(sent));
  const current = [{ ...sent, isNew: true }];
  const fresh = [{ ...sent, ready: true, duration_ms: 900, profile_name: "Оскар" }];

  const { phrases, savedPhrases } = mergeLoadedPhrases({
    fresh,
    current,
    savedJsonList: [],
    valueOf,
    replacedId: "door",
    sentJson,
  });

  assert.equal(phrases.length, 1);
  assert.equal(phrases[0].text, "Кто тут?");
  assert.equal(phrases[0].ready, true);
  assert.equal(JSON.stringify(valueOf(phrases[0])), savedPhrases[0]);
});

test("plain reload preserves unsaved draft with empty id and does not mutate current", () => {
  const draft = { id: "", name: "", text: "Новый черновик", profile_id: "", isNew: true };
  const server = { id: "saved", name: "", text: "Готово", profile_id: "", ready: true, duration_ms: 500, profile_name: "Основной" };
  const { phrases } = mergeLoadedPhrases({
    fresh: [server],
    current: [draft],
    savedJsonList: [],
    valueOf,
  });
  assert.equal(phrases.length, 2);
  assert.equal(phrases[1].text, "Новый черновик");
  assert.equal(phrases[1].isNew, true);
  assert.equal(draft.isNew, true);

  const edited = { id: "saved", name: "", text: "Правлю", profile_id: "", isNew: false };
  const { phrases: after } = mergeLoadedPhrases({
    fresh: [server],
    current: [edited],
    savedJsonList: [JSON.stringify(valueOf(server))],
    valueOf,
  });
  assert.notEqual(after[0], edited, "слияние не должно мутировать исходный объект");
  assert.equal(after[0].text, "Правлю");
  assert.equal(edited.ready, undefined);
});

test("server-normalized id and mid-flight id edit keep user draft intact", () => {
  const sent = { id: "door", name: "", text: "Кто?", profile_id: "" };
  const sentJson = JSON.stringify(valueOf(sent));
  const renamed = { id: "door_alt", name: "", text: "Кто?", profile_id: "", isNew: true };
  const fresh = [{ id: "door", name: "", text: "Кто?", profile_id: "", ready: true, duration_ms: 700, profile_name: "А" }];

  const { phrases } = mergeLoadedPhrases({
    fresh,
    current: [renamed],
    savedJsonList: [],
    valueOf,
    replacedId: "door",
    sentJson,
  });
  assert.equal(phrases.length, 2);
  assert.equal(phrases[0].id, "door");
  assert.equal(phrases[1].id, "door_alt");
  assert.equal(phrases[1].isNew, true);
});
